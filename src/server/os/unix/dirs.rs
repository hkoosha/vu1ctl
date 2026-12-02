//! `UserDirs` on Linux and macOS: the XDG base directories. macOS keeps them
//! too: `vu1ctl` is a CLI and daemon, not an app bundle.
use std::env;
use std::path::PathBuf;

use crate::server::os::{
    Host,
    UserDirs,
};

/// `$variable`, else `$HOME/fallback`; empty values count as unset.
fn base_directory(
    variable: &str,
    fallback: &str,
) -> Result<PathBuf, String> {
    let path = match env::var_os(variable).filter(|v| !v.is_empty()) {
        Some(value) => PathBuf::from(value),
        None => PathBuf::from(
            env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .ok_or_else(|| format!("set {variable} or HOME"))?,
        )
        .join(fallback),
    };
    if !path.is_absolute() {
        return Err(format!("{variable}/HOME must select an absolute path"));
    }
    Ok(path)
}

impl UserDirs for Host {
    fn config_dir(&self) -> Result<PathBuf, String> {
        Ok(base_directory("XDG_CONFIG_HOME", ".config")?.join("vu1"))
    }
    fn machine_config_dir(&self) -> Result<PathBuf, String> {
        Ok(PathBuf::from(Host::MACHINE_CONFIG_DIR))
    }
    fn state_dir(&self) -> Result<PathBuf, String> {
        Ok(base_directory("XDG_STATE_HOME", ".local/state")?.join("vu1"))
    }
}
