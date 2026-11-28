//! The OS boundary of `serial`, and the only file in that module with OS
//! `cfg` attributes: the serial capability every host provides, the portable
//! types it uses, and the selection of this OS's host.
use crate::serial::Error;
use crate::serial::transport::{
    SerialPortPath,
    Transport,
};

mod port;
#[cfg(unix)]
mod unix;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
compile_error!("vu1-serial supports Linux, macOS and Windows");

#[cfg(target_os = "linux")]
pub use linux::Host;
#[cfg(target_os = "macos")]
pub use macos::Host;
#[cfg(windows)]
pub use windows::Host;

/// USB vendor and product id of a serial bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsbId {
    pub vid: u16,
    pub pid: u16,
}

/// A port proven to be a serial device. Two identities are equal only when
/// they name the same device: a port replaced under the same name (another
/// device node, a re-plugged adapter on Unix) compares unequal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortIdentity {
    name: SerialPortPath,
    /// Device and inode on Unix; none where the name is the identity.
    device: Option<(u64, u64)>,
}
impl PortIdentity {
    /// The port's canonical name, the one `SerialPorts::open` takes.
    pub fn name(&self) -> &SerialPortPath {
        &self.name
    }
}

/// What the controller needs from the OS for serial I/O; no syscalls leak out.
pub trait SerialPorts: Send + Sync {
    /// `text` as this OS names a serial port (an absolute device path on Unix;
    /// `COM3` or `\\.\COM10` on Windows), or `None` when it is not a port name
    /// here.
    fn parse_name(
        &self,
        text: &str,
    ) -> Option<SerialPortPath>;
    /// What `parse_name` accepts, for messages: "an explicit absolute device
    /// path".
    fn name_hint(&self) -> &'static str;
    /// Attached ports with this USB identity, one entry per physical device.
    fn find_usb(
        &self,
        id: UsbId,
    ) -> Result<Vec<SerialPortPath>, Error>;
    /// Proves `name` is a serial device and returns the identity a later call
    /// compares against. `InvalidInput`: not a serial port; `PortBusy`: owned
    /// by another process; `PortUnavailable`: cannot be examined.
    fn identify(
        &self,
        name: &SerialPortPath,
    ) -> Result<PortIdentity, Error>;
    /// Opens 115200 8N1 exclusively; another owner is `Error::PortBusy`.
    fn open(
        &self,
        name: &SerialPortPath,
    ) -> Result<Box<dyn Transport>, Error>;
}

/// This OS's implementation of every capability in this crate.
pub fn host() -> &'static Host {
    &Host
}
