//! `vu1.toml`: file format and validation; `config_store` writes it.
#![allow(
    clippy::manual_range_contains,
    reason = "typekin's duration serde modules check their domain bounds by hand"
)]
use std::collections::{
    BTreeMap,
    BTreeSet,
};
use std::path::{
    Path,
    PathBuf,
};
use std::time::Duration;
use std::{
    fs,
    io,
};

use serde::{
    Deserialize,
    Serialize,
};

use super::binding::{
    ARC_GAP,
    ARC_THICKNESS,
    AverageTime,
    BAR_THICKNESS,
    Backlight,
    Backoff,
    BackoffDelay,
    CommandTimeout,
    CriticalRange,
    Curve,
    Defaults,
    Delta,
    DialBinding,
    MarkRange,
    NUMBER_DECIMALS,
    NUMBER_SIZE,
    PollInterval,
    RedrawInterval,
    Rule,
    Scale,
    ScaleSetting,
    SensorValue,
    Settings,
    Sink,
    SourceBinding,
};
use super::face::{
    Column,
    Decimals,
    Face,
    FaceText,
    Gap,
    Layout,
    LayoutPatch,
    Row,
    Side,
    Template,
    TextSize,
    Thickness,
};
use super::input::{
    External,
    Input,
    Origin,
};
use super::matching::{
    DialMatch,
    DialRef,
    EntryName,
};
use super::network::{
    Interface,
    Network,
};
use super::preset::Preset;
use super::range::{
    AutoRange,
    Span,
    WindowMillis,
};
use super::reading::SensorId;
use crate::control::error::CommandError;
use crate::control::store;
use crate::os::HardwareSensors;
use crate::sensors::lhm::LhmUrl;
use crate::serial::backlight::{
    ColorChannel,
    Rgb,
};
use crate::serial::device::DialUid;
use crate::serial::needle::{
    Percent,
    percent,
};

/// The file format version. Any number reads, so an unknown one is reported as
/// unsupported rather than as an invalid value.
#[typekin::version(
    supported = {1},
    current = 1,
    noun = "vu1.toml",
    with = [serde, display],
)]
pub struct ConfigVersion(u32);
/// The sampling tick: whole milliseconds.
#[typekin::duration(unit = millis, domain = 200..=60_000, with = serde)]
struct IntervalMillis(Duration);
/// The `sensors` program's deadline: whole milliseconds.
#[typekin::duration(unit = millis, domain = 100..=60_000, with = serde)]
struct TimeoutMillis(Duration);

pub const MAX_FILE_BYTES: usize = 64 * 1024;
const DEFAULT_INTERVAL: Duration = Duration::from_millis(500);
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(2);

fn invalid(message: impl Into<String>) -> CommandError {
    CommandError::new("configuration", message)
}

/// Where sensor readings come from; each OS offers some of them.
#[derive(
    clap::ValueEnum, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq,
)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// lm-sensors' `sensors -j` (Linux)
    Sensors,
    /// hwmon in sysfs, read directly (Linux)
    Hwmon,
    /// AppleSMC keys (macOS)
    Smc,
    /// Windows itself: GPUs, drives and ACPI thermal zones, and CPU
    /// temperature and power through PawnIO (Windows)
    Windows,
    /// LibreHardwareMonitor's web server (Windows)
    Lhm,
}
impl SourceKind {
    /// The value `source` takes.
    pub fn name(self) -> &'static str {
        match self {
            Self::Sensors => "sensors",
            Self::Hwmon => "hwmon",
            Self::Smc => "smc",
            Self::Windows => "windows",
            Self::Lhm => "lhm",
        }
    }
    /// This host's default: the first source it offers.
    pub fn host_default() -> Self {
        crate::os::host().sources()[0]
    }
}

/// A `vu1.toml` key that only some sources use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKey {
    /// The `sensors` program (`sensors`).
    SensorsCommand,
    /// Where sysfs is mounted (Linux: `hwmon` and network counters).
    SysfsRoot,
    /// LibreHardwareMonitor's `data.json` URL (`lhm`).
    LhmUrl,
}
impl SourceKey {
    pub const ALL: [Self; 3] = [
        Self::SensorsCommand,
        Self::SysfsRoot,
        Self::LhmUrl,
    ];
    /// The key in `vu1.toml`.
    pub fn name(self) -> &'static str {
        match self {
            Self::SensorsCommand => "sensors_command",
            Self::SysfsRoot => "sysfs_root",
            Self::LhmUrl => "lhm_url",
        }
    }
}

/// Why `kind` cannot be used here, naming the sources this host offers.
pub fn unavailable(kind: SourceKind) -> String {
    let offered: Vec<&str> = crate::os::host()
        .sources()
        .iter()
        .map(|kind| kind.name())
        .collect();
    format!(
        "source {} is not available on this host; it offers {}",
        kind.name(),
        offered.join(", ")
    )
}
/// Fails with `unavailable` unless this host offers `kind`.
pub fn offered(kind: SourceKind) -> Result<(), String> {
    if crate::os::host().sources().contains(&kind) {
        Ok(())
    }
    else {
        Err(unavailable(kind))
    }
}
/// Whether this host lets `vu1.toml` set `key`.
fn accepted(key: SourceKey) -> bool {
    crate::os::host().accepts(key)
}
/// Why `key` cannot be set here, naming the keys this host accepts.
fn unused(key: SourceKey) -> String {
    let keys: Vec<&str> = SourceKey::ALL
        .into_iter()
        .filter(|key| accepted(*key))
        .map(SourceKey::name)
        .collect();
    let keys = if keys.is_empty() {
        "accepts none of sensors_command, sysfs_root, lhm_url".to_owned()
    }
    else {
        format!("accepts only {}", keys.join(", "))
    };
    format!("{} is not used on this host; it {keys}", key.name())
}

