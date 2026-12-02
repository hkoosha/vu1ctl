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
    Backlight,
    CommandTimeout,
    Defaults,
    DialBinding,
    PollInterval,
    Rule,
    Scale,
    ScaleSetting,
    SensorValue,
};
use super::face::{
    Face,
    FaceText,
    Layout,
    LayoutPatch,
    Template,
};
use super::input::{
    External,
    Input,
    Origin,
};
use super::matching::{
    AliasName,
    DialMatch,
};
use super::network::{
    Interface,
    Network,
};
use super::preset::Preset;
use super::range::{
    AutoRange,
    Span,
};
use super::reading::SensorId;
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
use crate::server::rpc::RpcError;
use crate::server::store;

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
/// An auto-range window or settle time: whole milliseconds, up to a day.
#[typekin::duration(unit = millis, domain = 1_000..=86_400_000, with = serde)]
struct WindowMillis(Duration);

pub const MAX_FILE_BYTES: usize = 64 * 1024;
const DEFAULT_INTERVAL: Duration = Duration::from_millis(500);
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(2);

fn invalid(message: impl Into<String>) -> RpcError {
    RpcError::new("configuration", message)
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
    /// Names `[[dial]]` entries may use as `uid = "a:NAME"`: each a UID or a
    /// UID pattern.
    pub aliases: BTreeMap<AliasName, DialMatch>,
    pub dials: Vec<DialBinding>,
    /// What dials without settings of their own use.
    pub defaults: Defaults,
    /// What happens to online dials without an entry.
    pub unconfigured: Unconfigured,
    /// Whether direct-mode `sensors run` provisions while a configured dial is
    /// missing; `-n`/`--no-provision` and `--with-provision` override it.
    pub provision: bool,
    /// Where auto-range dials without an `aim` of their own put the needle
    /// after a zoom; unset, the middle.
    pub default_aim: Option<Percent>,
    /// The `[daemon]` table, as written: the daemon reads it from the file,
    /// rewrites keep it; loading checks it.
    pub daemon: toml::Table,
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
            aliases: BTreeMap::new(),
            dials: Vec::new(),
            defaults: Defaults::default(),
            unconfigured: Unconfigured::Off,
            provision: true,
            default_aim: None,
            daemon: toml::Table::new(),
            face_layout: LayoutPatch::default(),
            base_layout: Layout::DEFAULT,
        }
    }
}

/// `vu1.toml` in the user's `vu1` configuration directory when it exists
/// there, else in the machine-wide one.
pub fn default_path() -> Result<PathBuf, RpcError> {
    crate::server::config::default_file("vu1.toml")
}

