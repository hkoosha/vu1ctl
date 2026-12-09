//! `UserDirs` on Windows: Known Folders rather than environment variables, so
//! redirected profiles work.
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::{
    ptr,
    slice,
};

use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_LocalAppData,
    FOLDERID_ProgramData,
    FOLDERID_RoamingAppData,
    KF_FLAG_DEFAULT,
    SHGetKnownFolderPath,
};
use windows_sys::core::GUID;

use crate::control::os::{
    Host,
    UserDirs,
};

/// The current user's known folder `id`, called `name` in errors.
fn known_folder(
    id: &GUID,
    name: &str,
) -> Result<PathBuf, String> {
    let mut path = ptr::null_mut();
    // SAFETY: `id` is a valid GUID, a null token means the current user, and
    // `path` receives a string this function frees.
    let status = unsafe {
        SHGetKnownFolderPath(
            id,
            KF_FLAG_DEFAULT as u32,
            ptr::null_mut(),
            &mut path,
        )
    };
    let result = if status < 0 || path.is_null() {
        Err(format!(
            "cannot locate the {name} folder (HRESULT {:#010x})",
            status as u32
        ))
    }
    else {
        let mut length = 0;
        // SAFETY: on success `path` is NUL-terminated, so every unit up to
        // and including the NUL is readable.
        while unsafe { *path.add(length) } != 0 {
            length += 1;
        }
        // SAFETY: the `length` units before the NUL are initialized.
        let wide = unsafe { slice::from_raw_parts(path, length) };
        Ok(PathBuf::from(OsString::from_wide(wide)))
    };
    // SAFETY: allocated by SHGetKnownFolderPath (or null, which is allowed)
    // and freed exactly once, after its last use.
    unsafe { CoTaskMemFree(path.cast()) };
    result
}

impl UserDirs for Host {
    /// `FOLDERID_RoamingAppData\vu1` (`%APPDATA%\vu1`).
    fn config_dir(&self) -> Result<PathBuf, String> {
        Ok(known_folder(&FOLDERID_RoamingAppData, "roaming AppData")?
            .join("vu1"))
    }
    /// `FOLDERID_ProgramData\vu1` (`%ProgramData%\vu1`), where a machine
    /// `install` puts them.
    fn machine_config_dir(&self) -> Result<PathBuf, String> {
        Ok(known_folder(&FOLDERID_ProgramData, "ProgramData")?.join("vu1"))
    }
    /// `FOLDERID_LocalAppData\vu1\state` (`%LOCALAPPDATA%\vu1\state`).
    fn state_dir(&self) -> Result<PathBuf, String> {
        Ok(known_folder(&FOLDERID_LocalAppData, "local AppData")?
            .join("vu1")
            .join("state"))
    }
}
