//! `-p`/`--forget`: a setting a command sends, saved to `vu1.toml` (or
//! removed from it) so `sensors run` keeps applying it.
use std::path::Path;

use crate::control::error::CommandError;
use crate::sensors::binding::{
    Backlight,
    DialBinding,
};
use crate::sensors::config::Config;
use crate::sensors::config_store;
use crate::sensors::matching::{
    DialMatch,
    EntryName,
};
use crate::serial::backlight::Rgb;
use crate::serial::device::DialUid;
use crate::serial::needle::Percent;

/// One setting; `None` forgets it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// A fixed backlight colour; forgotten, the dial inherits the default again.
    Backlight(Option<Rgb>),
    /// The needle percentage of a dial without an input.
    Value(Option<Percent>),
}
impl Change {
    pub fn name(self) -> &'static str {
        match self {
            Self::Backlight(_) => "backlight",
            Self::Value(_) => "value",
        }
    }
}

/// Applies `changes` to dial `uid`'s entry, keeping its sources and face, or
/// without a UID to the defaults, and saves. Nothing is saved when a change
/// does not apply.
pub fn persist(
    path: &Path,
    uid: Option<DialUid>,
    changes: &[Change],
) -> Result<(), CommandError> {
    let mut config = Config::load_or_default(path)?;
    for change in changes {
        match (uid, *change) {
            (None, Change::Backlight(color)) => {
                config.defaults.backlight = color
            }
            (None, Change::Value(value)) => config.defaults.value = value,
            (Some(uid), change) => apply(&mut config, uid, change)?,
        }
    }
    config_store::save(path, &config).map(|_| ())
}

/// Changes one setting of the entry naming `uid` by its UID, creating one if
/// needed, named as `[uids]` names the UID, else after it; an entry left with
/// nothing of its own is removed.
fn apply(
    config: &mut Config,
    uid: DialUid,
    change: Change,
) -> Result<(), CommandError> {
    let mut binding = match config.binding(uid) {
        Some(binding) => binding.clone(),
        None => {
            let target = DialMatch::Uid(uid);
            let name = config
                .mapped(&target)
                .cloned()
                .unwrap_or_else(|| EntryName::of_uid(uid));
            DialBinding::new(name, target)
        }
    };
    match change {
        Change::Backlight(color) => {
            binding.backlight =
                color.map_or(Backlight::Inherit, Backlight::Fixed);
        }
        Change::Value(value) => binding.value = value,
    }
    let binding = binding.checked()?;
    if binding.sources.is_empty()
        && binding.face.is_none()
        && binding.backlight == Backlight::Inherit
        && binding.value.is_none()
        && binding.critical.is_empty()
        && binding.settings.is_empty()
    {
        config.remove(&binding.name);
    }
    else {
        config.set_binding(binding);
    }
    Ok(())
}
