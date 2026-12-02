//! `vu1ctl install` and `vu1ctl service`: the choices they take and the
//! configuration file the service needs before its first start. Registering
//! and controlling the service is the OS host's part
//! (`os::ServiceInstaller`).
use std::fs;
use std::io::{
    self,
    Write,
};
use std::path::Path;

use crate::server::rpc::RpcError;

/// Where the service's `vu1.toml` and logs live (Windows; Linux and macOS
/// install machine-wide only).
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
    /// The hub's serial port the service opens; `None` passes
    /// `--auto-serial`, which finds the single attached hub at every start.
    pub serial_port: Option<String>,
}

/// What `vu1ctl service` asks the service manager to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceAction {
    Start,
    Stop,
    /// Stop if running, then start; picks up an edited definition.
    Restart,
    /// Start with the system.
    Enable,
    /// Not with the system; starting it by hand still works.
    Disable,
}

fn storage(
    path: &Path,
    error: &io::Error,
) -> RpcError {
    RpcError::new("storage", format!("{}: {error}", path.display()))
}

/// Fails when a `vu1.toml` at `path` that `install` would keep does not load
/// on this OS (another OS's sensor source, for one), so the service is never
/// set up to fail at its first start. A missing file is fine: `install`
/// writes one.
pub fn check_sensors_config(path: &Path) -> Result<(), RpcError> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => crate::sensors::config::Config::load(path)
            .map(drop)
            .map_err(|error| {
                RpcError::new(
                    error.code,
                    format!(
                        "the service would fail to start: {}; fix that file or move it away so install writes a new one",
                        error.message
                    ),
                )
            }),
    }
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

#[cfg(test)]
mod tests {
    use super::check_sensors_config;
    use crate::os::HardwareSensors;
    use crate::sensors::config::SourceKind;

    #[test]
    fn a_kept_config_with_another_os_source_fails_install_early() {
        let directory = std::env::temp_dir()
            .join(format!("vu1-install-check-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("vu1.toml");
        assert!(check_sensors_config(&path).is_ok(), "missing is fine");
        let foreign = [
            SourceKind::Sensors,
            SourceKind::Smc,
            SourceKind::Lhm,
        ]
        .into_iter()
        .find(|kind| !crate::os::host().sources().contains(kind))
        .unwrap();
        std::fs::write(&path, format!("source = \"{}\"\n", foreign.name()))
            .unwrap();
        let error = check_sensors_config(&path).unwrap_err();
        assert!(
            error.message.contains("would fail to start"),
            "{}",
            error.message
        );
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
