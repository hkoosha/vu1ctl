//! `PATH` lookup: a candidate counts when it is a file with an execute bit.
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::{
    env,
    fs,
};

/// `name` in the first `PATH` directory holding it as an executable file.
pub(in crate::os) fn find_executable(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| {
            fs::metadata(candidate).is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
}