/// What `sensors run` does with online dials that have no `[[dial]]` entry.
#[derive(
    Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum Unconfigured {
    /// Needle to 0 % and backlight off, whatever the defaults.
    #[default]
    Off,
    /// Needle to `default_value`, else 0 %; backlight to `default_backlight`, else off.
    Defaults,
    /// Never touch them.
    Leave,
}
impl Unconfigured {
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Defaults => "defaults",
            Self::Leave => "leave",
        }
    }
    fn is_off(&self) -> bool {
        *self == Self::Off
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub interval: Duration,
    pub source: SourceKind,
    pub sensors_command: PathBuf,
    /// Deadline of the `sensors` program and of input commands without a
    /// `timeout_ms` of their own, at most `interval`.
    pub sensors_timeout: Duration,
    pub sysfs_root: PathBuf,
    pub lhm_url: LhmUrl,
    /// `[uids]`: dial names and the UID or UID pattern each stands for. An
    /// entry without a `uid` of its own takes its name's; one with both gives
    /// the same. No UID or pattern stands for two names, here or in entries.
    pub uids: BTreeMap<EntryName, DialMatch>,
    /// In file order; names and `uid`s are unique.
    pub dials: Vec<DialBinding>,
    /// What dials without settings of their own use.
    pub defaults: Defaults,
    /// What happens to online dials without an entry.
    pub unconfigured: Unconfigured,
    /// Whether `sensors run` provisions while a configured dial is missing;
    /// `-n`/`--no-provision` and `--with-provision` override it.
    pub provision: bool,
    /// Whether commands given neither `-t` nor `-a` act as if given `-a`:
    /// find the single attached hub. Off, they need one of them.
    pub auto_serial: bool,
    /// Where auto-range dials without an `aim` of their own put the needle
    /// after a zoom; unset, the middle.
    pub default_aim: Option<Percent>,
    /// Whether sources that set none of their own read a failing input again
    /// with exponential backoff rather than every tick, and its first and
    /// longest wait (see `Backoff`).
    pub backoff: bool,
    pub backoff_initial: BackoffDelay,
    pub backoff_max: BackoffDelay,
    /// Kept in step with the faces through `set_face_layout`.
    face_layout: LayoutPatch,
    /// `face_layout` over the built-in default.
    base_layout: Layout,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            interval: DEFAULT_INTERVAL,
            source: SourceKind::host_default(),
            sensors_command: default_sensors_command(),
            sensors_timeout: DEFAULT_TIMEOUT,
            sysfs_root: default_sysfs_root(),
            lhm_url: LhmUrl::default(),
            uids: BTreeMap::new(),
            dials: Vec::new(),
            defaults: Defaults::default(),
            unconfigured: Unconfigured::Off,
            provision: true,
            auto_serial: false,
            default_aim: None,
            backoff: true,
            backoff_initial: Backoff::DEFAULT_INITIAL,
            backoff_max: Backoff::DEFAULT_MAX,
            face_layout: LayoutPatch::default(),
            base_layout: Layout::DEFAULT,
        }
    }
}

/// `vu1.toml` in the user's `vu1` configuration directory when it exists
/// there, else in the machine-wide one.
pub fn default_path() -> Result<PathBuf, CommandError> {
    crate::control::config::default_file("vu1.toml")
}

