//! Windows host: child trees in Job Objects, `PATHEXT` lookup, IP Helper
//! network counters, `GetSystemTimes` CPU times, the `windows` sensor source
//! (PawnIO, D3DKMT, storage and ACPI thermal zone readings) and
//! LibreHardwareMonitor's, the SCM service dispatcher and the service
//! installer.
mod cpu;
mod disk;
mod exec;
mod fetch;
mod gpu;
mod install;
mod net;
mod pawnio;
mod process;
mod sensors;
mod service;
mod thermal;

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use serde_json::Value;

use super::{
    CpuStats,
    HardwareSensors,
    NetStats,
    Processes,
    SensorBackend,
    ServiceHost,
    ServiceInstaller,
    Spawned,
};
use crate::control::error::CommandError;
use crate::control::os::Stop;
use crate::install::{
    Options,
    ServiceAction,
};
use crate::sensors::config::{
    Config,
    SourceKey,
    SourceKind,
};
use crate::sensors::lhm::Lhm;

/// Longest interface alias (`NDIS_IF_MAX_STRING_SIZE`), in UTF-16 units.
const MAX_ALIAS: usize = 256;

/// `text` NUL-terminated in UTF-16, for wide-string APIs.
fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// Every capability of this crate on Windows.
#[derive(Clone, Copy, Debug, Default)]
pub struct Host;

impl Processes for Host {
    fn spawn_tree(
        &self,
        command: Command,
    ) -> io::Result<Spawned> {
        process::spawn_tree(command)
    }
    fn find_executable(
        &self,
        name: &str,
    ) -> Option<PathBuf> {
        exec::find_executable(name)
    }
}

impl HardwareSensors for Host {
    fn sources(&self) -> &'static [SourceKind] {
        &[
            SourceKind::Windows,
            SourceKind::Lhm,
        ]
    }
    fn accepts(
        &self,
        key: SourceKey,
    ) -> bool {
        matches!(key, SourceKey::LhmUrl)
    }
    fn backend(
        &self,
        kind: SourceKind,
        config: &Config,
    ) -> Result<Box<dyn SensorBackend>, CommandError> {
        match kind {
            SourceKind::Windows => Ok(Box::new(sensors::Native::new())),
            SourceKind::Lhm => Ok(Box::new(Lhm::new(
                config.lhm_url.clone(),
                config.command_timeout(),
            ))),
            other => Err(CommandError::new(
                "configuration",
                format!(
                    "sensor source {} is not available on Windows: use windows or lhm",
                    other.name()
                ),
            )),
        }
    }
    fn net_stats(
        &self,
        _config: &Config,
    ) -> Box<dyn NetStats> {
        Box::new(net::IpHelper)
    }
    fn cpu_stats(&self) -> Box<dyn CpuStats> {
        Box::new(cpu::SystemTimes)
    }
    /// An interface alias (`Ethernet`, `Wi-Fi 2`): 1..=256 UTF-16 units
    /// without control characters.
    fn valid_interface(
        &self,
        name: &str,
    ) -> bool {
        !name.is_empty()
            && name.encode_utf16().count() <= MAX_ALIAS
            && !name.chars().any(char::is_control)
    }
}

impl ServiceHost for Host {
    fn run(
        &self,
        name: &str,
        stop: &Stop,
        stop_wait: Duration,
        body: Box<dyn FnOnce() -> u8 + Send>,
    ) -> Result<u8, CommandError> {
        service::run(name, stop, stop_wait, body)
    }
}

impl ServiceInstaller for Host {
    fn install(
        &self,
        options: &Options,
    ) -> Result<Value, CommandError> {
        install::install(options)
    }
    fn uninstall(&self) -> Result<Value, CommandError> {
        install::uninstall()
    }
    fn status(&self) -> Result<Value, CommandError> {
        install::status()
    }
    fn control(
        &self,
        action: ServiceAction,
    ) -> Result<Value, CommandError> {
        install::control(action)
    }
    fn set_arguments(
        &self,
        arguments: &[String],
    ) -> Result<Value, CommandError> {
        install::set_arguments(arguments)
    }
    fn logs(
        &self,
        lines: Option<usize>,
        follow: bool,
    ) -> Result<(), CommandError> {
        install::logs(lines, follow)
    }
    fn service_name(&self) -> Option<&'static str> {
        Some(install::SERVICE)
    }
}
