//! The OS boundary of the `vu1ctl` application modules, and the only file in
//! them with OS `cfg` attributes: the capability traits, the portable types
//! they use, and the selection of this OS's host. Serial I/O is
//! `crate::serial::os`; files, user directories, stop signals, stdin and local
//! sockets are `crate::control::os`.
use std::collections::{
    BTreeMap,
    BTreeSet,
};
use std::fmt::Debug;
use std::io;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::process::{
    ChildStderr,
    ChildStdout,
    Command,
    ExitStatus,
};
use std::time::Duration;

use serde_json::Value;

use crate::control::error::CommandError;
use crate::control::os::Stop;
use crate::install::{
    Options,
    ServiceAction,
};
use crate::sensors::binding::SensorValue;
use crate::sensors::config::{
    Config,
    SourceKey,
    SourceKind,
};
use crate::sensors::cpu::CpuTimes;
use crate::sensors::network::Interface;
use crate::sensors::reading::{
    Reading,
    SensorId,
};

#[cfg(unix)]
mod unix;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
compile_error!("vu1ctl supports Linux, macOS and Windows");

#[cfg(target_os = "linux")]
pub use linux::Host;
#[cfg(target_os = "macos")]
pub use macos::Host;
#[cfg(windows)]
pub use windows::Host;

/// This OS's implementation of every capability in this crate.
pub fn host() -> &'static Host {
    &Host
}

/// A spawned child and everything it starts, ended together.
pub trait ProcessTree: Send {
    /// The child's exit status once it has exited.
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>>;
    /// Kills the child and every process it started, then reaps the child.
    fn kill_tree(&mut self);
}
/// A spawned tree with the child's piped output.
pub struct Spawned {
    pub tree: Box<dyn ProcessTree>,
    pub stdout: ChildStdout,
    pub stderr: ChildStderr,
}

/// Child programs: input commands, `sensors`, `nvidia-smi`.
pub trait Processes: Sync {
    /// Spawns `command` with null stdin and piped stdout/stderr as the root of
    /// a tree `kill_tree` ends as a whole (Unix: its own process group;
    /// Windows: a Job Object, without a console window).
    fn spawn_tree(
        &self,
        command: Command,
    ) -> io::Result<Spawned>;
    /// `name` resolved through `PATH` to an executable file (Windows also
    /// tries each `PATHEXT` extension).
    fn find_executable(
        &self,
        name: &str,
    ) -> Option<PathBuf>;
}

/// Byte counters of network interfaces and the default route.
pub trait NetStats: Send + Debug {
    /// Bytes `(received, transmitted)` by `interface` so far.
    fn counters(
        &self,
        interface: &Interface,
    ) -> Result<(u64, u64), String>;
    /// Bytes `(received, transmitted)` of every interface so far, by name;
    /// on Windows without its filter interfaces, which repeat their
    /// adapter's counts.
    fn all_counters(&self) -> Result<BTreeMap<Interface, (u64, u64)>, String>;
    /// The interface of the IPv4 default route with the lowest metric; an
    /// error says why there is none or which ones tie.
    fn default_route(&self) -> Result<Interface, String>;
}

/// Time counters of the logical CPUs.
pub trait CpuStats: Send + Debug {
    /// Busy and total time of all logical CPUs together so far; only the
    /// differences between reads mean anything.
    fn times(&mut self) -> Result<CpuTimes, String>;
    /// The number of logical CPUs online.
    fn count(&self) -> Result<NonZeroU32, String>;
}

/// A hardware sensor source: readings named `CHIP/SUBFEATURE`.
pub trait SensorBackend: Send + Debug {
    /// Every reading, values included (unavailable values are None).
    fn list(&mut self) -> Result<Vec<Reading>, CommandError>;
    /// Values for the requested ids only. Absent key = id not found; None =
    /// unavailable (unreadable, non-finite, or ambiguous because the id occurs
    /// more than once).
    fn sample(
        &mut self,
        ids: &BTreeSet<SensorId>,
    ) -> Result<BTreeMap<SensorId, Option<SensorValue>>, CommandError>;
}