impl Config {
    /// Load and validate; a missing file is a `configuration` error.
    pub fn load(path: &Path) -> Result<Self, CommandError> {
        Self::read(path)?.ok_or_else(|| {
            invalid(format!(
                "{}: configuration file does not exist",
                path.display()
            ))
        })
    }
    /// Load and validate; a missing file is the default configuration.
    pub fn load_or_default(path: &Path) -> Result<Self, CommandError> {
        Ok(Self::read(path)?.unwrap_or_default())
    }
    /// `auto_serial` of the file at `path`; false when there is no file.
    pub fn auto_serial_default(path: &Path) -> Result<bool, CommandError> {
        Ok(Self::read(path)?.is_some_and(|config| config.auto_serial))
    }
    fn read(path: &Path) -> Result<Option<Self>, CommandError> {
        match fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(CommandError::new(
                    "storage",
                    format!("{}: {e}", path.display()),
                ));
            }
            Ok(_) => {}
        }
        let bytes = store::read_bounded(path, MAX_FILE_BYTES)?;
        let text = std::str::from_utf8(&bytes)
            .map_err(|e| invalid(format!("{}: {e}", path.display())))?;
        Self::parse(text)
            .map(Some)
            .map_err(|e| invalid(format!("{}: {}", path.display(), e.message)))
    }
    /// Parse and validate TOML text.
    pub fn parse(text: &str) -> Result<Self, CommandError> {
        let file: File = toml::from_str(text)
            .map_err(|e| invalid(e.to_string().trim_end().to_owned()))?;
        file.validate()
    }
    /// What differs from `previous` as the file holds it, one line per
    /// changed key: `interval_ms: 500 → 250`, `dial gas: face.title: "GAS" →
    /// "FUEL"`, `dial gas: source 2 delta: (unset) → "5%"`, and dials and
    /// sources added or removed. Dials are matched by name and sources by
    /// position; comments, layout and values the file leaves out (defaults, a
    /// preset's) are not compared.
    pub fn changes_from(
        &self,
        previous: &Self,
    ) -> Result<Vec<String>, CommandError> {
        let (old, old_dials) = comparable(previous)?;
        let (new, new_dials) = comparable(self)?;
        let mut changes = Vec::new();
        difference("", "", Some(&old), Some(&new), &mut changes);
        for (name, dial, sources) in &new_dials {
            let Some((_, old_dial, old_sources)) =
                old_dials.iter().find(|(old, ..)| old == name)
            else {
                changes.push(format!("dial {name}: added"));
                continue;
            };
            let prefix = format!("dial {name}: ");
            difference(&prefix, "", Some(old_dial), Some(dial), &mut changes);
            for index in 0..sources.len().max(old_sources.len()) {
                let number = index + 1;
                match (old_sources.get(index), sources.get(index)) {
                    (Some(old), Some(new)) => difference(
                        &format!("{prefix}source {number} "),
                        "",
                        Some(old),
                        Some(new),
                        &mut changes,
                    ),
                    (None, Some(new)) => {
                        changes.push(format!(
                            "{prefix}source {number} added: {new}"
                        ));
                    }
                    (Some(_), None) => {
                        changes
                            .push(format!("{prefix}source {number} removed"));
                    }
                    (None, None) => {}
                }
            }
        }
        for (name, ..) in &old_dials {
            if !new_dials.iter().any(|(new, ..)| new == name) {
                changes.push(format!("dial {name}: removed"));
            }
        }
        Ok(changes)
    }
    /// Serialize; fails if the configuration would not load back.
    pub fn to_toml(&self) -> Result<String, CommandError> {
        let file = File::from_config(self)?;
        let text = toml::to_string(&file).map_err(|e| {
            invalid(format!("cannot serialize configuration: {e}"))
        })?;
        let reloaded = Self::parse(&text)?;
        if &reloaded != self {
            return Err(invalid(
                "configuration does not round-trip through its file format",
            ));
        }
        Ok(text)
    }
    /// The entry named `name`.
    pub fn named(
        &self,
        name: &EntryName,
    ) -> Option<&DialBinding> {
        self.dials.iter().find(|d| d.name == *name)
    }
    /// The entry `dial` names: by its name, or by the UID or pattern its
    /// `uid` holds.
    pub fn find(
        &self,
        dial: &DialRef,
    ) -> Option<&DialBinding> {
        match dial {
            DialRef::Name(name) => self.named(name),
            DialRef::Match(target) => {
                self.dials.iter().find(|d| d.uid == *target)
            }
        }
    }
    /// The name `[uids]` gives `target`, a UID or a UID pattern.
    pub fn mapped(
        &self,
        target: &DialMatch,
    ) -> Option<&EntryName> {
        self.uids
            .iter()
            .find(|(_, uid)| *uid == target)
            .map(|(name, _)| name)
    }
    /// The entry naming dial `uid` by its UID.
    pub fn binding(
        &self,
        uid: DialUid,
    ) -> Option<&DialBinding> {
        self.find(&DialRef::Match(DialMatch::Uid(uid)))
    }
    /// Which dial each entry drives among the `online` ones: an entry naming a
    /// UID drives that dial, online or not; one naming a pattern drives the
    /// single online dial no UID entry names that it matches. A pattern
    /// matching several such dials, or a dial matched by several patterns, is
    /// an error; those dials are left alone.
    pub fn resolve(
        &self,
        online: &BTreeSet<DialUid>,
    ) -> Resolution {
        let mut resolution = Resolution::default();
        let mut patterns = Vec::new();
        for (index, entry) in self.dials.iter().enumerate() {
            match &entry.uid {
                DialMatch::Uid(uid) => {
                    resolution.dials.push((*uid, index));
                    if !online.contains(uid) {
                        resolution.unmatched.push(index);
                    }
                }
                DialMatch::Glob(glob) => patterns.push((index, glob)),
            }
        }
        let named: BTreeSet<DialUid> =
            resolution.dials.iter().map(|&(uid, _)| uid).collect();
        let mut matched: BTreeMap<DialUid, usize> = BTreeMap::new();
        for (index, glob) in patterns {
            let shown = self.shown(index);
            let candidates: Vec<DialUid> = online
                .iter()
                .copied()
                .filter(|uid| glob.matches(*uid) && !named.contains(uid))
                .collect();
            match candidates[..] {
                [] => resolution.unmatched.push(index),
                [uid] => {
                    if let Some(earlier) = matched.insert(uid, index) {
                        resolution.problems.push(format!(
                            "dial {uid} matches both {} and {shown}; make one pattern match it alone",
                            self.shown(earlier)
                        ));
                        resolution.contested.insert(uid);
                    }
                }
                _ => {
                    resolution.problems.push(format!(
                        "{shown} matches several online dials ({}); make it match one",
                        candidates
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                    resolution.contested.extend(candidates);
                }
            }
        }
        resolution.dials.extend(
            matched
                .into_iter()
                .filter(|(uid, _)| !resolution.contested.contains(uid)),
        );
        resolution.dials.sort_by_key(|&(_, index)| index);
        resolution
    }
    /// Entry `index` for messages: its name and `uid`.
    fn shown(
        &self,
        index: usize,
    ) -> String {
        let entry = &self.dials[index];
        format!("{} ({})", entry.name, entry.uid)
    }
    /// What `sensors run` gives online dial `uid` when no entry drives it, as
    /// needle and backlight: 0 % and off, or with `unconfigured = "defaults"`
    /// `default_value` and `default_backlight` (each else 0 % or off). None
    /// with `unconfigured = "leave"`, or when an entry names it by its UID.
    pub fn unconfigured(
        &self,
        uid: DialUid,
    ) -> Option<(Percent, Rgb)> {
        if self.binding(uid).is_some() {
            return None;
        }
        match self.unconfigured {
            Unconfigured::Leave => None,
            Unconfigured::Off => Some((percent!(0), Rgb::default())),
            Unconfigured::Defaults => Some((
                self.defaults.value.unwrap_or(percent!(0)),
                self.defaults.backlight.unwrap_or_default(),
            )),
        }
    }
    /// How long the `sensors` program and each input command may run: the
    /// configured timeout, shortened to the tick when the tick is shorter.
    pub fn command_timeout(&self) -> Duration {
        self.sensors_timeout.min(self.interval)
    }
    /// How long a source's command may run with `settings` (its own over its
    /// dial's): their timeout, else `command_timeout`.
    pub fn timeout(
        &self,
        settings: Settings,
    ) -> Duration {
        settings
            .timeout
            .map_or_else(|| self.command_timeout(), CommandTimeout::get)
    }
    /// The backoff of a source with `settings` (its own over its dial's), each
    /// value unset there taken from the configuration; None when it is off.
    pub fn backoff(
        &self,
        settings: Settings,
    ) -> Option<Backoff> {
        settings.backoff.unwrap_or(self.backoff).then(|| Backoff {
            initial: settings.backoff_initial.unwrap_or(self.backoff_initial),
            max: settings.backoff_max.unwrap_or(self.backoff_max),
        })
    }
    /// Replaces the entry named like `binding` in place, or appends it.
    pub fn set_binding(
        &mut self,
        binding: DialBinding,
    ) {
        match self.dials.iter_mut().find(|d| d.name == binding.name) {
            Some(slot) => *slot = binding,
            None => self.dials.push(binding),
        }
    }
    /// Replaces the entry named `name` in place by `binding`, which may be
    /// named otherwise; whether there was one.
    pub fn replace(
        &mut self,
        name: &EntryName,
        binding: DialBinding,
    ) -> bool {
        match self.dials.iter_mut().find(|d| d.name == *name) {
            Some(slot) => {
                *slot = binding;
                true
            }
            None => false,
        }
    }
    /// Removes the entry named `name`; whether there was one.
    pub fn remove(
        &mut self,
        name: &EntryName,
    ) -> bool {
        let before = self.dials.len();
        self.dials.retain(|d| d.name != *name);
        self.dials.len() != before
    }
    /// Layout values every face inherits unless it sets its own.
    pub fn face_layout(&self) -> LayoutPatch {
        self.face_layout
    }
    /// The layout faces start from: `face_layout` over the built-in default.
    pub fn base_layout(&self) -> Layout {
        self.base_layout
    }
    /// Replaces the inherited layout values and lays every face out again; changes
    /// nothing when the layout is invalid or some face would no longer fit.
    pub fn set_face_layout(
        &mut self,
        patch: LayoutPatch,
    ) -> Result<(), CommandError> {
        let base = resolve_base(patch)
            .map_err(|error| CommandError::validation(error.message))?;
        let faces = self
            .dials
            .iter()
            .map(|dial| {
                dial.face
                    .clone()
                    .map(|face| {
                        let overrides = face.overrides();
                        face.with_layout(base, overrides)
                    })
                    .transpose()
                    .map_err(|error| {
                        CommandError::validation(format!(
                            "dial {}: {}",
                            dial.name, error.message
                        ))
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        for (dial, face) in self.dials.iter_mut().zip(faces) {
            dial.face = face;
        }
        self.face_layout = patch;
        self.base_layout = base;
        Ok(())
    }
}

/// Which dial each `[[dial]]` entry drives among the online ones (see
/// `Config::resolve`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Resolution {
    /// `(dial, entry index)` of each entry that drives a dial, in file order.
    pub dials: Vec<(DialUid, usize)>,
    /// Entries whose dial is not online: a UID that is offline, a pattern
    /// that matches none.
    pub unmatched: Vec<usize>,
    /// Patterns that match several dials, and dials several patterns match.
    pub problems: Vec<String>,
    /// The online dials those problems concern, which are left alone.
    pub contested: BTreeSet<DialUid>,
}
impl Resolution {
    /// The index of the entry driving `uid`.
    pub fn entry(
        &self,
        uid: DialUid,
    ) -> Option<usize> {
        self.dials
            .iter()
            .find(|&&(dial, _)| dial == uid)
            .map(|&(_, index)| index)
    }
    /// Where the entry driving `uid` stands in the file, counting from 1.
    pub fn order(
        &self,
        uid: DialUid,
    ) -> Option<usize> {
        self.entry(uid).map(|index| index + 1)
    }
    /// Whether some entry drives `uid` or contends for it, so it is not
    /// unconfigured.
    pub fn claims(
        &self,
        uid: DialUid,
    ) -> bool {
        self.entry(uid).is_some() || self.contested.contains(&uid)
    }
}

/// A dial as `Config::changes_from` compares it: its name, its keys and its
/// sources, its own source first.
type ComparableDial = (String, toml::Value, Vec<toml::Value>);

/// `config` as written to the file, split into the global keys and the dials.
fn comparable(
    config: &Config
) -> Result<(toml::Value, Vec<ComparableDial>), CommandError> {
    let mut file = File::from_config(config)?;
    let dials = std::mem::take(&mut file.dials)
        .into_iter()
        .map(|mut dial| {
            let mut sources = std::mem::take(&mut dial.sources);
            if let Some(own) = dial.take_inline() {
                sources.insert(0, own);
            }
            Ok((
                dial.name.to_string(),
                comparable_value(&dial)?,
                sources
                    .iter()
                    .map(comparable_value)
                    .collect::<Result<_, CommandError>>()?,
            ))
        })
        .collect::<Result<_, CommandError>>()?;
    Ok((comparable_value(&file)?, dials))
}
fn comparable_value(
    item: &impl Serialize
) -> Result<toml::Value, CommandError> {
    toml::Value::try_from(item)
        .map_err(|e| invalid(format!("cannot compare configurations: {e}")))
}

/// Appends `PREFIX PATH: OLD → NEW` to `changes` for each value under `path`
/// that differs, descending into tables both sides hold.
fn difference(
    prefix: &str,
    path: &str,
    old: Option<&toml::Value>,
    new: Option<&toml::Value>,
    changes: &mut Vec<String>,
) {
    let key = |key: &str| {
        if path.is_empty() {
            key.to_owned()
        }
        else {
            format!("{path}.{key}")
        }
    };
    match (old, new) {
        (Some(toml::Value::Table(old)), Some(toml::Value::Table(new))) => {
            for (name, value) in new {
                difference(
                    prefix,
                    &key(name),
                    old.get(name),
                    Some(value),
                    changes,
                );
            }
            for (name, value) in old {
                if !new.contains_key(name) {
                    difference(prefix, &key(name), Some(value), None, changes);
                }
            }
        }
        (old, new) if old == new => {}
        (old, new) => {
            let shown = |value: Option<&toml::Value>| {
                value.map_or_else(|| "(unset)".to_owned(), ToString::to_string)
            };
            changes.push(format!(
                "{prefix}{path}: {} → {}",
                shown(old),
                shown(new)
            ));
        }
    }
}

/// `patch` over the built-in default, validated.
fn resolve_base(patch: LayoutPatch) -> Result<Layout, CommandError> {
    patch
        .apply(Layout::DEFAULT)
        .and_then(|base| base.validate().map(|()| base))
        .map_err(|error| invalid(format!("face_layout: {}", error.message)))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    version: ConfigVersion,
    #[serde(
        rename = "interval_ms",
        default = "default_interval",
        with = "interval_millis_serde"
    )]
    interval: Duration,
    #[serde(default = "SourceKind::host_default")]
    source: SourceKind,
    /// Written only where the host accepts it, like the other source keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sensors_command: Option<PathBuf>,
    #[serde(
        rename = "sensors_timeout_ms",
        default = "default_timeout",
        with = "timeout_millis_serde"
    )]
    sensors_timeout: Duration,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sysfs_root: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lhm_url: Option<LhmUrl>,
    #[serde(default, skip_serializing_if = "Unconfigured::is_off")]
    unconfigured: Unconfigured,
    #[serde(default = "default_provision", skip_serializing_if = "is_true")]
    provision: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    auto_serial: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_value: Option<Percent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_backlight: Option<Rgb>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_auto_range_aim: Option<Percent>,
    #[serde(default = "default_backoff", skip_serializing_if = "is_true")]
    backoff: bool,
    #[serde(
        default = "default_backoff_initial",
        skip_serializing_if = "is_default_backoff_initial"
    )]
    backoff_initial_ms: BackoffDelay,
    #[serde(
        default = "default_backoff_max",
        skip_serializing_if = "is_default_backoff_max"
    )]
    backoff_max_ms: BackoffDelay,
    #[serde(default, skip_serializing_if = "LayoutPatch::is_empty")]
    face_layout: LayoutPatch,
    /// Dial names and the UID or UID pattern each stands for.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    uids: BTreeMap<EntryName, DialMatch>,
    #[serde(default, rename = "dial", skip_serializing_if = "Vec::is_empty")]
    dials: Vec<DialFile>,
}
fn default_interval() -> Duration {
    DEFAULT_INTERVAL
}
fn default_provision() -> bool {
    true
}
fn default_backoff() -> bool {
    true
}
fn default_backoff_initial() -> BackoffDelay {
    Backoff::DEFAULT_INITIAL
}
fn is_default_backoff_initial(delay: &BackoffDelay) -> bool {
    *delay == Backoff::DEFAULT_INITIAL
}
fn default_backoff_max() -> BackoffDelay {
    Backoff::DEFAULT_MAX
}
fn is_default_backoff_max(delay: &BackoffDelay) -> bool {
    *delay == Backoff::DEFAULT_MAX
}
fn default_sensors_command() -> PathBuf {
    "sensors".into()
}
fn default_timeout() -> Duration {
    DEFAULT_TIMEOUT
}
fn default_sysfs_root() -> PathBuf {
    "/sys".into()
}

