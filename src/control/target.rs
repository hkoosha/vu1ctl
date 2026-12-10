use std::fs;
use std::path::{
    MAIN_SEPARATOR,
    Path,
};

use crate::control::error::CommandError;
use crate::serial::os::{
    PortIdentity,
    SerialPorts,
};
use crate::serial::transport::SerialPortPath;

/// The hub's serial port, proven to be a serial port when selected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target(PortIdentity);

impl Target {
    /// `--target PORT`; else with `auto` (`-a`, or `auto_serial = true` in
    /// vu1.toml) the single attached hub. Neither is an error: a serial
    /// device that merely looks like a hub is never written to unasked.
    pub fn select(
        value: Option<&str>,
        auto: bool,
    ) -> Result<Self, CommandError> {
        match (value, auto) {
            (Some(value), _) => Self::parse(value),
            (None, true) => Self::auto_serial(),
            (None, false) => Err(CommandError::validation(
                "no hub selected: give --target PORT, or -a/--auto-serial to use the single attached hub (auto_serial = true in vu1.toml makes -a the default)",
            )),
        }
    }

    /// The serial port named by `value`: a device path (or a symlink to one),
    /// or on Windows `COMn`.
    pub fn parse(value: &str) -> Result<Self, CommandError> {
        if value.is_empty() || value.trim() != value {
            return Err(CommandError::validation(
                "target is empty or contains surrounding whitespace",
            ));
        }
        let serial = crate::serial::os::host();
        if let Some(name) = serial.parse_name(value) {
            return identify(&name).map(Self);
        }
        let path = Path::new(value);
        let exists = match fs::symlink_metadata(path) {
            Ok(_) => true,
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    || !path_shaped(value) =>
            {
                false
            }
            Err(error) => return Err(stat_error(error)),
        };
        if !exists {
            return Err(CommandError::validation(format!(
                "target {value} does not exist (expected {})",
                serial.name_hint()
            )));
        }
        // A relative path names the port by its absolute form.
        let absolute = std::path::absolute(path).map_err(stat_error)?;
        match absolute.to_str().and_then(|text| serial.parse_name(text)) {
            Some(name) => identify(&name).map(Self),
            None => Err(CommandError::validation(format!(
                "path is not a serial port (expected {})",
                serial.name_hint()
            ))),
        }
    }

    /// The single attached hub: the only USB discovery the CLI performs, never
    /// a fallback for a failed `--target`.
    pub fn auto_serial() -> Result<Self, CommandError> {
        let port = crate::serial::transport::find_hub_port()
            .map_err(crate::control::operation::hardware)?;
        identify(&port).map(Self)
    }

    /// The port's name, as it is opened.
    pub fn port(&self) -> &SerialPortPath {
        self.0.name()
    }
}

fn stat_error(error: std::io::Error) -> CommandError {
    CommandError::new("target_stat", error.to_string())
}
/// Text that can only mean a filesystem path: absolute, relative to `.`, or
/// with a path separator.
fn path_shaped(value: &str) -> bool {
    Path::new(value).is_absolute()
        || value.starts_with('.')
        || value.contains('/')
        || value.contains(MAIN_SEPARATOR)
}
/// `name` proven to be a serial port, with errors in target terms.
fn identify(name: &SerialPortPath) -> Result<PortIdentity, CommandError> {
    crate::serial::os::host()
        .identify(name)
        .map_err(|error| match error {
            crate::serial::Error::InvalidInput(message) => {
                CommandError::validation(message)
            }
            crate::serial::Error::PortBusy(_) => {
                CommandError::new("port_busy", error.to_string())
            }
            error => CommandError::new("target_stat", error.to_string()),
        })
}
