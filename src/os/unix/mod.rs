//! What the Linux and macOS hosts share: process groups, `PATH` lookup by mode
//! bits, the kernel's interface name rule, running a service directly and the
//! installers' common parts.
mod exec;
pub(super) mod install;
mod process;

pub(super) use exec::find_executable;
pub(super) use process::spawn_tree;

use crate::control::error::CommandError;

/// A network interface name as the kernel accepts it (`dev_valid_name`):
/// 1..=15 bytes (`IFNAMSIZ` with its NUL), not `.` or `..`, without `/`, `:`
/// or whitespace.
pub(super) fn valid_interface(name: &str) -> bool {
    !name.is_empty()
        && name.len() < 16
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b'/' && b != b':')
}

/// systemd and launchd start the command itself; nothing to register.
pub(super) fn run_service(
    body: Box<dyn FnOnce() -> u8 + Send>
) -> Result<u8, CommandError> {
    Ok(body())
}
