//! `vu1ctl install`: the choices it takes and the configuration files the
//! services need before their first start. Registering the services is the
//! OS host's part (`os::ServiceInstaller`).
use std::fs;
use std::io::{
    self,
    Write,
};
use std::path::Path;

use crate::serial::os::SerialPorts;
use crate::server::rpc::RpcError;
use crate::server::target::Target;

/// Where the services' configuration, state and logs live (Windows; Linux
/// and macOS install machine-wide only).
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Scope {
    /// The installing user's directories, so CLI defaults act on the files
    /// the services use
    User,
    /// Machine-wide directories, independent of any user
    Machine,
}

pub struct Options {
    /// `None` is this OS's default: `User` on Windows, `Machine` elsewhere.
    pub scope: Option<Scope>,
    /// The hub's serial port for a daemon configuration `install` creates;
    /// `None` detects the single attached hub.
    pub serial_port: Option<String>,
}

fn storage(
    path: &Path,
    error: &io::Error,
) -> RpcError {
    RpcError::new("storage", format!("{}: {error}", path.display()))
}

/// The daemon configuration `install` creates at `path`, or `None` when the
/// file exists. It names `serial_port`, else the single attached hub; with
/// neither it fails before anything is written.
pub fn daemon_config(
    path: &Path,
    serial_port: Option<&str>,
) -> Result<Option<String>, RpcError> {
    if path.try_exists().map_err(|e| storage(path, &e))? {
        return Ok(None);
    }
    let serial = crate::serial::os::host();
    let port = match serial_port {
        Some(text) => serial.parse_name(text).ok_or_else(|| {
            RpcError::validation(format!(
                "--serial-port must be {}",
                serial.name_hint()
            ))
        })?,
        None => match Target::auto_serial() {
            Ok(Target::Serial(identity)) => identity.name().clone(),
            Ok(_) => unreachable!("auto_serial selects a serial target"),
            Err(error) => {
                return Err(RpcError::new(
                    error.code,
                    format!(
                        "{} does not exist and {}: connect the hub, or pass --serial-port",
                        path.display(),
                        error.message
                    ),
                ));
            }
        },
    };
    Ok(Some(format!(
        "# Created by `vu1ctl install`; examples/config.toml lists every key.\n\
         serial_port = {}\n",
        toml::Value::String(port.as_str().to_owned())
    )))
}

/// What `install` writes to a missing `vu1.toml`: no bindings yet.
pub const SENSORS_CONFIG: &str = "# Created by `vu1ctl install`. Bind dials with \
                                  `vu1ctl sensors preset` or `vu1ctl sensors \
                                  bind`;\n# the running service applies changes \
                                  within a tick.\n";

/// Writes `text` to the new file `path`, creating its directory.
pub fn create(
    path: &Path,
    text: &str,
) -> Result<(), RpcError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| storage(parent, &e))?;
    }
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .map_err(|e| storage(path, &e))
}
