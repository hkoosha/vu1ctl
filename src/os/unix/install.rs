//! What the systemd and launchd installers share: the hub selection the
//! service runs with, the root-owned files they write and running the
//! service manager's tools for `vu1ctl service`.
//!
//! `install` only writes files: it never runs the service manager, so
//! loading, enabling and starting the service stay with the administrator
//! (or `vu1ctl service`). Nothing here checks for root: without it the first
//! write, or the service manager, fails, and that error is the report.
use std::fmt::Display;
use std::fs::{
    self,
    OpenOptions,
    Permissions,
};
use std::io::{
    self,
    Write,
};
use std::os::unix::fs::{
    OpenOptionsExt,
    PermissionsExt,
    fchown,
    lchown,
};
use std::path::Path;
use std::process::{
    Command,
    ExitStatus,
    Stdio,
};

use crate::install::{
    Options,
    Scope,
};
use crate::server::rpc::RpcError;
use crate::server::target::Target;

/// The command the service runs; the service manager finds it on its own
/// executable search path when the service starts.
pub(in crate::os) const PROGRAM: &str = "vu1ctl";

pub(in crate::os) fn storage(
    path: &Path,
    error: impl Display,
) -> RpcError {
    RpcError::new("storage", format!("{}: {error}", path.display()))
}

/// Linux and macOS install a machine-wide service only: its configuration
/// must not be something a user account can change. PawnIO is a Windows
/// driver.
pub(in crate::os) fn require_machine_scope(
    options: &Options
) -> Result<(), RpcError> {
    if options.pawnio() {
        return Err(RpcError::validation(
            "--with-pawnio, --insecure and the other PawnIO options are for \
             Windows, where they install PawnIO; Linux reads CPU sensors \
             through hwmon and macOS through the SMC",
        ));
    }
    match options.scope {
        Some(Scope::User) => Err(RpcError::validation(
            "--scope user is for Windows; on Linux and macOS install sets up a \
             machine-wide service whose configuration only root can change",
        )),
        Some(Scope::Machine) | None => Ok(()),
    }
}

/// The global `vu1ctl` arguments with which the service reaches the hub
/// directly over serial, no daemon: `--target PORT` for `--serial-port`,
/// else `--auto-serial`, which finds the single attached hub again at every
/// start.
pub(in crate::os) fn hub_args(
    options: &Options
) -> Result<Vec<String>, RpcError> {
    let Some(port) = &options.serial_port
    else {
        return Ok(vec!["--auto-serial".into()]);
    };
    if !Path::new(port).is_absolute() {
        return Err(RpcError::validation(
            "--serial-port must be an absolute device path",
        ));
    }
    match Target::parse(Some(port))? {
        Target::Serial(_) => Ok(vec![
            "--target".into(),
            port.clone(),
        ]),
        _ => Err(RpcError::validation(format!(
            "--serial-port {port} is not a serial port"
        ))),
    }
}

fn set_access(
    path: &Path,
    mode: u32,
) -> Result<(), RpcError> {
    lchown(path, Some(0), Some(0))
        .and_then(|()| fs::set_permissions(path, Permissions::from_mode(mode)))
        .map_err(|e| storage(path, e))
}

/// Creates directory `path` and its missing parents, then makes it root's
/// with `mode`, also when it existed; a link or other file there is refused.
pub(in crate::os) fn directory(
    path: &Path,
    mode: u32,
) -> Result<(), RpcError> {
    fs::create_dir_all(path).map_err(|e| storage(path, e))?;
    let metadata = fs::symlink_metadata(path).map_err(|e| storage(path, e))?;
    if !metadata.is_dir() {
        return Err(storage(path, "not a directory"));
    }
    set_access(path, mode)
}

/// Replaces `path` atomically with `text`, owned by root with `mode`; nobody
/// else can open the new file before it has both.
pub(in crate::os) fn put(
    path: &Path,
    text: &str,
    mode: u32,
) -> Result<(), RpcError> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name())
    else {
        return Err(storage(path, "not a file path"));
    };
    let temporary = parent.join(format!(
        ".{}.vu1ctl-{}",
        name.to_string_lossy(),
        std::process::id()
    ));
    // Left over from an interrupted run of this process ID, if anything.
    let _ = fs::remove_file(&temporary);
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(text.as_bytes())?;
        fchown(&file, Some(0), Some(0))?;
        file.set_permissions(Permissions::from_mode(mode))?;
        file.sync_all()?;
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.map_err(|e| storage(path, e))
}

/// Creates `path` with `text` when it is missing, else keeps the regular
/// file there; either way makes it root's with `mode`. Returns whether it
/// created the file.
pub(in crate::os) fn ensure_file(
    path: &Path,
    text: &str,
    mode: u32,
) -> Result<bool, RpcError> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            put(path, text, mode)?;
            Ok(true)
        }
        Err(e) => Err(storage(path, e)),
        Ok(metadata) if !metadata.is_file() => {
            Err(storage(path, "not a regular file"))
        }
        Ok(_) => set_access(path, mode).map(|()| false),
    }
}

/// Removes file `path`; returns whether there was one.
pub(in crate::os) fn remove(path: &Path) -> Result<bool, RpcError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(storage(path, e)),
    }
}

/// The text `program arguments` prints; fails with what it printed on
/// stderr when it exits nonzero.
pub(in crate::os) fn query(
    program: &str,
    arguments: &[&str],
) -> Result<String, RpcError> {
    let output = Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| RpcError::new("service", format!("{program}: {e}")))?;
    if !output.status.success() {
        return Err(RpcError::new(
            "service",
            format!(
                "{program} {}: {}",
                arguments.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Runs `program arguments` on the terminal's stdin and stderr, so it can
/// ask for authorization and report its own errors; its stdout is dropped,
/// keeping `--json` output clean.
pub(in crate::os) fn run(
    program: &str,
    arguments: &[&str],
) -> Result<(), RpcError> {
    let status = Command::new(program)
        .args(arguments)
        .stdout(Stdio::null())
        .status()
        .map_err(|e| RpcError::new("service", format!("{program}: {e}")))?;
    succeeded(program, arguments, status)
}

/// Succeeds when `status` reports success, else names what failed.
pub(in crate::os) fn succeeded(
    program: &str,
    arguments: &[&str],
    status: ExitStatus,
) -> Result<(), RpcError> {
    if status.success() {
        Ok(())
    }
    else {
        Err(RpcError::new(
            "service",
            format!("{program} {} failed ({status})", arguments.join(" ")),
        ))
    }
}

/// Fails unless `install` wrote the service definition `path`.
pub(in crate::os) fn require_installed(path: &Path) -> Result<(), RpcError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(RpcError::new(
            "service",
            format!(
                "{} does not exist: run `vu1ctl install` first",
                path.display()
            ),
        )),
        Err(e) => Err(storage(path, e)),
    }
}