/// The hardware sensor sources and network counters this OS offers.
pub trait HardwareSensors: Sync {
    /// The `source` kinds this OS offers; the first is the default.
    fn sources(&self) -> &'static [SourceKind];
    /// Whether `vu1.toml` may set `key` here: only keys of offered
    /// sources are accepted.
    fn accepts(
        &self,
        key: SourceKey,
    ) -> bool;
    /// The backend of `kind`, one of `sources()`, configured by `config`.
    fn backend(
        &self,
        kind: SourceKind,
        config: &Config,
    ) -> Result<Box<dyn SensorBackend>, CommandError>;
    /// Network counters configured by `config`.
    fn net_stats(
        &self,
        config: &Config,
    ) -> Box<dyn NetStats>;
    /// CPU time counters.
    fn cpu_stats(&self) -> Box<dyn CpuStats>;
    /// Whether `name` is an interface name on this OS: the kernel's
    /// `IFNAMSIZ` rule on Unix, an interface alias on Windows.
    fn valid_interface(
        &self,
        name: &str,
    ) -> bool;
}

/// How the service manager runs a long-lived command.
pub trait ServiceHost: Sync {
    /// Runs `body` as service `name` and returns its exit code. Unix: calls
    /// `body` (systemd and launchd need nothing). Windows: registers with the
    /// SCM dispatcher, reports start/running/stop-pending (`stop_wait` as the
    /// wait hint), maps SCM stop, shutdown and preshutdown to `stop.trigger()`
    /// and reports a nonzero code as a service-specific exit code; outside the
    /// SCM it fails at once.
    fn run(
        &self,
        name: &str,
        stop: &Stop,
        stop_wait: Duration,
        body: Box<dyn FnOnce() -> u8 + Send>,
    ) -> Result<u8, CommandError>;
}

/// Registering `sensors run` with the service manager, and running it there.
///
/// Every result reports the service as `{"services": [{name, state, …}]}`;
/// `status`, `control` and `set_arguments` add `enabled` (starts with the
/// system) and `command` (the program and its arguments).
pub trait ServiceInstaller: Sync {
    /// Validates a kept `vu1.toml` first. Windows: installs this executable,
    /// creates a missing `vu1.toml` and registers, configures and starts the
    /// SCM service `vu1`, which runs `sensors run` directly on the hub under
    /// its virtual account; re-running updates it. Linux and macOS: writes one
    /// systemd unit or LaunchDaemon that runs `sensors run` directly on the
    /// hub, and its root-owned `vu1.toml` when missing; the service manager
    /// is not touched. Either way re-running restores the default definition.
    fn install(
        &self,
        options: &Options,
    ) -> Result<Value, CommandError>;
    /// Stops and removes the service; configuration and logs stay.
    fn uninstall(&self) -> Result<Value, CommandError>;
    /// The installed service: whether it runs, starts with the system, and
    /// its command line.
    fn status(&self) -> Result<Value, CommandError>;
    /// Has the service manager carry out `action`, then reports `status`.
    fn control(
        &self,
        action: ServiceAction,
    ) -> Result<Value, CommandError>;
    /// Replaces the arguments the service runs `vu1ctl` with, keeping the
    /// rest of its definition; a running service keeps the old ones until it
    /// restarts.
    fn set_arguments(
        &self,
        arguments: &[String],
    ) -> Result<Value, CommandError>;
    /// Writes the service's log to stdout: its last `lines` lines (all with
    /// `None`), then with `follow` what it logs next until interrupted. The
    /// log stays after `uninstall`, and reading it needs no elevation.
    fn logs(
        &self,
        lines: Option<usize>,
        follow: bool,
    ) -> Result<(), CommandError>;
    /// The `--service NAME` the arguments must carry, when the service
    /// manager needs the process to register under its name (Windows).
    fn service_name(&self) -> Option<&'static str>;
}
