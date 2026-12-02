//! `-p`/`--forget`: a setting a command sends, saved to `vu1.toml` (or
//! removed from it) so `sensors run` keeps applying it.
use std::path::Path;

use crate::sensors::binding::{
    Backlight,
    DialBinding,
};
use crate::sensors::config::Config;
use crate::sensors::config_store;
use crate::serial::backlight::Rgb;
use crate::serial::device::DialUid;
use crate::serial::needle::Percent;
use crate::server::rpc::RpcError;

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

/// Applies `changes` to dial `uid`'s entry, keeping its input, face and
/// auto-range, or without a UID to the defaults, and saves. Nothing is saved
/// when a change does not apply.
pub fn persist(
    path: &Path,
    uid: Option<DialUid>,
    changes: &[Change],
) -> Result<(), RpcError> {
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

/// Changes one setting of `uid`'s entry (by its UID or an alias of it),
/// creating one if needed; an entry left with nothing of its own is removed.
fn apply(
    config: &mut Config,
    uid: DialUid,
    change: Change,
) -> Result<(), RpcError> {
    let key = config.key_for(uid);
    let mut binding = match config.entry(&key) {
        Some(binding) => binding.clone(),
        None => DialBinding::new(key.clone(), None, Backlight::Inherit)?,
    };
    match change {
        Change::Backlight(color) => {
            binding.backlight =
                color.map_or(Backlight::Inherit, Backlight::Fixed);
        }
        Change::Value(value) => binding = binding.with_value(value)?,
    }
    if binding.input.is_none()
        && binding.backlight == Backlight::Inherit
        && binding.value.is_none()
        && binding.critical.is_empty()
        && !binding.debug
    {
        config.remove(&key);
    }
    else {
        config.set_binding(binding);
    }
    Ok(())
}