/// The `backlight` key; absent, the dial inherits `default_backlight`.
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Inherit,
    None,
    Fixed,
    Rules,
}

/// A `[[dial]]` entry. Its own input keys, when it has any, make the source
/// that comes first, before its `[[dial.source]]` tables, and that drives the
/// needle: the short form of a dial with one source.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DialFile {
    name: EntryName,
    /// Unset, the UID `[uids]` gives the name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    uid: Option<DialMatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preset: Option<Preset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sensor: Option<SensorId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    filter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    interface: Option<Interface>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sum_interfaces: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    min: Option<SensorValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max: Option<SensorValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    debug: Option<bool>,
    /// Least milliseconds between two reads of an input; unset, every tick.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    poll_interval_ms: Option<PollInterval>,
    /// Milliseconds an input's command may run; unset, `sensors_timeout_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timeout_ms: Option<CommandTimeout>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    redraw_interval_ms: Option<RedrawInterval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delta: Option<Delta>,
    /// Milliseconds of the moving average sinks show; unset or 0, the latest
    /// reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    average_ms: Option<AverageTime>,
    /// false reads a failing input every tick; unset, the global `backoff`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backoff: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backoff_initial_ms: Option<BackoffDelay>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backoff_max_ms: Option<BackoffDelay>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backlight: Option<Mode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fixed: Option<Rgb>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rules: Option<Vec<RuleFile>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    critical: Vec<CriticalRange>,
    /// Needle percentage of a dial without a needle source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    value: Option<Percent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auto_range: Option<Entry<AutoRangeFile>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    face: Option<FaceFile>,
    #[serde(default, rename = "source", skip_serializing_if = "Vec::is_empty")]
    sources: Vec<SourceFile>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceFile {
    /// Settings to start from; the keys below override them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preset: Option<Preset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sensor: Option<SensorId>,
    /// Program and arguments whose output is the reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command: Option<Vec<String>>,
    /// File whose content is the reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file: Option<PathBuf>,
    /// jq filter reducing JSON output of `command` or `file` to the reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    filter: Option<String>,
    /// Network interface of a net-in or net-out preset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    interface: Option<Interface>,
    /// With an `interface` pattern, whether the interfaces it matches are
    /// added up (the default) rather than more than one refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sum_interfaces: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    min: Option<SensorValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max: Option<SensorValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    debug: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    poll_interval_ms: Option<PollInterval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timeout_ms: Option<CommandTimeout>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    redraw_interval_ms: Option<RedrawInterval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delta: Option<Delta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    average_ms: Option<AverageTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backoff: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backoff_initial_ms: Option<BackoffDelay>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backoff_max_ms: Option<BackoffDelay>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auto_range: Option<Entry<AutoRangeFile>>,
    /// Absent, the needle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sink: Option<SinkFile>,
}

