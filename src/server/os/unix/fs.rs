//! `PrivateFs` on Unix: mode 0700/0600, `O_NOFOLLOW`, fsync of the directory
//! after a rename; a replacement keeps the replaced file's owner and mode.
use std::borrow::Cow;
use std::fs::{
    self,
    File,
    OpenOptions,
};
use std::io;
use std::os::unix::fs::{
    DirBuilderExt,
    MetadataExt,
    OpenOptionsExt,
    PermissionsExt,
    chown,
};
use std::path::Path;
use std::time::Instant;

use crate::server::os::{
    Host,
    PrivateFs,
    ReplaceError,
};

impl PrivateFs for Host {
    fn create_private_dir(
        &self,
        path: &Path,
    ) -> io::Result<()> {
        fs::create_dir_all(path)?;
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "state path must be a real directory",
            ));
        }
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
    }
    fn create_missing_dirs(
        &self,
        path: &Path,
    ) -> io::Result<()> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
    }
    fn open_private_file(
        &self,
        path: &Path,
    ) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
    }
    fn create_private_file(
        &self,
        path: &Path,
    ) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
    }
    fn open_regular_no_follow(
        &self,
        path: &Path,
    ) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
    }
    /// `rename` is atomic on Unix; syncing the directory makes it durable.
    fn replace_durably(
        &self,
        temporary: &Path,
        destination: &Path,
        _deadline: Instant,
    ) -> Result<(), ReplaceError> {
        keep_access(temporary, destination);
        fs::rename(temporary, destination)
            .map_err(ReplaceError::NotReplaced)?;
        let parent = destination.parent().unwrap_or(Path::new("."));
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(ReplaceError::NotConfirmed)
    }
    fn display_path<'a>(
        &self,
        path: &'a Path,
    ) -> Cow<'a, Path> {
        Cow::Borrowed(path)
    }
}

/// Gives `temporary` the owner, group and permission bits of the regular
/// file `destination`, so a rewrite keeps who can read it (a root-owned
/// configuration a service account reads through its group stays readable).
/// When there is no such file, or this process may not hand the file to
/// that owner, `temporary` stays private.
fn keep_access(
    temporary: &Path,
    destination: &Path,
) {
    let Ok(old) = fs::symlink_metadata(destination)
    else {
        return;
    };
    if old.is_file()
        && chown(temporary, Some(old.uid()), Some(old.gid())).is_ok()
    {
        let _ = fs::set_permissions(
            temporary,
            fs::Permissions::from_mode(old.mode() & 0o777),
        );
    }
}