impl Config {
    /// Load and validate; a missing file is a `configuration` error.
    pub fn load(path: &Path) -> Result<Self, RpcError> {
        Self::read(path)?.ok_or_else(|| {
            invalid(format!(
                "{}: configuration file does not exist",
                path.display()
            ))
        })
    }
    /// Load and validate; a missing file is the default configuration.
    pub fn load_or_default(path: &Path) -> Result<Self, RpcError> {
        Ok(Self::read(path)?.unwrap_or_default())
    }
    fn read(path: &Path) -> Result<Option<Self>, RpcError> {
        match fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(RpcError::new(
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
    /// Parse and validate TOML text, its `[daemon]` table included.
    pub fn parse(text: &str) -> Result<Self, RpcError> {
        let file: File = toml::from_str(text)
            .map_err(|e| invalid(e.to_string().trim_end().to_owned()))?;
        crate::server::config::Config::parse(text)?;
        file.validate()
    }
    /// Serialize; fails if the configuration would not load back.
    pub fn to_toml(&self) -> Result<String, RpcError> {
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
    /// The entry whose `uid` is `key`, as written.
    pub fn entry(
        &self,
        key: &DialMatch,
    ) -> Option<&DialBinding> {
        self.dials.iter().find(|d| d.uid == *key)
    }
    /// What `key` names: its alias's UID or pattern, or itself; None for an
    /// alias without an entry in `aliases`.
    pub fn target(
        &self,
        key: &DialMatch,
    ) -> Option<DialMatch> {
        match key {
            DialMatch::Alias(name) => self.aliases.get(name).cloned(),
            _ => Some(key.clone()),
        }
    }
    /// The key of the entry naming exactly `uid`, its UID or an alias of it;
    /// `uid` itself when none does, for a new entry.
    pub fn key_for(
        &self,
        uid: DialUid,
    ) -> DialMatch {
        let exact = DialMatch::Uid(uid);
        self.dials
            .iter()
            .map(|d| &d.uid)
            .find(|key| self.target(key).as_ref() == Some(&exact))
            .cloned()
            .unwrap_or(exact)
    }
    /// `given` as the entries name it: a UID with an alias entry is that
    /// alias, so an edit changes the entry rather than adding another.
    pub fn key(
        &self,
        given: DialMatch,
    ) -> DialMatch {
        match given {
            DialMatch::Uid(uid) => self.key_for(uid),
            other => other,
        }
    }
    /// The entry of dial `uid` named exactly, by its UID or an alias of it.
    pub fn binding(
        &self,
        uid: DialUid,
    ) -> Option<&DialBinding> {
        self.entry(&self.key_for(uid))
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
            match self.target(&entry.uid) {
                Some(DialMatch::Uid(uid)) => {
                    resolution.dials.push((uid, index));
                    if !online.contains(&uid) {
                        resolution.unmatched.push(index);
                    }
                }
                Some(DialMatch::Glob(glob)) => patterns.push((index, glob)),
                // Validation rejects unknown aliases and aliases of aliases.
                Some(DialMatch::Alias(_)) | None => {}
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
    /// Entry `index`'s `uid` for messages, with its alias's target.
    fn shown(
        &self,
        index: usize,
    ) -> String {
        let key = &self.dials[index].uid;
        match (key, self.target(key)) {
            (DialMatch::Alias(_), Some(target)) => format!("{key} ({target})"),
            _ => key.to_string(),
        }
    }
    /// What `sensors run` gives online dial `uid` when no entry drives it:
    /// needle at 0 % and backlight off, or with `unconfigured = "defaults"`
    /// the needle at `default_value` and the backlight at
    /// `default_backlight` (each else 0 % or off). None with
    /// `unconfigured = "leave"`, or when an entry names it exactly.
    pub fn unconfigured_binding(
        &self,
        uid: DialUid,
    ) -> Option<DialBinding> {
        if self.binding(uid).is_some() {
            return None;
        }
        let (color, value) = match self.unconfigured {
            Unconfigured::Leave => return None,
            Unconfigured::Off => (Rgb::default(), percent!(0)),
            Unconfigured::Defaults => (
                self.defaults.backlight.unwrap_or_default(),
                self.defaults.value.unwrap_or(percent!(0)),
            ),
        };
        Some(
            DialBinding::new(uid, None, Backlight::Fixed(color))
                .and_then(|binding| binding.with_value(Some(value)))
                .expect("a dial without an input takes a colour and a value"),
        )
    }
    /// How long the `sensors` program and each input command may run: the
    /// configured timeout, shortened to the tick when the tick is shorter.
    pub fn command_timeout(&self) -> Duration {
        self.sensors_timeout.min(self.interval)
    }
    /// How long `binding`'s input command may run: its own timeout, else
    /// `command_timeout`.
    pub fn input_timeout(
        &self,
        binding: &DialBinding,
    ) -> Duration {
        binding
            .timeout
            .map_or_else(|| self.command_timeout(), CommandTimeout::get)
    }
    /// Replace the entry with the binding's `uid` in place, or append it.
    pub fn set_binding(
        &mut self,
        binding: DialBinding,
    ) {
        match self.dials.iter_mut().find(|d| d.uid == binding.uid) {
            Some(slot) => *slot = binding,
            None => self.dials.push(binding),
        }
    }
    /// Removes the entry whose `uid` is `key`; whether there was one.
    pub fn remove(
        &mut self,
        key: &DialMatch,
    ) -> bool {
        let before = self.dials.len();
        self.dials.retain(|d| d.uid != *key);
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
    ) -> Result<(), RpcError> {
        let base = resolve_base(patch)
            .map_err(|error| RpcError::validation(error.message))?;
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
                        RpcError::validation(format!(
                            "dial {}: {}",
                            dial.uid, error.message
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

/// `patch` over the built-in default, validated.
fn resolve_base(patch: LayoutPatch) -> Result<Layout, RpcError> {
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_value: Option<Percent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_backlight: Option<Rgb>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_auto_range_aim: Option<Percent>,
    #[serde(default, skip_serializing_if = "LayoutPatch::is_empty")]
    face_layout: LayoutPatch,
    /// Settings of `vu1ctl daemon`, and the CLI's `auto_serial`.
    #[serde(default, skip_serializing_if = "toml::Table::is_empty")]
    daemon: toml::Table,
    /// Names for dial UIDs and UID patterns, used as `uid = "a:NAME"`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    aliases: BTreeMap<AliasName, DialMatch>,
    #[serde(default, rename = "dial", skip_serializing_if = "Vec::is_empty")]
    dials: Vec<DialFile>,
}
fn default_interval() -> Duration {
    DEFAULT_INTERVAL
}
fn default_provision() -> bool {
    true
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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DialFile {
    uid: DialMatch,
    #[serde(default, skip_serializing_if = "is_false")]
    debug: bool,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    min: Option<SensorValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max: Option<SensorValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backlight: Option<Mode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fixed: Option<Rgb>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rules: Option<Vec<RuleFile>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    critical: Vec<super::binding::CriticalRange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    face: Option<Entry<FaceFile>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auto_range: Option<Entry<AutoRangeFile>>,
    /// Least milliseconds between two reads of the input; unset, every tick.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    poll_interval_ms: Option<PollInterval>,
    /// Milliseconds the input's command may run; unset, `sensors_timeout_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timeout_ms: Option<CommandTimeout>,
    /// Needle percentage of a dial without an input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    value: Option<Percent>,
    /// With an `interface` pattern, whether the interfaces it matches are
    /// added up (the default) rather than more than one refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sum_interfaces: Option<bool>,
}

/// A dial's `face` or `auto_range`: a table, or `"none"` to drop what its
/// preset gives, which only a preset dial needs to say.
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

/// Absent keys take the preset's value, or without a preset a blank face with
/// no text.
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
) -> Result<Duration, RpcError> {
    make(duration)
        .map(|_| duration)
        .map_err(|_| invalid(format!("{name} {duration:?} is out of range")))
}

impl File {
    fn from_config(config: &Config) -> Result<Self, RpcError> {
        let dials = config
            .dials
            .iter()
            .map(|d| {
                let preset = d.preset;
                let uid = d.uid.clone();
                let unwritable = |what: String| {
                    invalid(format!(
                        "dial {uid}: {what} cannot be written to the file"
                    ))
                };
                let (input, setting) = match &d.input {
                    Some((input, setting)) => (Some(input), Some(setting)),
                    None => (None, None),
                };
                // What equals the preset's is left out, so it follows the preset.
                let own_input = input.filter(|input| {
                    preset.and_then(Preset::input).as_ref() != Some(*input)
                });
                let (sensor, command, file, filter, interface) = match own_input
                {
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
                        (
                            None,
                            None,
                            None,
                            None,
                            Some(network),
                        )
                    }
                    Some(input) => {
                        return Err(unwritable(format!(
                            "{input} without its preset"
                        )));
                    }
                };
                let (min, max) = match (setting, preset) {
                    (Some(ScaleSetting::Fixed(scale)), Some(preset)) => {
                        let default = preset.scale();
                        (
                            (scale.min() != default.min())
                                .then_some(scale.min()),
                            (scale.max() != default.max())
                                .then_some(scale.max()),
                        )
                    }
                    (Some(ScaleSetting::Fixed(scale)), None) => {
                        (Some(scale.min()), Some(scale.max()))
                    }
                    (Some(ScaleSetting::Current), Some(preset)) => {
                        return Err(unwritable(format!(
                            "a range from the first reading with preset {}",
                            preset.name()
                        )));
                    }
                    (Some(ScaleSetting::Current), None) | (None, _) => {
                        (None, None)
                    }
                };
                let (backlight, fixed, rules) = match &d.backlight {
                    Backlight::Inherit => (None, None, None),
                    Backlight::None => (Some(Mode::None), None, None),
                    Backlight::Fixed(color) => {
                        (Some(Mode::Fixed), Some(*color), None)
                    }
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
                let face = match (&d.face, preset) {
                    (None, None) => None,
                    (None, Some(_)) => Some(Entry::None),
                    (Some(face), None) => Some(Entry::Table(FaceFile {
                        template: Some(face.template()),
                        title: Some(face.title().clone())
                            .filter(|title| !title.is_empty()),
                        unit: Some(face.unit().clone())
                            .filter(|unit| !unit.is_empty()),
                        danger_zone: face.danger_zone(),
                        layout: face.overrides(),
                    })),
                    (Some(face), Some(preset)) => {
                        let (template, title, unit) = preset.face();
                        let own = FaceFile {
                            template: Some(face.template())
                                .filter(|own| *own != template),
                            title: Some(face.title().clone())
                                .filter(|own| *own != title),
                            unit: Some(face.unit().clone())
                                .filter(|own| *own != unit),
                            danger_zone: face.danger_zone(),
                            layout: face.overrides(),
                        };
                        (own != FaceFile::default())
                            .then_some(Entry::Table(own))
                    }
                };
                // Only what differs from the preset's auto-range is written.
                let given = preset.and_then(Preset::auto_range);
                let auto_range = match (d.auto_range, given) {
                    (None, None) => None,
                    (None, Some(_)) => Some(Entry::None),
                    (Some(auto), given) => {
                        let own = |
                            what: &str,
                            duration: Duration,
                            given: Option<Duration>,
                        | {
                            (given != Some(duration))
                                .then(|| {
                                    WindowMillis::try_make(duration).map_err(
                                        |_| {
                                            invalid(format!(
                                                "auto-range {what} {duration:?} is out of range"
                                            ))
                                        },
                                    )
                                })
                                .transpose()
                        };
                        let own = AutoRangeFile {
                            window_ms: own(
                                "window",
                                auto.window(),
                                given.map(|given| given.window()),
                            )?,
                            settle_ms: own(
                                "settle",
                                auto.settle(),
                                given.map(|given| given.settle()),
                            )?,
                            min_zoom: Some(auto.min_zoom()).filter(|own| {
                                given.is_none_or(|given| given.min_zoom() != *own)
                            }),
                            start_around: auto.start_around(),
                            aim: auto.aim(),
                            ceiling: auto.ceiling(),
                        };
                        (own != AutoRangeFile::default())
                            .then_some(Entry::Table(own))
                    }
                };
                Ok(DialFile {
                    uid,
                    debug: d.debug,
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
                    backlight,
                    fixed,
                    rules,
                    critical: d.critical.to_vec(),
                    face,
                    auto_range,
                    poll_interval_ms: d.poll_interval,
                    timeout_ms: d.timeout,
                    value: d.value,
                })
            })
            .collect::<Result<_, RpcError>>()?;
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
            unconfigured: config.unconfigured,
            provision: config.provision,
            face_layout: config.face_layout,
            daemon: config.daemon.clone(),
            aliases: config.aliases.clone(),
            dials,
        })
    }
    fn validate(self) -> Result<Config, RpcError> {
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
        for (name, target) in &self.aliases {
            if let DialMatch::Alias(_) = target {
                return Err(invalid(format!(
                    "alias {name} names another alias; give a UID or UID pattern"
                )));
            }
        }
        let mut dials: Vec<DialBinding> = Vec::with_capacity(self.dials.len());
        let mut targets = BTreeMap::new();
        for dial in self.dials {
            let uid = dial.uid;
            let target = match &uid {
                DialMatch::Alias(name) => {
                    self.aliases.get(name).cloned().ok_or_else(|| {
                        invalid(format!(
                            "dial {uid}: no alias {name} in [aliases]"
                        ))
                    })?
                }
                other => other.clone(),
            };
            if let Some(earlier) = targets.insert(target.clone(), uid.clone()) {
                return Err(invalid(if earlier == uid {
                    format!("dial {uid} is configured more than once")
                }
                else {
                    format!(
                        "dial {uid} and dial {earlier} both name {target}; keep one entry"
                    )
                }));
            }
            let dial_error = |e: RpcError| {
                invalid(format!(
                    "dial {uid}: {}",
                    e.message
                        .strip_prefix(&format!("dial {uid}: "))
                        .unwrap_or(&e.message)
                ))
            };
            if dial.value.is_some() && dial.preset.is_some() {
                return Err(invalid(format!(
                    "dial {uid}: value cannot be combined with a preset"
                )));
            }
            let network = match (
                dial.interface,
                dial.preset.and_then(Preset::direction),
            ) {
                (None, _) => {
                    if dial.sum_interfaces.is_some() {
                        return Err(invalid(format!(
                            "dial {uid}: sum_interfaces needs interface"
                        )));
                    }
                    None
                }
                (Some(interface), Some(direction)) => {
                    Some(Input::Network(Network {
                        interface,
                        direction,
                        sum: dial.sum_interfaces.unwrap_or(true),
                    }))
                }
                (Some(_), None) => {
                    return Err(invalid(format!(
                        "dial {uid}: interface needs preset net-in or net-out"
                    )));
                }
            };
            let input = match (
                dial.sensor,
                dial.command,
                dial.file,
                dial.filter,
            ) {
                (None, None, None, None) => None,
                (Some(id), None, None, None) => Some(Input::Sensor(id)),
                (None, Some(argv), None, filter) => Some(Input::External(
                    External::command(argv, filter).map_err(dial_error)?,
                )),
                (None, None, Some(path), filter) => Some(Input::External(
                    External::file(path, filter).map_err(dial_error)?,
                )),
                (_, None, None, Some(_)) => {
                    return Err(invalid(format!(
                        "dial {uid}: filter needs a command or file"
                    )));
                }
                _ => {
                    return Err(invalid(format!(
                        "dial {uid}: give only one of sensor, command and file"
                    )));
                }
            };
            let input = match (input, network, dial.preset) {
                (Some(_), Some(_), _) => {
                    return Err(invalid(format!(
                        "dial {uid}: interface cannot be combined with sensor, command or file"
                    )));
                }
                (None, Some(network), _) => Some(network),
                (None, None, Some(preset)) => {
                    Some(preset.input().ok_or_else(|| {
                        invalid(format!("dial {uid}: {}", preset.missing()))
                    })?)
                }
                (input, None, _) => input,
            };
            let input = match (input, dial.min, dial.max, dial.preset) {
                // Either bound of a preset dial can be given alone.
                (Some(input), min, max, Some(preset)) => {
                    let given = preset.scale();
                    let scale = Scale::new(
                        min.unwrap_or(given.min()),
                        max.unwrap_or(given.max()),
                    )
                    .map_err(dial_error)?;
                    Some((input, ScaleSetting::Fixed(scale)))
                }
                (Some(input), Some(min), Some(max), None) => {
                    let scale = Scale::new(min, max).map_err(dial_error)?;
                    Some((input, ScaleSetting::Fixed(scale)))
                }
                (Some(input), None, None, None) => {
                    Some((input, ScaleSetting::Current))
                }
                (Some(_), _, _, None) => {
                    return Err(invalid(format!(
                        "dial {uid}: min and max must be given together"
                    )));
                }
                (None, None, None, _) => None,
                _ => {
                    return Err(invalid(format!(
                        "dial {uid}: min and max need a sensor, command or file"
                    )));
                }
            };
            if dial.value.is_some() && input.is_some() {
                return Err(invalid(format!(
                    "dial {uid}: value cannot be combined with sensor, command or file"
                )));
            }
            let backlight = match (dial.backlight, dial.fixed, dial.rules) {
                (None, None, None) | (Some(Mode::Inherit), None, None) => {
                    Backlight::Inherit
                }
                (Some(Mode::Inherit), _, _) => {
                    return Err(invalid(format!(
                        "dial {uid}: backlight \"inherit\" takes no fixed colour or rules"
                    )));
                }
                (None, _, _) => {
                    return Err(invalid(format!(
                        "dial {uid}: a fixed colour or rules need backlight = \"fixed\" or \"rules\""
                    )));
                }
                (Some(Mode::None), None, None) => Backlight::None,
                (Some(Mode::None), _, _) => {
                    return Err(invalid(format!(
                        "dial {uid}: backlight \"none\" takes no fixed colour or rules"
                    )));
                }
                (Some(Mode::Fixed), Some(color), None) => {
                    Backlight::Fixed(color)
                }
                (Some(Mode::Fixed), None, _) => {
                    return Err(invalid(format!(
                        "dial {uid}: backlight \"fixed\" needs a fixed colour"
                    )));
                }
                (Some(Mode::Fixed), Some(_), Some(_)) => {
                    return Err(invalid(format!(
                        "dial {uid}: backlight \"fixed\" takes no rules"
                    )));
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
                .map_err(dial_error)?,
                (Some(Mode::Rules), _, None) => {
                    return Err(invalid(format!(
                        "dial {uid}: backlight \"rules\" needs rules"
                    )));
                }
            };
            let face = match (dial.face, dial.preset) {
                (Some(Entry::None), _) | (None, None) => None,
                (Some(Entry::Table(face)), _) => Some(face),
                (None, Some(_)) => Some(FaceFile::default()),
            }
            .map(|face| {
                let (template, title, unit) = dial.preset.map_or_else(
                    || {
                        (
                            Template::Blank,
                            FaceText::default(),
                            FaceText::default(),
                        )
                    },
                    Preset::face,
                );
                Face::new(
                    face.template.unwrap_or(template),
                    face.title.unwrap_or(title),
                    face.unit.unwrap_or(unit),
                )
                .and_then(|built| {
                    built
                        .with_danger_zone(face.danger_zone)
                        .with_layout(base, face.layout)
                })
            })
            .transpose()
            .map_err(dial_error)?;
            let given = dial.preset.and_then(Preset::auto_range);
            let auto_range = match (dial.auto_range, given) {
                (Some(Entry::None), _) | (None, None) => None,
                (None, Some(given)) => Some(given),
                (Some(Entry::Table(auto)), given) => {
                    let (Some(window), Some(settle), Some(min_zoom)) = (
                        auto.window_ms
                            .map(WindowMillis::get)
                            .or(given.map(|given| given.window())),
                        auto.settle_ms
                            .map(WindowMillis::get)
                            .or(given.map(|given| given.settle())),
                        auto.min_zoom.or(given.map(|given| given.min_zoom())),
                    )
                    else {
                        return Err(invalid(format!(
                            "dial {uid}: auto_range needs window_ms, settle_ms and min_zoom"
                        )));
                    };
                    Some(
                        AutoRange::new(window, settle, min_zoom)
                            .map_err(dial_error)?
                            .with_start_around(auto.start_around)
                            .with_aim(auto.aim)
                            .with_ceiling(auto.ceiling),
                    )
                }
            };
            dials.push(
                DialBinding::new(uid.clone(), input, backlight)
                    .map(|binding| binding.with_debug(dial.debug))
                    .map(|binding| binding.with_critical(dial.critical.into()))
                    .and_then(|binding| binding.with_preset(dial.preset))
                    .and_then(|binding| binding.with_face(face))
                    .and_then(|binding| binding.with_auto_range(auto_range))
                    .and_then(|binding| {
                        binding.with_poll_interval(dial.poll_interval_ms)
                    })
                    .and_then(|binding| binding.with_timeout(dial.timeout_ms))
                    .and_then(|binding| binding.with_value(dial.value))
                    .map_err(dial_error)?,
            );
        }
        Ok(Config {
            interval: self.interval,
            source: self.source,
            sensors_command,
            sensors_timeout: self.sensors_timeout,
            sysfs_root,
            lhm_url,
            aliases: self.aliases,
            dials,
            defaults: Defaults {
                backlight: self.default_backlight,
                value: self.default_value,
            },
            unconfigured: self.unconfigured,
            provision: self.provision,
            default_aim: self.default_auto_range_aim,
            daemon: self.daemon,
            face_layout: self.face_layout,
            base_layout: base,
        })
    }
}
