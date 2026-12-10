//! The only writer of `vu1.toml`. Every save keeps the version it replaces as
//! `vu1.toml.bak`.
use std::ffi::OsString;
use std::path::{
    Path,
    PathBuf,
};
use std::{
    fs,
    io,
};

use super::config::{
    Config,
    MAX_FILE_BYTES,
};
use crate::control::error::CommandError;
use crate::control::os::PrivateFs;
use crate::control::store;

/// What `save` did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Saved {
    /// The file already held exactly this text; nothing was written.
    Unchanged,
    /// There was no file, so there is no backup.
    Created,
    /// The previous file became the backup.
    Replaced,
}

/// `path` with `.bak` appended: where `save` keeps the previous version.
pub fn backup_path(path: &Path) -> PathBuf {
    let mut name = OsString::from(path.as_os_str());
    name.push(".bak");
    PathBuf::from(name)
}

/// Writes `config` to `path` atomically, creating missing parent directories
/// private. A file with other contents is first copied to `backup_path(path)`,
/// replacing an older backup; a save that changes nothing writes nothing, so it
/// never overwrites the only useful backup.
pub fn save(
    path: &Path,
    config: &Config,
) -> Result<Saved, CommandError> {
    let text = config.to_toml()?;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        crate::control::os::host()
            .create_missing_dirs(parent)
            .map_err(|e| storage(parent, &e))?;
    }
    let previous = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(storage(path, &e)),
        Ok(_) => Some(store::read_bounded(path, MAX_FILE_BYTES)?),
    };
    let saved = match previous {
        Some(previous) if previous == text.as_bytes() => Saved::Unchanged,
        Some(previous) => {
            store::publish_file(&backup_path(path), &previous)?;
            store::publish_file(path, text.as_bytes())?;
            Saved::Replaced
        }
        None => {
            store::publish_file(path, text.as_bytes())?;
            Saved::Created
        }
    };
    Ok(saved)
}

fn storage(
    path: &Path,
    error: &io::Error,
) -> CommandError {
    CommandError::new("storage", format!("{}: {error}", path.display()))
}
