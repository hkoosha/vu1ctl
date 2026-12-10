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

use crate::control::error::CommandError;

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
    /// Windows: installs PawnIO too unless it is installed.
    pub with_pawnio: bool,
    /// Windows: uses PawnIO's setup and module whatever their SHA-256, and
    /// lets `--pawnio-version` and `--pawnio-modules-version` go without one.
    pub insecure: bool,
    /// Windows: the PawnIO.Setup release `--with-pawnio` installs instead of
    /// the pinned one, and the SHA-256 of its `PawnIO_setup.exe`.
    pub pawnio_version: Option<String>,
    pub pawnio_sha: Option<String>,
    /// Windows: the PawnIO.Modules release whose module is loaded instead of
    /// the pinned one, and the SHA-256 of the module this CPU needs.
    pub pawnio_modules_version: Option<String>,
    pub pawnio_modules_sha: Option<String>,
}
impl Options {
    /// Whether any of the Windows-only PawnIO options is given.
    pub fn pawnio(&self) -> bool {
        self.with_pawnio
            || self.insecure
            || self.pawnio_version.is_some()
            || self.pawnio_sha.is_some()
            || self.pawnio_modules_version.is_some()
            || self.pawnio_modules_sha.is_some()
    }
    /// The PawnIO setup and modules releases asked for instead of the pinned
    /// ones; each version needs its SHA-256 unless `insecure`.
    pub fn pawnio_releases(
        &self
    ) -> Result<(Option<Release>, Option<Release>), CommandError> {
        if self.pawnio_version.is_some() && !self.with_pawnio {
            return Err(CommandError::validation(
                "--pawnio-version picks the setup --with-pawnio runs; give \
                 --with-pawnio too",
            ));
        }
        Ok((
            release(
                "pawnio",
                self.pawnio_version.as_deref(),
                self.pawnio_sha.as_deref(),
                self.insecure,
            )?,
            release(
                "pawnio-modules",
                self.pawnio_modules_version.as_deref(),
                self.pawnio_modules_sha.as_deref(),
                self.insecure,
            )?,
        ))
    }
}

/// A PawnIO release to download instead of the one this vu1ctl pins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// Its tag on GitHub, e.g. `2.2.0`.
    pub version: String,
    /// The SHA-256 the download must have, in lowercase hex; None under
    /// `--insecure`, which then takes it unchecked.
    pub sha256: Option<String>,
}

/// `--FLAG-version` with `--FLAG-sha`, checked: a release tag of letters,
/// digits, `.`, `_` and `-`, and 64 hex digits, required unless `insecure`.
fn release(
    flag: &str,
    version: Option<&str>,
    sha: Option<&str>,
    insecure: bool,
) -> Result<Option<Release>, CommandError> {
    let Some(version) = version
    else {
        return match sha {
            Some(_) => Err(CommandError::validation(format!(
                "--{flag}-sha checks the download of --{flag}-version; give \
                 that too"
            ))),
            None => Ok(None),
        };
    };
    let tag = version.len() <= 64
        && version.starts_with(|c: char| c.is_ascii_alphanumeric())
        && !version.contains("..")
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !tag {
        return Err(CommandError::validation(format!(
            "--{flag}-version must be a release tag such as 2.2.0"
        )));
    }
    let sha256 = match sha {
        Some(sha)
            if sha.len() == 64
                && sha.chars().all(|c| c.is_ascii_hexdigit()) =>
        {
            Some(sha.to_ascii_lowercase())
        }
        Some(_) => {
            return Err(CommandError::validation(format!(
                "--{flag}-sha must be a SHA-256: 64 hex digits"
            )));
        }
        None if insecure => None,
        None => {
            return Err(CommandError::validation(format!(
                "--{flag}-version needs --{flag}-sha with the download's \
                 SHA-256, or --insecure to take it unchecked"
            )));
        }
    };
    Ok(Some(Release {
        version: version.to_owned(),
        sha256,
    }))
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
) -> CommandError {
    CommandError::new("storage", format!("{}: {error}", path.display()))
}

/// Fails when a `vu1.toml` at `path` that `install` would keep does not load
/// on this OS (another OS's sensor source, for one), so the service is never
/// set up to fail at its first start. A missing file is fine: `install`
/// writes one.
pub fn check_sensors_config(path: &Path) -> Result<(), CommandError> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => crate::sensors::config::Config::load(path)
            .map(drop)
            .map_err(|error| {
                CommandError::new(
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
) -> Result<(), CommandError> {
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
    use super::{
        Options,
        Release,
        check_sensors_config,
    };
    use crate::os::HardwareSensors;
    use crate::sensors::config::SourceKind;

    const SHA: &str =
        "1F519A22E47187F70A1379A48CA604981C4FCF694F4E65B734AAA74A9FBA3032";

    fn options() -> Options {
        Options {
            scope: None,
            serial_port: None,
            with_pawnio: true,
            insecure: false,
            pawnio_version: None,
            pawnio_sha: None,
            pawnio_modules_version: None,
            pawnio_modules_sha: None,
        }
    }

    #[test]
    fn a_pawnio_version_needs_its_sha_unless_insecure() {
        assert_eq!(options().pawnio_releases().unwrap(), (None, None));
        let mut picked = options();
        picked.pawnio_version = Some("2.3.0".into());
        let error = picked.pawnio_releases().unwrap_err();
        assert!(error.message.contains("--pawnio-sha"), "{}", error.message);
        picked.pawnio_sha = Some(SHA.into());
        picked.pawnio_modules_version = Some("0.2.13".into());
        picked.insecure = true;
        assert_eq!(
            picked.pawnio_releases().unwrap(),
            (
                Some(Release {
                    version: "2.3.0".into(),
                    sha256: Some(SHA.to_ascii_lowercase()),
                }),
                Some(Release {
                    version: "0.2.13".into(),
                    sha256: None,
                }),
            )
        );
    }

    #[test]
    fn pawnio_overrides_refuse_what_cannot_be_right() {
        let refused = |edit: fn(&mut Options)| {
            let mut options = options();
            edit(&mut options);
            options.pawnio_releases().unwrap_err().message
        };
        // A SHA-256 without the version it checks.
        assert!(
            refused(|o| o.pawnio_modules_sha = Some(SHA.into()))
                .contains("--pawnio-modules-version")
        );
        // Not a SHA-256, even with --insecure.
        assert!(
            refused(|o| {
                o.pawnio_modules_version = Some("0.2.13".into());
                o.pawnio_modules_sha = Some("abc".into());
                o.insecure = true;
            })
            .contains("64 hex digits")
        );
        // Tags only: nothing that walks the URL path.
        for bad in [
            "../evil",
            "2.2.0/x",
            "",
            "2..2",
        ] {
            let message = {
                let mut options = options();
                options.pawnio_version = Some(bad.into());
                options.insecure = true;
                options.pawnio_releases().unwrap_err().message
            };
            assert!(message.contains("release tag"), "{bad}: {message}");
        }
        // The setup version is for the setup --with-pawnio runs.
        assert!(
            refused(|o| {
                o.with_pawnio = false;
                o.pawnio_version = Some("2.3.0".into());
                o.pawnio_sha = Some(SHA.into());
            })
            .contains("--with-pawnio")
        );
    }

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