/// A source's `sink`; absent keys take the defaults in `binding`.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum SinkFile {
    Needle {},
    Bar {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thickness: Option<Thickness>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        range: Option<MarkRange>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        curve: Option<Curve>,
    },
    ArcBelow {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thickness: Option<Thickness>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap: Option<Gap>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<FaceText>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        range: Option<MarkRange>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        curve: Option<Curve>,
    },
    ArcAbove {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thickness: Option<Thickness>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap: Option<Gap>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<FaceText>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        range: Option<MarkRange>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        curve: Option<Curve>,
    },
    Number {
        x: Column,
        y: Row,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<TextSize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decimals: Option<Decimals>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        suffix: Option<FaceText>,
    },
}
impl SinkFile {
    fn from_sink(sink: &Sink) -> Self {
        let arc = |thickness: Thickness, gap: Gap, label: &FaceText| {
            (
                Some(thickness).filter(|own| *own != ARC_THICKNESS),
                Some(gap).filter(|own| *own != ARC_GAP),
                Some(label.clone()).filter(|own| !own.is_empty()),
            )
        };
        let range = Some(sink.range()).filter(|own| *own != MarkRange::Own);
        let curve = Some(sink.curve()).filter(|own| *own != Curve::Linear);
        match sink {
            Sink::Needle => Self::Needle {},
            Sink::Bar { thickness, .. } => Self::Bar {
                thickness: Some(*thickness).filter(|own| *own != BAR_THICKNESS),
                range,
                curve,
            },
            Sink::Arc {
                side,
                thickness,
                gap,
                label,
                ..
            } => {
                let (thickness, gap, label) = arc(*thickness, *gap, label);
                match side {
                    Side::Inside => Self::ArcBelow {
                        thickness,
                        gap,
                        label,
                        range,
                        curve,
                    },
                    Side::Outside => Self::ArcAbove {
                        thickness,
                        gap,
                        label,
                        range,
                        curve,
                    },
                }
            }
            Sink::Number {
                x,
                y,
                size,
                decimals,
                suffix,
            } => Self::Number {
                x: *x,
                y: *y,
                size: Some(*size).filter(|own| *own != NUMBER_SIZE),
                decimals: Some(*decimals).filter(|own| *own != NUMBER_DECIMALS),
                suffix: Some(suffix.clone()).filter(|own| !own.is_empty()),
            },
        }
    }
    fn into_sink(self) -> Sink {
        match self {
            Self::Needle {} => Sink::Needle,
            Self::Bar {
                thickness,
                range,
                curve,
            } => Sink::Bar {
                thickness: thickness.unwrap_or(BAR_THICKNESS),
                range: range.unwrap_or_default(),
                curve: curve.unwrap_or_default(),
            },
            Self::ArcBelow {
                thickness,
                gap,
                label,
                range,
                curve,
            } => Sink::Arc {
                side: Side::Inside,
                thickness: thickness.unwrap_or(ARC_THICKNESS),
                gap: gap.unwrap_or(ARC_GAP),
                label: label.unwrap_or_default(),
                range: range.unwrap_or_default(),
                curve: curve.unwrap_or_default(),
            },
            Self::ArcAbove {
                thickness,
                gap,
                label,
                range,
                curve,
            } => Sink::Arc {
                side: Side::Outside,
                thickness: thickness.unwrap_or(ARC_THICKNESS),
                gap: gap.unwrap_or(ARC_GAP),
                label: label.unwrap_or_default(),
                range: range.unwrap_or_default(),
                curve: curve.unwrap_or_default(),
            },
            Self::Number {
                x,
                y,
                size,
                decimals,
                suffix,
            } => Sink::Number {
                x,
                y,
                size: size.unwrap_or(NUMBER_SIZE),
                decimals: decimals.unwrap_or(NUMBER_DECIMALS),
                suffix: suffix.unwrap_or_default(),
            },
        }
    }
}

/// A source's `auto_range`: a table, or `"none"` to drop what its preset
/// gives, which only a preset source needs to say.
enum Entry<T> {
    None,
    Table(T),
}
impl<T: Serialize> Serialize for Entry<T> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match self {
            Self::None => serializer.serialize_str("none"),
            Self::Table(table) => table.serialize(serializer),
        }
    }
}
impl<'de, T: Deserialize<'de>> Deserialize<'de> for Entry<T> {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D
    ) -> Result<Self, D::Error> {
        struct Visitor<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Visitor<T> {
            type Value = Entry<T>;
            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("a table or \"none\"")
            }
            fn visit_str<E: serde::de::Error>(
                self,
                text: &str,
            ) -> Result<Entry<T>, E> {
                match text {
                    "none" => Ok(Entry::None),
                    _ => Err(E::invalid_value(
                        serde::de::Unexpected::Str(text),
                        &self,
                    )),
                }
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<Entry<T>, A::Error> {
                T::deserialize(serde::de::value::MapAccessDeserializer::new(
                    map,
                ))
                .map(Entry::Table)
            }
        }
        deserializer.deserialize_any(Visitor(std::marker::PhantomData))
    }
}

/// Absent keys draw a blank face with no text.
#[derive(Serialize, Deserialize, Default, PartialEq)]
#[serde(deny_unknown_fields)]
struct FaceFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    template: Option<Template>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<FaceText>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unit: Option<FaceText>,
    #[serde(default, skip_serializing_if = "is_false")]
    danger_zone: bool,
    /// Written only when the dial sets layout values of its own.
    #[serde(default, skip_serializing_if = "LayoutPatch::is_empty")]
    layout: LayoutPatch,
}
fn is_false(value: &bool) -> bool {
    !*value
}
fn is_true(value: &bool) -> bool {
    *value
}

/// Absent keys take the preset's auto-range value; without a preset auto-range,
/// `window_ms`, `settle_ms` and `min_zoom` are needed.
#[derive(Serialize, Deserialize, Default, PartialEq)]
#[serde(deny_unknown_fields)]
struct AutoRangeFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    window_ms: Option<WindowMillis>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settle_ms: Option<WindowMillis>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    min_zoom: Option<Span>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    start_around: Option<Span>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    aim: Option<Percent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ceiling: Option<SensorValue>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleFile {
    up_to: Percent,
    red: ColorChannel,
    green: ColorChannel,
    blue: ColorChannel,
}

