//! The OS boundary of `server`, and the only file in that module with OS
//! `cfg` attributes: the capability traits, the portable types they use, and
//! the selection of this OS's host. Serial I/O is `crate::serial::os`.
use std::borrow::Cow;
use std::fs::File;
use std::io::{
    self,
    BufRead,
    Read,
    Write,
};
use std::path::{
    Path,
    PathBuf,
};
use std::sync::atomic::{
    AtomicBool,
    Ordering,
};
use std::sync::{
    Arc,
    Condvar,
    Mutex,
};
use std::time::{
    Duration,
    Instant,
};

use crate::server::rpc::RpcError;

#[cfg(unix)]
mod unix;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
compile_error!("vu1-server supports Linux, macOS and Windows");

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

/// Why `PrivateFs::replace_durably` failed.
#[derive(Debug)]
pub enum ReplaceError {
    /// The destination still holds its previous content.
    NotReplaced(io::Error),
    /// The destination holds the new content, but the OS could not confirm
    /// that the replacement survives a crash.
    NotConfirmed(io::Error),
}

/// Files and directories only this user can read, written so a crash leaves
/// either the old or the new content.
pub trait PrivateFs: Sync {
    /// Creates `path` and missing parents. `path` must end up a real
    /// directory (not a link or reparse point) that only this user (on
    /// Windows also SYSTEM and Administrators) can access; files created in
    /// it inherit that.
    fn create_private_dir(
        &self,
        path: &Path,
    ) -> io::Result<()>;
    /// Creates the missing directories of `path` private; existing ones keep
    /// their permissions and may be links.
    fn create_missing_dirs(
        &self,
        path: &Path,
    ) -> io::Result<()>;
    /// Opens, creating it private when missing, a file for reading and
    /// writing without following a final link.
    fn open_private_file(
        &self,
        path: &Path,
    ) -> io::Result<File>;
    /// Creates a new private file for writing; fails when anything exists.
    fn create_private_file(
        &self,
        path: &Path,
    ) -> io::Result<File>;
    /// Opens for reading without following a final link and without blocking
    /// on a FIFO or device; the caller checks that it is a regular file.
    fn open_regular_no_follow(
        &self,
        path: &Path,
    ) -> io::Result<File>;
    /// Replaces `destination` with the synced file `temporary` in the same
    /// directory, retrying transient sharing failures until `deadline`. On
    /// Unix the new file takes over the replaced regular file's owner, group
    /// and permission bits when this process may set them.
    fn replace_durably(
        &self,
        temporary: &Path,
        destination: &Path,
        deadline: Instant,
    ) -> Result<(), ReplaceError>;
    /// `path` for messages, without OS-internal prefixes that I/O needs.
    fn display_path<'a>(
        &self,
        path: &'a Path,
    ) -> Cow<'a, Path>;
}

/// Default locations; all are absolute.
pub trait UserDirs: Sync {
    /// Where the user's `config.toml` and `vu1.toml` live.
    fn config_dir(&self) -> Result<PathBuf, String>;
    /// Where machine-wide `config.toml` and `vu1.toml` live, those `install`
    /// sets up; used for each file missing from `config_dir`.
    fn machine_config_dir(&self) -> Result<PathBuf, String>;
    /// The daemon's state directory.
    fn state_dir(&self) -> Result<PathBuf, String>;
}

/// The process-wide stop request: set by OS stop signals (`StopSignals`), by
/// a service manager, or by the program itself.
#[derive(Clone, Debug, Default)]
pub struct Stop {
    flag: Arc<AtomicBool>,
    waiters: Arc<(Mutex<bool>, Condvar)>,
}
impl Stop {
    pub fn new() -> Self {
        Self::default()
    }
    /// Installs this OS's stop handlers once per process and returns the stop
    /// they trigger.
    pub fn install() -> io::Result<Self> {
        let stop = Self::new();
        host().install(&stop)?;
        Ok(stop)
    }
    /// The flag polled by workers; set once stop is requested.
    pub fn flag(&self) -> &Arc<AtomicBool> {
        &self.flag
    }
    pub fn is_stopped(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }
    /// Requests stop and wakes `wait`ers.
    pub fn trigger(&self) {
        self.flag.store(true, Ordering::Release);
        let (stopped, wake) = &*self.waiters;
        *stopped.lock().unwrap_or_else(|e| e.into_inner()) = true;
        wake.notify_all();
    }
    /// Blocks until stop is requested through `trigger`, or until the flag
    /// is set directly (seen within 100 ms).
    pub fn wait(&self) {
        let (stopped, wake) = &*self.waiters;
        let mut guard = stopped.lock().unwrap_or_else(|e| e.into_inner());
        while !*guard && !self.is_stopped() {
            guard = wake
                .wait_timeout(guard, Duration::from_millis(100))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

/// The OS's requests to stop this process.
pub trait StopSignals: Sync {
    /// Routes stop requests to `stop.trigger()`: SIGINT and SIGTERM on Unix;
    /// Ctrl+C, Ctrl+Break, console close, logoff and shutdown on Windows.
    fn install(
        &self,
        stop: &Stop,
    ) -> io::Result<()>;
}

/// Standard input that gives up on stop.
pub trait Stdin: Sync {
    /// A duplicate of this process's standard input, owned by the caller.
    fn duplicate(&self) -> io::Result<File>;
    /// `input` (a file, pipe or console) as a reader that fails with
    /// `ErrorKind::Interrupted` within 100 ms of any of `stops` being set and
    /// that releases everything it started when dropped.
    fn interruptible(
        &self,
        input: File,
        stops: Vec<Arc<AtomicBool>>,
    ) -> io::Result<Box<dyn BufRead + Send>>;
}

/// A connected local socket.
pub trait LocalStream: Read + Write + Send {
    fn set_read_timeout(
        &self,
        timeout: Option<Duration>,
    ) -> io::Result<()>;
    fn set_write_timeout(
        &self,
        timeout: Option<Duration>,
    ) -> io::Result<()>;
    fn shutdown_write(&self) -> io::Result<()>;
}
/// A listening local socket that removes its own socket file when dropped.
pub trait LocalListener: Send {
    /// A waiting peer; `ErrorKind::WouldBlock` when there is none.
    fn accept(&self) -> io::Result<Box<dyn LocalStream>>;
}
/// Filesystem-named local sockets (AF_UNIX).
pub trait LocalSockets: Sync {
    /// Why this OS offers no local sockets, or `None` when it does.
    fn unsupported(&self) -> Option<&'static str>;
    /// The canonical path when `path` names an existing local socket.
    fn socket_at(
        &self,
        path: &Path,
    ) -> io::Result<Option<PathBuf>>;
    fn connect(
        &self,
        path: &Path,
        timeout: Duration,
    ) -> Result<Box<dyn LocalStream>, RpcError>;
    /// Binds `path` with owner-only access, non-blocking.
    fn listen(
        &self,
        path: &Path,
    ) -> io::Result<Box<dyn LocalListener>>;
}
