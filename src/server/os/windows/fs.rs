//! `PrivateFs` on Windows: a protected DACL (this process's user, SYSTEM and
//! Administrators) that files inherit, reparse points refused, and
//! `MoveFileExW` with write-through for replacement.
use std::borrow::Cow;
use std::ffi::OsStr;
use std::fs::{
    self,
    File,
    OpenOptions,
};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{
    MetadataExt,
    OpenOptionsExt,
};
use std::path::{
    Path,
    PathBuf,
};
use std::time::{
    Duration,
    Instant,
};
use std::{
    io,
    mem,
    ptr,
    thread,
};

use windows_sys::Win32::Foundation::{
    CloseHandle,
    ERROR_ACCESS_DENIED,
    ERROR_SHARING_VIOLATION,
    HANDLE,
    LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW,
    SDDL_REVISION_1,
    SE_FILE_OBJECT,
    SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACL,
    DACL_SECURITY_INFORMATION,
    GetSecurityDescriptorDacl,
    GetTokenInformation,
    PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR,
    TOKEN_QUERY,
    TOKEN_USER,
    TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_OPEN_REPARSE_POINT,
    MOVEFILE_REPLACE_EXISTING,
    MOVEFILE_WRITE_THROUGH,
    MoveFileExW,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess,
    OpenProcessToken,
};

use crate::server::os::{
    Host,
    PrivateFs,
    ReplaceError,
};

/// Pause between attempts while another process (often antivirus) holds the
/// destination.
const REPLACE_RETRY: Duration = Duration::from_millis(50);

/// `text` as a NUL-terminated UTF-16 string.
fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// The string form (`S-1-5-…`) of this process's token user: the
/// interactive user, or the virtual account of a service.
fn user_sid() -> io::Result<String> {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: the pseudo handle of this process and an out pointer.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut needed = 0;
    // SAFETY: a size query: no buffer, `needed` receives the size.
    unsafe {
        GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut needed)
    };
    // u64 storage keeps TOKEN_USER (pointer-aligned) aligned.
    let mut buffer =
        vec![0_u64; (needed as usize).div_ceil(mem::size_of::<u64>())];
    // SAFETY: `buffer` holds at least `needed` bytes.
    let queried = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    };
    let error = io::Error::last_os_error();
    // SAFETY: opened above, closed once.
    unsafe { CloseHandle(token) };
    if queried == 0 {
        return Err(error);
    }
    // SAFETY: on success the buffer starts with a TOKEN_USER whose SID
    // points into the same buffer.
    let sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let mut text = ptr::null_mut();
    // SAFETY: a valid SID; `text` receives a LocalAlloc'ed string.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut length = 0;
    // SAFETY: NUL-terminated on success.
    while unsafe { *text.add(length) } != 0 {
        length += 1;
    }
    // SAFETY: the `length` units before the NUL are initialized.
    let units = unsafe { std::slice::from_raw_parts(text, length) };
    let sid = String::from_utf16_lossy(units);
    // SAFETY: allocated by ConvertSidToStringSidW, freed once after use.
    unsafe { LocalFree(text.cast()) };
    Ok(sid)
}

/// Replaces the DACL of `path` with a protected one granting full control
/// to this process's user, SYSTEM and Administrators, inherited by
/// everything created below it.
fn protect(path: &Path) -> io::Result<()> {
    let sddl = format!(
        "D:P(A;OICI;FA;;;{})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)",
        user_sid()?
    );
    let sddl = wide(OsStr::new(&sddl));
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: a NUL-terminated SDDL string; `descriptor` receives a
    // LocalAlloc'ed security descriptor.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let (mut present, mut defaulted) = (0, 0);
    let mut dacl: *mut ACL = ptr::null_mut();
    // SAFETY: a valid descriptor; the DACL points into it.
    let result = if unsafe {
        GetSecurityDescriptorDacl(
            descriptor,
            &mut present,
            &mut dacl,
            &mut defaulted,
        )
    } == 0
    {
        Err(io::Error::last_os_error())
    }
    else {
        let name = wide(path.as_os_str());
        // SAFETY: a NUL-terminated path and the DACL of `descriptor`, which
        // outlives the call.
        match unsafe {
            SetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                dacl,
                ptr::null(),
            )
        } {
            0 => Ok(()),
            code => Err(io::Error::from_raw_os_error(code as i32)),
        }
    };
    // SAFETY: allocated by the conversion above, freed once after use.
    unsafe { LocalFree(descriptor) };
    result
}

/// Whether `metadata` is of a reparse point (symbolic link, junction).
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// `file` unless it was opened as a reparse point itself.
fn refuse_reparse_point(file: File) -> io::Result<File> {
    if is_reparse_point(&file.metadata()?) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to follow a symbolic link or junction",
        ));
    }
    Ok(file)
}

impl PrivateFs for Host {
    fn create_private_dir(
        &self,
        path: &Path,
    ) -> io::Result<()> {
        fs::create_dir_all(path)?;
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_dir() || is_reparse_point(&meta) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "state path must be a real directory",
            ));
        }
        protect(path)
    }
    fn create_missing_dirs(
        &self,
        path: &Path,
    ) -> io::Result<()> {
        let missing: Vec<PathBuf> = path
            .ancestors()
            .take_while(|ancestor| {
                !ancestor.as_os_str().is_empty()
                    && fs::symlink_metadata(ancestor).is_err()
            })
            .map(Path::to_path_buf)
            .collect();
        for directory in missing.iter().rev() {
            match fs::create_dir(directory) {
                Ok(()) => protect(directory)?,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
    fn open_private_file(
        &self,
        path: &Path,
    ) -> io::Result<File> {
        refuse_reparse_point(
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)?,
        )
    }
    fn create_private_file(
        &self,
        path: &Path,
    ) -> io::Result<File> {
        OpenOptions::new().write(true).create_new(true).open(path)
    }
    fn open_regular_no_follow(
        &self,
        path: &Path,
    ) -> io::Result<File> {
        refuse_reparse_point(
            OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)?,
        )
    }
    /// `MoveFileExW` with write-through is durable once it returns; access
    /// and sharing failures (a scanner holding the destination) are retried
    /// until `deadline`.
    fn replace_durably(
        &self,
        temporary: &Path,
        destination: &Path,
        deadline: Instant,
    ) -> Result<(), ReplaceError> {
        let from = wide(temporary.as_os_str());
        let to = wide(destination.as_os_str());
        loop {
            // SAFETY: two NUL-terminated paths.
            if unsafe {
                MoveFileExW(
                    from.as_ptr(),
                    to.as_ptr(),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            } != 0
            {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            let transient = matches!(
                error.raw_os_error().map(|code| code as u32),
                Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
            );
            if !transient || Instant::now() + REPLACE_RETRY > deadline {
                return Err(ReplaceError::NotReplaced(error));
            }
            thread::sleep(REPLACE_RETRY);
        }
    }
    /// Strips the `\\?\` (and `\\?\UNC\`) prefix `fs::canonicalize` adds.
    fn display_path<'a>(
        &self,
        path: &'a Path,
    ) -> Cow<'a, Path> {
        let Some(text) = path.to_str()
        else {
            return Cow::Borrowed(path);
        };
        if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
            Cow::Owned(PathBuf::from(format!(r"\\{share}")))
        }
        else if let Some(local) = text.strip_prefix(r"\\?\") {
            Cow::Borrowed(Path::new(local))
        }
        else {
            Cow::Borrowed(path)
        }
    }
}