/// `duration`, if `make` admits it to the file.
fn writable<T, E>(
    name: &str,
    duration: Duration,
    make: fn(Duration) -> Result<T, E>,
) -> Result<Duration, CommandError> {
    make(duration)
        .map(|_| duration)
        .map_err(|_| invalid(format!("{name} {duration:?} is out of range")))
}

impl File {
    fn from_config(config: &Config) -> Result<Self, CommandError> {
        let dials = config
            .dials
            .iter()
            .map(|dial| DialFile::from_binding(dial, &config.uids))
            .collect::<Result<_, CommandError>>()?;
        Ok(Self {
            version: ConfigVersion::CURRENT,
            interval: writable(
                "interval_ms",
                config.interval,
                IntervalMillis::try_make,
            )?,
            source: config.source,
            sensors_command: accepted(SourceKey::SensorsCommand)
                .then(|| config.sensors_command.clone()),
            sensors_timeout: writable(
                "sensors_timeout_ms",
                config.sensors_timeout,
                TimeoutMillis::try_make,
            )?,
            sysfs_root: accepted(SourceKey::SysfsRoot)
                .then(|| config.sysfs_root.clone()),
            lhm_url: accepted(SourceKey::LhmUrl)
                .then(|| config.lhm_url.clone()),
            default_value: config.defaults.value,
            default_backlight: config.defaults.backlight,
            default_auto_range_aim: config.default_aim,
            backoff: config.backoff,
            backoff_initial_ms: config.backoff_initial,
            backoff_max_ms: config.backoff_max,
            unconfigured: config.unconfigured,
            provision: config.provision,
            auto_serial: config.auto_serial,
            face_layout: config.face_layout,
            uids: config.uids.clone(),
            dials,
        })
    }
    fn validate(self) -> Result<Config, CommandError> {
        self.version
            .require_supported()
            .map_err(|e| invalid(e.to_string()))?;
        offered(self.source).map_err(invalid)?;
        for (key, set) in [
            (SourceKey::SensorsCommand, self.sensors_command.is_some()),
            (SourceKey::SysfsRoot, self.sysfs_root.is_some()),
            (SourceKey::LhmUrl, self.lhm_url.is_some()),
        ] {
            if set && !accepted(key) {
                return Err(invalid(unused(key)));
            }
        }
        let sensors_command =
            self.sensors_command.unwrap_or_else(default_sensors_command);
        if sensors_command.as_os_str().is_empty() {
            return Err(invalid("sensors_command must not be empty"));
        }
        let sysfs_root = self.sysfs_root.unwrap_or_else(default_sysfs_root);
        if accepted(SourceKey::SysfsRoot) && !sysfs_root.is_absolute() {
            return Err(invalid(format!(
                "sysfs_root must be an absolute path (got {})",
                sysfs_root.display()
            )));
        }
        let lhm_url = self.lhm_url.unwrap_or_default();
        let base = resolve_base(self.face_layout)?;
        let mut dials: Vec<DialBinding> = Vec::with_capacity(self.dials.len());
        // Which name each UID or pattern stands for, in [uids] and entries.
        let mut named: BTreeMap<&DialMatch, &EntryName> = BTreeMap::new();
        for (name, uid) in &self.uids {
            if let Some(earlier) = named.insert(uid, name) {
                return Err(invalid(format!(
                    "[uids] gives both {earlier} and {name} the uid {uid}; keep one"
                )));
            }
        }
        for dial in self.dials {
            if dials.iter().any(|earlier| earlier.name == dial.name) {
                return Err(invalid(format!(
                    "dial {} is configured more than once",
                    dial.name
                )));
            }
            let uid = match (&dial.uid, self.uids.get(&dial.name)) {
                (Some(own), Some(mapped)) if own != mapped => {
                    return Err(invalid(format!(
                        "dial {}: uid {own} differs from {mapped}, which [uids] gives it",
                        dial.name
                    )));
                }
                (Some(own), _) => own.clone(),
                (None, Some(mapped)) => mapped.clone(),
                (None, None) => {
                    return Err(invalid(format!(
                        "dial {}: no uid; give it in the entry or in [uids]",
                        dial.name
                    )));
                }
            };
            if let Some(other) = dials
                .iter()
                .find(|earlier| earlier.uid == uid)
                .map(|earlier| &earlier.name)
                .or_else(|| {
                    self.uids
                        .iter()
                        .find(|(name, mapped)| {
                            **mapped == uid && **name != dial.name
                        })
                        .map(|(name, _)| name)
                })
            {
                return Err(invalid(format!(
                    "dial {} and dial {other} both name {uid}; keep one",
                    dial.name
                )));
            }
            dials.push(dial.into_binding(base, uid)?);
        }
        Ok(Config {
            interval: self.interval,
            source: self.source,
            sensors_command,
            sensors_timeout: self.sensors_timeout,
            sysfs_root,
            lhm_url,
            uids: self.uids,
            dials,
            defaults: Defaults {
                backlight: self.default_backlight,
                value: self.default_value,
            },
            unconfigured: self.unconfigured,
            provision: self.provision,
            auto_serial: self.auto_serial,
            default_aim: self.default_auto_range_aim,
            backoff: self.backoff,
            backoff_initial: self.backoff_initial_ms,
            backoff_max: self.backoff_max_ms,
            face_layout: self.face_layout,
            base_layout: base,
        })
    }
}

