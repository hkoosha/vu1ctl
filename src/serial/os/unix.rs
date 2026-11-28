//! Serial naming, identity and exclusive open shared by Linux and macOS.
use std::fs;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{
    FileTypeExt,
    MetadataExt,
    OpenOptionsExt,
};
use std::path::Path;

use super::{
    PortIdentity,
    port,
};
use crate::serial::Error;
use crate::serial::transport::{
    SerialPortPath,
    Transport,
};

/// An absolute device path.
pub(super) fn parse_name(text: &str) -> Option<SerialPortPath> {
    if Path::new(text).is_absolute() {
        SerialPortPath::try_from_str(text).ok()
    }
    else {
        None
    }
}

pub(super) const NAME_HINT: &str = "an explicit absolute device path";

/// A character device that `tcgetattr` accepts, named by its canonical path
/// and identified by device and inode.
pub(super) fn identify(name: &SerialPortPath) -> Result<PortIdentity, Error> {
    let path = Path::new(name.as_str());
    let unavailable =
        |e: std::io::Error| Error::PortUnavailable(format!("{name}: {e}"));
    let canonical = fs::canonicalize(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            Error::InvalidInput(format!("{name}: path does not exist"))
        }
        else {
            unavailable(e)
        }
    })?;
    let metadata = fs::metadata(&canonical).map_err(unavailable)?;
    if !metadata.file_type().is_char_device() {
        return Err(Error::InvalidInput(format!(
            "{name}: not a serial/TTY character device"
        )));
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
        .open(&canonical)
        .map_err(|error| {
            if error.raw_os_error() == Some(libc::EBUSY) {
                Error::PortBusy(format!("{name}: {error}"))
            }
            else {
                unavailable(error)
            }
        })?;
    let opened = file.metadata().map_err(unavailable)?;
    if opened.dev() != metadata.dev() || opened.ino() != metadata.ino() {
        return Err(Error::InvalidInput(format!(
            "{name}: TTY identity changed during classification"
        )));
    }
    let mut attributes = std::mem::MaybeUninit::<libc::termios>::uninit();
    // tcgetattr proves terminal identity; names alone never grant serial mode.
    if unsafe { libc::tcgetattr(file.as_raw_fd(), attributes.as_mut_ptr()) }
        != 0
    {
        return Err(Error::InvalidInput(format!(
            "{name}: character device is not an OS-identified serial/TTY port"
        )));
    }
    let canonical = canonical
        .into_os_string()
        .into_string()
        .ok()
        .and_then(|path| SerialPortPath::try_make(path).ok())
        .ok_or_else(|| {
            Error::InvalidInput(format!("{name}: device path must be UTF-8"))
        })?;
    Ok(PortIdentity {
        name: canonical,
        device: Some((metadata.dev(), metadata.ino())),
    })
}

/// Opens with TIOCEXCL plus an exclusive flock on the device, so symlinked
/// paths and other flock-aware processes report port-busy.
pub(super) fn open(name: &SerialPortPath) -> Result<Box<dyn Transport>, Error> {
    port::open(port::builder(name).exclusive(true)).map_err(|error| {
        // On Unix `serialport` reports exactly two failures as `NoDevice`:
        // EBUSY from TIOCEXCL and EWOULDBLOCK from the exclusive flock.
        if error.kind() == serialport::ErrorKind::NoDevice {
            Error::PortBusy(format!("{name}: {error}"))
        }
        else {
            Error::PortUnavailable(format!("{name}: {error}"))
        }
    })
}
