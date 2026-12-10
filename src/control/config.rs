use std::path::PathBuf;
use std::time::Duration;

use crate::control::error::CommandError;
use crate::control::os::{
    self,
    UserDirs,
};

/// A command-line duration: whole milliseconds, 1 ms to 5 minutes.
#[typekin::duration(unit = millis, domain = 1..=300_000, error = ConfigMillisError)]
pub struct ConfigMillis(Duration);

fn invalid(message: impl Into<String>) -> CommandError {
    CommandError::new("configuration", message)
}
/// The per-user `vu1` configuration directory (`UserDirs::config_dir`).
pub fn default_config_dir() -> Result<PathBuf, CommandError> {
    os::host().config_dir().map_err(invalid)
}
/// Configuration file `name`: in the user's configuration directory when it
/// exists there, else in the machine-wide one (`/etc/vu1` on Linux).
pub fn default_file(name: &str) -> Result<PathBuf, CommandError> {
    let host = os::host();
    let machine = host.machine_config_dir().map_err(invalid)?;
    Ok(user_or_machine(host.config_dir().ok(), machine, name))
}
/// `user/name` when that exists (even as a dangling symlink, which then
/// fails to read), else `machine/name`.
fn user_or_machine(
    user: Option<PathBuf>,
    machine: PathBuf,
    name: &str,
) -> PathBuf {
    user.map(|dir| dir.join(name))
        .filter(|path| std::fs::symlink_metadata(path).is_ok())
        .unwrap_or_else(|| machine.join(name))
}
pub fn default_state_dir() -> Result<PathBuf, CommandError> {
    os::host().state_dir().map_err(invalid)
}

#[cfg(test)]
mod tests {
    use super::user_or_machine;

    #[test]
    fn the_file_comes_from_the_user_directory_only_when_it_exists_there() {
        let root = std::env::temp_dir()
            .join(format!("vu1-config-dirs-{}", std::process::id()));
        let (user, machine) = (root.join("user"), root.join("machine"));
        std::fs::create_dir_all(&user).unwrap();
        let resolve =
            || user_or_machine(Some(user.clone()), machine.clone(), "vu1.toml");
        assert_eq!(resolve(), machine.join("vu1.toml"));
        std::fs::write(user.join("vu1.toml"), "").unwrap();
        assert_eq!(resolve(), user.join("vu1.toml"));
        assert_eq!(
            user_or_machine(None, machine.clone(), "vu1.toml"),
            machine.join("vu1.toml")
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