impl DialFile {
    /// The entry for `d`, its `uid` left out where `uids` gives it.
    fn from_binding(
        d: &DialBinding,
        uids: &BTreeMap<EntryName, DialMatch>,
    ) -> Result<Self, CommandError> {
        let (backlight, fixed, rules) = match &d.backlight {
            Backlight::Inherit => (None, None, None),
            Backlight::None => (Some(Mode::None), None, None),
            Backlight::Fixed(color) => (Some(Mode::Fixed), Some(*color), None),
            Backlight::Rules { rules, fallback } => (
                Some(Mode::Rules),
                *fallback,
                Some(
                    rules
                        .iter()
                        .map(|r| RuleFile {
                            up_to: r.up_to,
                            red: r.color.red,
                            green: r.color.green,
                            blue: r.color.blue,
                        })
                        .collect(),
                ),
            ),
        };
        let face = d.face.as_ref().map(|face| FaceFile {
            template: Some(face.template())
                .filter(|template| *template != Template::Blank),
            title: Some(face.title().clone()).filter(|title| !title.is_empty()),
            unit: Some(face.unit().clone()).filter(|unit| !unit.is_empty()),
            danger_zone: face.danger_zone(),
            layout: face.overrides(),
        });
        let mut sources = d
            .sources
            .iter()
            .enumerate()
            .map(|(index, source)| {
                SourceFile::from_binding(source).map_err(|what| {
                    invalid(format!(
                        "dial {} source {}: {what} cannot be written to the file",
                        d.name,
                        index + 1
                    ))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        // A first source driving the needle with no settings of its own is
        // written with the dial's own keys.
        let inline = sources
            .first()
            .is_some_and(SourceFile::fits_inline)
            .then(|| sources.remove(0));
        let Settings {
            debug,
            poll_interval,
            timeout,
            redraw_interval,
            delta,
            average,
            backoff,
            backoff_initial,
            backoff_max,
        } = d.settings;
        let mut file = Self {
            name: d.name.clone(),
            uid: Some(d.uid.clone())
                .filter(|uid| uids.get(&d.name) != Some(uid)),
            preset: None,
            sensor: None,
            command: None,
            file: None,
            filter: None,
            interface: None,
            sum_interfaces: None,
            min: None,
            max: None,
            debug,
            poll_interval_ms: poll_interval,
            timeout_ms: timeout,
            redraw_interval_ms: redraw_interval,
            delta,
            average_ms: average,
            backoff,
            backoff_initial_ms: backoff_initial,
            backoff_max_ms: backoff_max,
            backlight,
            fixed,
            rules,
            critical: d.critical.to_vec(),
            value: d.value,
            auto_range: None,
            face,
            sources,
        };
        if let Some(source) = inline {
            file.set_inline(source);
        }
        Ok(file)
    }
    /// Writes `source`'s input keys as the dial's own.
    fn set_inline(
        &mut self,
        source: SourceFile,
    ) {
        self.preset = source.preset;
        self.sensor = source.sensor;
        self.command = source.command;
        self.file = source.file;
        self.filter = source.filter;
        self.interface = source.interface;
        self.sum_interfaces = source.sum_interfaces;
        self.min = source.min;
        self.max = source.max;
        self.auto_range = source.auto_range;
    }
    /// The source the dial's own input keys make, if it has any: it drives
    /// the needle with the dial's settings.
    fn take_inline(&mut self) -> Option<SourceFile> {
        let source = SourceFile {
            preset: self.preset.take(),
            sensor: self.sensor.take(),
            command: self.command.take(),
            file: self.file.take(),
            filter: self.filter.take(),
            interface: self.interface.take(),
            sum_interfaces: self.sum_interfaces.take(),
            min: self.min.take(),
            max: self.max.take(),
            debug: None,
            poll_interval_ms: None,
            timeout_ms: None,
            redraw_interval_ms: None,
            delta: None,
            average_ms: None,
            backoff: None,
            backoff_initial_ms: None,
            backoff_max_ms: None,
            auto_range: self.auto_range.take(),
            sink: None,
        };
        source.has_input_keys().then_some(source)
    }
    /// The entry as a binding of `uid`: its own, else the one `[uids]` gives.
    fn into_binding(
        mut self,
        base: Layout,
        uid: DialMatch,
    ) -> Result<DialBinding, CommandError> {
        let inline = self.take_inline();
        let name = self.name;
        let fail = |message: String| invalid(format!("dial {name}: {message}"));
        let backlight = match (self.backlight, self.fixed, self.rules) {
            (None, None, None) | (Some(Mode::Inherit), None, None) => {
                Backlight::Inherit
            }
            (Some(Mode::Inherit), _, _) => {
                return Err(fail(
                    "backlight \"inherit\" takes no fixed colour or rules"
                        .into(),
                ));
            }
            (None, _, _) => {
                return Err(fail(
                    "a fixed colour or rules need backlight = \"fixed\" or \"rules\""
                        .into(),
                ));
            }
            (Some(Mode::None), None, None) => Backlight::None,
            (Some(Mode::None), _, _) => {
                return Err(fail(
                    "backlight \"none\" takes no fixed colour or rules".into(),
                ));
            }
            (Some(Mode::Fixed), Some(color), None) => Backlight::Fixed(color),
            (Some(Mode::Fixed), None, _) => {
                return Err(fail(
                    "backlight \"fixed\" needs a fixed colour".into(),
                ));
            }
            (Some(Mode::Fixed), Some(_), Some(_)) => {
                return Err(fail("backlight \"fixed\" takes no rules".into()));
            }
            (Some(Mode::Rules), fallback, Some(rules)) => Backlight::rules(
                rules
                    .into_iter()
                    .map(|r| Rule {
                        up_to: r.up_to,
                        color: Rgb {
                            red: r.red,
                            green: r.green,
                            blue: r.blue,
                        },
                    })
                    .collect(),
                fallback,
            )
            .map_err(|error| fail(error.message))?,
            (Some(Mode::Rules), _, None) => {
                return Err(fail("backlight \"rules\" needs rules".into()));
            }
        };
        let face = self
            .face
            .map(|face| {
                Face::new(
                    face.template.unwrap_or(Template::Blank),
                    face.title.unwrap_or_default(),
                    face.unit.unwrap_or_default(),
                )
                .and_then(|built| {
                    built
                        .with_danger_zone(face.danger_zone)
                        .with_layout(base, face.layout)
                })
            })
            .transpose()
            .map_err(|error| fail(error.message))?;
        // The dial's own source is source 1; the tables count on from it.
        let first = 1 + usize::from(inline.is_some());
        let inline = inline
            .map(|source| source.into_binding().map_err(fail))
            .transpose()?;
        let sources = inline
            .into_iter()
            .map(Ok)
            .chain(self.sources.into_iter().zip(first..).map(
                |(source, number)| {
                    source.into_binding().map_err(|message| {
                        fail(format!("source {number}: {message}"))
                    })
                },
            ))
            .collect::<Result<_, _>>()?;
        DialBinding {
            settings: Settings {
                debug: self.debug,
                poll_interval: self.poll_interval_ms,
                timeout: self.timeout_ms,
                redraw_interval: self.redraw_interval_ms,
                delta: self.delta,
                average: self.average_ms,
                backoff: self.backoff,
                backoff_initial: self.backoff_initial_ms,
                backoff_max: self.backoff_max_ms,
            },
            sources,
            backlight,
            face,
            critical: self.critical.into(),
            value: self.value,
            ..DialBinding::new(name.clone(), uid)
        }
        .checked()
        .map_err(|error| invalid(error.message))
    }
}

impl SourceFile {
    /// Whether it can be written with its dial's own keys: it drives the
    /// needle and sets nothing of its own.
    fn fits_inline(&self) -> bool {
        self.sink.is_none()
            && self.debug.is_none()
            && self.poll_interval_ms.is_none()
            && self.timeout_ms.is_none()
            && self.redraw_interval_ms.is_none()
            && self.delta.is_none()
            && self.average_ms.is_none()
            && self.backoff.is_none()
            && self.backoff_initial_ms.is_none()
            && self.backoff_max_ms.is_none()
    }
    /// Whether any key saying what it reads or on what range is set.
    fn has_input_keys(&self) -> bool {
        self.preset.is_some()
            || self.sensor.is_some()
            || self.command.is_some()
            || self.file.is_some()
            || self.filter.is_some()
            || self.interface.is_some()
            || self.sum_interfaces.is_some()
            || self.min.is_some()
            || self.max.is_some()
            || self.auto_range.is_some()
    }
    /// The keys of `source`, leaving out what equals its preset's; fails
    /// naming what the file cannot hold.
    fn from_binding(source: &SourceBinding) -> Result<Self, String> {
        let preset = source.preset;
        let own_input = Some(&source.input).filter(|input| {
            preset.and_then(Preset::input).as_ref() != Some(*input)
        });
        let (sensor, command, file, filter, interface) = match own_input {
            None => (None, None, None, None, None),
            Some(Input::Sensor(id)) => {
                (Some(id.clone()), None, None, None, None)
            }
            Some(Input::External(external)) => {
                let filter = external.filter().map(str::to_owned);
                match external.origin() {
                    Origin::Command(argv) => {
                        (None, Some(argv.clone()), None, filter, None)
                    }
                    Origin::File(path) => {
                        (None, None, Some(path.clone()), filter, None)
                    }
                }
            }
            Some(Input::Network(network))
                if preset.and_then(Preset::direction)
                    == Some(network.direction) =>
            {
                (None, None, None, None, Some(network))
            }
            Some(input) => return Err(format!("{input} without its preset")),
        };
        let (min, max) = match (source.scale, preset) {
            (ScaleSetting::Fixed(scale), Some(preset)) => {
                let given = preset.scale();
                (
                    (scale.min() != given.min()).then_some(scale.min()),
                    (scale.max() != given.max()).then_some(scale.max()),
                )
            }
            (ScaleSetting::Fixed(scale), None) => {
                (Some(scale.min()), Some(scale.max()))
            }
            (ScaleSetting::Current, Some(preset)) => {
                return Err(format!(
                    "a range from the first reading with preset {}",
                    preset.name()
                ));
            }
            (ScaleSetting::Current, None) => (None, None),
        };
        // Only what differs from the preset's auto-range is written.
        let given = preset.and_then(Preset::auto_range);
        let auto_range = match (source.auto_range, given) {
            (None, None) => None,
            (None, Some(_)) => Some(Entry::None),
            (Some(auto), given) => {
                let own = AutoRangeFile {
                    window_ms: Some(auto.window()).filter(|own| {
                        given.is_none_or(|given| given.window() != *own)
                    }),
                    settle_ms: Some(auto.settle()).filter(|own| {
                        given.is_none_or(|given| given.settle() != *own)
                    }),
                    min_zoom: Some(auto.min_zoom()).filter(|own| {
                        given.is_none_or(|given| given.min_zoom() != *own)
                    }),
                    start_around: auto.start_around(),
                    aim: auto.aim(),
                    ceiling: auto.ceiling(),
                };
                (own != AutoRangeFile::default()).then_some(Entry::Table(own))
            }
        };
        let Settings {
            debug,
            poll_interval,
            timeout,
            redraw_interval,
            delta,
            average,
            backoff,
            backoff_initial,
            backoff_max,
        } = source.settings;
        Ok(Self {
            preset,
            sensor,
            command,
            file,
            filter,
            interface: interface.map(|network| network.interface.clone()),
            sum_interfaces: interface
                .filter(|network| !network.sum)
                .map(|_| false),
            min,
            max,
            debug,
            poll_interval_ms: poll_interval,
            timeout_ms: timeout,
            redraw_interval_ms: redraw_interval,
            delta,
            average_ms: average,
            backoff,
            backoff_initial_ms: backoff_initial,
            backoff_max_ms: backoff_max,
            auto_range,
            sink: Some(&source.sink)
                .filter(|sink| **sink != Sink::Needle)
                .map(SinkFile::from_sink),
        })
    }
    fn into_binding(self) -> Result<SourceBinding, String> {
        let network =
            match (self.interface, self.preset.and_then(Preset::direction)) {
                (None, _) => {
                    if self.sum_interfaces.is_some() {
                        return Err("sum_interfaces needs interface".into());
                    }
                    None
                }
                (Some(interface), Some(direction)) => {
                    Some(Input::Network(Network {
                        interface,
                        direction,
                        sum: self.sum_interfaces.unwrap_or(true),
                    }))
                }
                (Some(_), None) => {
                    return Err(
                        "interface needs preset net-in or net-out".into()
                    );
                }
            };
        let input = match (self.sensor, self.command, self.file, self.filter) {
            (None, None, None, None) => None,
            (Some(id), None, None, None) => Some(Input::Sensor(id)),
            (None, Some(argv), None, filter) => Some(Input::External(
                External::command(argv, filter).map_err(|e| e.message)?,
            )),
            (None, None, Some(path), filter) => Some(Input::External(
                External::file(path, filter).map_err(|e| e.message)?,
            )),
            (_, None, None, Some(_)) => {
                return Err("filter needs a command or file".into());
            }
            _ => {
                return Err("give only one of sensor, command and file".into());
            }
        };
        let input = match (input, network, self.preset) {
            (Some(_), Some(_), _) => {
                return Err(
                    "interface cannot be combined with sensor, command or file"
                        .into(),
                );
            }
            (None, Some(network), _) => network,
            (Some(input), None, _) => input,
            (None, None, Some(preset)) => {
                preset.input().ok_or_else(|| preset.missing())?
            }
            (None, None, None) => {
                return Err(
                    "give a sensor, command, file or preset to read".into()
                );
            }
        };
        let scale = match (self.min, self.max, self.preset) {
            // Either bound of a preset source can be given alone.
            (min, max, Some(preset)) => {
                let given = preset.scale();
                ScaleSetting::Fixed(
                    Scale::new(
                        min.unwrap_or(given.min()),
                        max.unwrap_or(given.max()),
                    )
                    .map_err(|e| e.message)?,
                )
            }
            (Some(min), Some(max), None) => ScaleSetting::Fixed(
                Scale::new(min, max).map_err(|e| e.message)?,
            ),
            (None, None, None) => ScaleSetting::Current,
            _ => return Err("min and max must be given together".into()),
        };
        let given = self.preset.and_then(Preset::auto_range);
        let auto_range = match (self.auto_range, given) {
            (Some(Entry::None), _) | (None, None) => None,
            (None, Some(given)) => Some(given),
            (Some(Entry::Table(auto)), given) => {
                let (Some(window), Some(settle), Some(min_zoom)) = (
                    auto.window_ms.or(given.map(|given| given.window())),
                    auto.settle_ms.or(given.map(|given| given.settle())),
                    auto.min_zoom.or(given.map(|given| given.min_zoom())),
                )
                else {
                    return Err(
                        "auto_range needs window_ms, settle_ms and min_zoom"
                            .into(),
                    );
                };
                Some(
                    AutoRange::new(window, settle, min_zoom)
                        .map_err(|e| e.message)?
                        .with_start_around(auto.start_around)
                        .with_aim(auto.aim)
                        .with_ceiling(auto.ceiling),
                )
            }
        };
        Ok(SourceBinding {
            preset: self.preset,
            auto_range,
            settings: Settings {
                debug: self.debug,
                poll_interval: self.poll_interval_ms,
                timeout: self.timeout_ms,
                redraw_interval: self.redraw_interval_ms,
                delta: self.delta,
                average: self.average_ms,
                backoff: self.backoff,
                backoff_initial: self.backoff_initial_ms,
                backoff_max: self.backoff_max_ms,
            },
            sink: self.sink.map_or(Sink::Needle, SinkFile::into_sink),
            ..SourceBinding::new(input, scale)
        })
    }
}
