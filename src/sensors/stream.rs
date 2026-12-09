//! The streaming loop: read every source's input once per tick, work out each
//! source's range and what its sink shows, and deliver to each dial only what
//! changed: the needle from its needle sources, the backlight from the needle,
//! and the display from the face and the display sinks' marks. A sink takes a
//! new reading only once it moved by the source's delta, and a display sink no
//! sooner than its redraw interval after the last one it took. A dial none of
//! whose sources has a usable reading shows ERROR, its needle left where it
//! was. What a dial does not set itself comes from the defaults. Entries
//! naming a UID pattern drive the one online dial it matches (see
//! `Config::resolve`); online dials no entry drives go dark (see
//! `Config::unconfigured`).
use std::collections::{
    BTreeMap,
    BTreeSet,
};
use std::path::Path;
use std::sync::atomic::{
    AtomicBool,
    Ordering,
};
use std::time::{
    Duration,
    Instant,
    SystemTime,
};
use std::{
    fs,
    thread,
};

use serde_json::{
    Value,
    json,
};

use super::binding::{
    DialBinding,
    PollInterval,
    Scale,
    ScaleSetting,
    SensorValue,
    SourceBinding,
};
use super::config::{
    Config,
    Resolution,
    SourceKind,
};
use super::face::{
    self,
    Face,
    Mark,
    Picture,
};
use super::input::Input;
use super::matching::{
    DialMatch,
    EntryName,
};
use super::output::Output;
use super::range::Tracker;
use super::{
    DEBUG_LOG,
    Source,
};
use crate::serial::backlight::Rgb;
use crate::serial::controller::DeliveryGeneration;
use crate::serial::device::DialUid;
use crate::serial::needle::Percent;
use crate::server::rpc::RpcError;
use crate::server::target::Target;

const REFRESH: Duration = Duration::from_secs(10);
const RECONNECT_MIN: Duration = Duration::from_secs(1);
const RECONNECT_MAX: Duration = Duration::from_secs(30);

/// What a dial's display shows, when vu1ctl draws it.
#[derive(Clone, PartialEq)]
enum Screen {
    /// The face, if any, labelled for the needle's scale, under the display
    /// sinks' marks.
    Picture(Picture),
    /// The generated face marked ERROR.
    StallFace(Face),
    /// A blank display marked ERROR, for a dial without a generated face. It
    /// stays after a source recovers unless the dial has display sinks: there is
    /// no picture of the dial's own to go back to.
    Stall,
}
impl Screen {
    fn render(&self) -> Result<Vec<u8>, RpcError> {
        match self {
            Self::Picture(picture) => picture.render(),
            Self::StallFace(face) => face.render_stall(),
            Self::Stall => face::stall_screen(),
        }
    }
}

/// Last values admitted per dial; anything else is sent.
#[derive(Default)]
struct Sent {
    value: Option<Percent>,
    color: Option<Rgb>,
    screen: Option<Screen>,
}

/// A dial and the index of one of its entry's sources.
type SourceKey = (DialUid, usize);

/// A source's last reading, shown until its `poll_interval` lets its input be
/// read again.
struct Held {
    input: Input,
    poll_interval: PollInterval,
    /// When the input may be read again.
    until: Instant,
    reading: Result<SensorValue, String>,
}

/// The reading a source's sink shows, and when the sink took it.
#[derive(Clone, Copy)]
struct Taken {
    value: SensorValue,
    at: Instant,
}

/// What a debugged source last logged: its reading, its scale and the reading
/// its sink shows.
type SourceLogged = (
    Result<SensorValue, String>,
    Option<Scale>,
    Option<SensorValue>,
);
/// What a debugged dial last logged: its needle, the scale labelling it, the
/// marks, whether it is online and why it stalls.
type DialLogged = (
    Option<Percent>,
    Option<Scale>,
    Vec<Mark>,
    bool,
    Option<String>,
);

/// Logs a problem once per change of its message, and its recovery once.
#[derive(Default)]
pub(crate) struct Reporter {
    active: BTreeMap<String, String>,
}
impl Reporter {
    pub(crate) fn problem(
        &mut self,
        key: &str,
        message: String,
    ) {
        if self.active.get(key) != Some(&message) {
            tracing::warn!(key, "{message}");
            self.active.insert(key.to_owned(), message);
        }
    }
    pub(crate) fn clear(
        &mut self,
        key: &str,
    ) {
        if self.active.remove(key).is_some() {
            tracing::info!(key, "recovered");
        }
    }
}

fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    fs::metadata(path).ok().map(|metadata| {
        (
            metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            metadata.len(),
        )
    })
}

/// Outcome of one dial in one tick.
enum Status {
    Unchanged,
    Admitted(Vec<DeliveryGeneration>),
    Offline,
    /// No usable reading: ERROR was admitted with these generations; the needle
    /// stays where it was.
    Stale(String, Vec<DeliveryGeneration>),
    Failed(RpcError),
}

/// One source's reading in one tick, and what its sink shows.
struct SourceOutcome {
    input: Input,
    reading: Result<SensorValue, String>,
    /// The reading its sink shows.
    shown: Option<SensorValue>,
    scale: Option<Scale>,
}

/// One dial's computed values and delivery outcome in one tick.
struct Outcome {
    uid: DialUid,
    /// The entry driving it; None for a dial without one.
    name: Option<EntryName>,
    percent: Option<Percent>,
    /// The needle's scale.
    scale: Option<Scale>,
    color: Option<Rgb>,
    sources: Vec<SourceOutcome>,
    status: Status,
}

/// What one dial should show this tick.
struct Wanted {
    screen: Option<Screen>,
    percent: Option<Percent>,
    scale: Option<Scale>,
    color: Option<Rgb>,
    sources: Vec<SourceOutcome>,
    /// Why no source has a usable reading.
    stale: Option<String>,
}

struct Stream<'a> {
    path: &'a Path,
    kind: Option<SourceKind>,
    config: Config,
    /// Which dial each entry of `config` drives among `online`.
    resolution: Resolution,
    stamp: Option<(SystemTime, u64)>,
    source: Source,
    output: Output,
    sent: BTreeMap<DialUid, Sent>,
    online: BTreeSet<DialUid>,
    /// Automatic ranges, kept while a dial is offline and restarted on config
    /// reload.
    trackers: BTreeMap<SourceKey, Tracker>,
    /// Current-range scales: the first reading ±10 %, kept while the source's
    /// input is unchanged.
    anchors: BTreeMap<SourceKey, Scale>,
    /// Readings of sources with a `poll_interval`.
    held: BTreeMap<SourceKey, Held>,
    /// What each source's sink shows.
    taken: BTreeMap<SourceKey, Taken>,
    /// Debugged sources' and dials' last logged state, so they log again only
    /// on change.
    logged_sources: BTreeMap<SourceKey, SourceLogged>,
    logged_dials: BTreeMap<DialUid, DialLogged>,
    report: Reporter,
}

/// The entry of `config` that drives `uid` by `resolution`.
fn driven<'a>(
    config: &'a Config,
    resolution: &Resolution,
    uid: DialUid,
) -> Option<&'a DialBinding> {
    resolution.entry(uid).map(|index| &config.dials[index])
}

/// Source `key` of the entry of `config` that drives its dial, with the entry.
fn source_of<'a>(
    config: &'a Config,
    resolution: &Resolution,
    (uid, index): SourceKey,
) -> Option<(&'a DialBinding, &'a SourceBinding)> {
    let dial = driven(config, resolution, uid)?;
    Some((dial, dial.sources.get(index)?))
}

impl Stream<'_> {
    fn source_kind(&self) -> SourceKind {
        self.kind.unwrap_or(self.config.source)
    }
    /// Works out again which dial each entry drives, reporting patterns that
    /// match several dials.
    fn resolve(&mut self) {
        self.resolution = self.config.resolve(&self.online);
        if self.resolution.problems.is_empty() {
            self.report.clear("dial entries");
        }
        else {
            self.report.problem(
                "dial entries",
                format!(
                    "leaving dials alone: {}",
                    self.resolution.problems.join("; ")
                ),
            );
        }
    }
    /// Whether some entry's dial is not online, which provisioning may bring
    /// back.
    fn missing(&self) -> bool {
        !self.resolution.unmatched.is_empty()
    }
    /// Applies an edited config; an invalid edit keeps the previous one active.
    /// Nothing is reset: each dial gets only what now differs from what it last
    /// received, sinks keep what they show while their source's input is
    /// unchanged, and automatic ranges carry on where the input, its range and
    /// the auto-range settings are unchanged.
    fn reload(&mut self) {
        let current = stamp(self.path);
        if current == self.stamp {
            return;
        }
        self.stamp = current;
        match Config::load(self.path) {
            Ok(config) => {
                let previous = std::mem::replace(&mut self.config, config);
                let before = self.resolution.clone();
                self.resolve();
                let (config, after) = (&self.config, &self.resolution);
                let kept = |key: SourceKey,
                            same: &dyn Fn(
                    &SourceBinding,
                    &SourceBinding,
                ) -> bool| {
                    match (
                        source_of(&previous, &before, key),
                        source_of(config, after, key),
                    ) {
                        (Some((_, old)), Some((_, new))) => {
                            old.input == new.input && same(old, new)
                        }
                        _ => false,
                    }
                };
                self.trackers.retain(|key, _| {
                    kept(*key, &|old, new| {
                        old.scale == new.scale
                            && old.auto_range_with(previous.default_aim)
                                == new.auto_range_with(config.default_aim)
                    })
                });
                self.anchors.retain(|key, _| {
                    kept(*key, &|_, new| new.scale == ScaleSetting::Current)
                });
                self.taken.retain(|key, _| kept(*key, &|_, _| true));
                self.logged_sources.clear();
                self.logged_dials.clear();
                let kind = self.source_kind();
                self.source.reload(&self.config, kind);
                self.report.clear("config");
                tracing::info!(path = %self.path.display(), "configuration reloaded");
                match self.config.changes_from(&previous) {
                    Ok(changes) if changes.is_empty() => {
                        tracing::info!("no setting changed");
                    }
                    Ok(changes) => {
                        for change in changes {
                            tracing::info!("{change}");
                        }
                    }
                    Err(error) => {
                        tracing::warn!("cannot tell what changed: {error}");
                    }
                }
            }
            Err(error) => self.report.problem(
                "config",
                format!("keeping the previous configuration: {error}"),
            ),
        }
    }
    fn refresh(&mut self) -> Result<(), RpcError> {
        let online = self.output.online()?;
        // A dial that reappears may have lost its state: resend everything to it.
        for uid in online.difference(&self.online) {
            self.sent.remove(uid);
        }
        self.online = online;
        self.resolve();
        Ok(())
    }
    /// Reads every source's input, except those of sources in `held`.
    fn sample(
        &mut self,
        held: &BTreeMap<SourceKey, Result<SensorValue, String>>,
    ) -> BTreeMap<Input, Result<SensorValue, String>> {
        let config = &self.config;
        let inputs = self.resolution.dials.iter().flat_map(|&(uid, index)| {
            let dial = &config.dials[index];
            dial.sources
                .iter()
                .enumerate()
                .filter(move |(source, _)| !held.contains_key(&(uid, *source)))
                .map(move |(_, source)| {
                    let settings = dial.settings_of(source);
                    (&source.input, settings.debug(), config.timeout(settings))
                })
        });
        super::sample(&mut self.source, inputs)
    }
    /// The readings of sources whose `poll_interval` has not passed since their
    /// input was last read; a changed input or interval reads it again.
    fn held(
        &mut self,
        now: Instant,
    ) -> BTreeMap<SourceKey, Result<SensorValue, String>> {
        let (config, resolution) = (&self.config, &self.resolution);
        let current = |key: SourceKey, held: &Held| {
            source_of(config, resolution, key).is_some_and(|(dial, source)| {
                source.input == held.input
                    && dial.settings_of(source).poll_interval
                        == Some(held.poll_interval)
            })
        };
        self.held.retain(|key, held| current(*key, held));
        self.held
            .iter()
            .filter(|(_, held)| now < held.until)
            .map(|(key, held)| (*key, held.reading.clone()))
            .collect()
    }
    /// Computes and admits every entry driving a dial, and what online dials
    /// without one get (see `Config::unconfigured`).
    fn tick(&mut self) -> Vec<Outcome> {
        let started = Instant::now();
        let held = self.held(started);
        let samples = self.sample(&held);
        let now = Instant::now();
        let mut outcomes = Vec::with_capacity(self.resolution.dials.len());
        for (uid, index) in self.resolution.dials.clone() {
            let name = self.config.dials[index].name.clone();
            let debug = self.config.dials[index].debug();
            let wanted =
                self.evaluate(uid, index, &held, &samples, started, now);
            let key = format!("dial {name}");
            if !self.online.contains(&uid) {
                self.report.problem(&key, "dial is not online".into());
                outcomes.push(Outcome {
                    uid,
                    name: Some(name),
                    percent: wanted.percent,
                    scale: wanted.scale,
                    color: wanted.color,
                    sources: wanted.sources,
                    status: Status::Offline,
                });
                continue;
            }
            let (generations, failure) = self.deliver(
                uid,
                name.as_str(),
                wanted.screen,
                wanted.percent,
                wanted.color,
                debug,
            );
            let status = self.status(&key, generations, failure, wanted.stale);
            let lost = !self.output.connected();
            outcomes.push(Outcome {
                uid,
                name: Some(name),
                percent: wanted.percent,
                scale: wanted.scale,
                color: wanted.color,
                sources: wanted.sources,
                status,
            });
            if lost {
                return outcomes;
            }
        }
        let unconfigured: Vec<(DialUid, Percent, Rgb)> = self
            .online
            .iter()
            .filter(|uid| !self.resolution.claims(**uid))
            .filter_map(|&uid| {
                self.config
                    .unconfigured(uid)
                    .map(|(percent, color)| (uid, percent, color))
            })
            .collect();
        for (uid, percent, color) in unconfigured {
            // Named as [uids] names it, even without an entry.
            let label = self
                .config
                .mapped(&DialMatch::Uid(uid))
                .map_or_else(|| uid.to_string(), ToString::to_string);
            let (generations, failure) = self.deliver(
                uid,
                &label,
                None,
                Some(percent),
                Some(color),
                false,
            );
            let status = self.status(
                &format!("dial {label}"),
                generations,
                failure,
                None,
            );
            let lost = !self.output.connected();
            outcomes.push(Outcome {
                uid,
                name: None,
                percent: Some(percent),
                scale: None,
                color: Some(color),
                sources: Vec::new(),
                status,
            });
            if lost {
                break;
            }
        }
        outcomes
    }
    /// What entry `index`, driving `uid`, should show: each source's reading
    /// (held, else from `samples`) on its range, taken by its sink when it
    /// moved enough, and from those the needle, backlight and picture.
    fn evaluate(
        &mut self,
        uid: DialUid,
        index: usize,
        held: &BTreeMap<SourceKey, Result<SensorValue, String>>,
        samples: &BTreeMap<Input, Result<SensorValue, String>>,
        started: Instant,
        now: Instant,
    ) -> Wanted {
        let Self {
            config,
            online,
            trackers,
            anchors,
            held: holding,
            taken,
            logged_sources,
            logged_dials,
            report,
            ..
        } = self;
        let binding = &config.dials[index];
        let name = &binding.name;
        let mut values = Vec::with_capacity(binding.sources.len());
        let mut sources = Vec::with_capacity(binding.sources.len());
        let mut errors = Vec::new();
        for (number, source) in (1..).zip(&binding.sources) {
            let key = (uid, number - 1);
            let settings = binding.settings_of(source);
            let reading = match held.get(&key) {
                Some(reading) => reading.clone(),
                None => {
                    let reading =
                        samples.get(&source.input).cloned().unwrap_or_else(
                            || Err(format!("{} was not read", source.input)),
                        );
                    if let Some(poll_interval) = settings.poll_interval {
                        holding.insert(
                            key,
                            Held {
                                input: source.input.clone(),
                                poll_interval,
                                until: started + poll_interval.get(),
                                reading: reading.clone(),
                            },
                        );
                    }
                    reading
                }
            };
            let value = reading.as_ref().ok().copied();
            let mut scale = match source.scale {
                ScaleSetting::Fixed(scale) => Some(scale),
                ScaleSetting::Current => {
                    if !anchors.contains_key(&key)
                        && let Some(anchor) = value.and_then(Scale::around)
                    {
                        anchors.insert(key, anchor);
                    }
                    anchors.get(&key).copied()
                }
            };
            if let (Some(settings), Some(initial)) =
                (source.auto_range_with(config.default_aim), scale)
            {
                let tracker = trackers
                    .entry(key)
                    .or_insert_with(|| Tracker::new(settings, initial, now));
                if let Some(changed) =
                    value.and_then(|value| tracker.observe(value, now))
                {
                    tracing::debug!(dial = %name, source = number, min = %changed.min(), max = %changed.max(), "range adjusted");
                }
                scale = Some(tracker.scale());
            }
            if let Some(value) = value {
                let take = taken.get(&key).is_none_or(|last| {
                    let moved = (value - last.value).abs();
                    moved > 0.0
                        && moved >= settings.threshold(scale)
                        && !(source.sink.is_display()
                            && now < last.at + settings.redraw_interval())
                });
                if take {
                    taken.insert(key, Taken { value, at: now });
                }
            }
            let usable = match (&reading, scale) {
                (Err(message), _) => {
                    errors.push((number, message.clone()));
                    false
                }
                (Ok(value), None) => {
                    errors.push((
                        number,
                        format!(
                            "{} reads {value}, which gives no ±10 % range",
                            source.input
                        ),
                    ));
                    false
                }
                (Ok(_), Some(_)) => true,
            };
            // A mark keeps what its sink took; the needle follows only a source
            // with a usable reading, so an earlier one takes over while it fails.
            let shown = taken
                .get(&key)
                .filter(|_| usable || source.sink.is_display())
                .map(|taken| taken.value);
            if settings.debug() {
                let logged = (reading.clone(), scale, shown);
                if logged_sources.get(&key) != Some(&logged) {
                    tracing::info!(target: DEBUG_LOG, dial = %name, source = number,
                        sink = source.sink.kind(),
                        reading = ?value.map(SensorValue::raw),
                        min = ?scale.map(|scale| scale.min().raw()),
                        max = ?scale.map(|scale| scale.max().raw()),
                        shown = ?shown.map(SensorValue::raw),
                        error = ?reading.as_ref().err(),
                        "source evaluated");
                    logged_sources.insert(key, logged);
                }
            }
            values.push((shown, scale));
            sources.push(SourceOutcome {
                input: source.input.clone(),
                reading,
                shown,
                scale,
            });
        }
        let stale = (!binding.sources.is_empty()
            && errors.len() == binding.sources.len())
        .then(|| {
            errors
                .iter()
                .map(|(_, message)| message.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        });
        // A stalled dial reports its sources' errors as its own.
        for number in 1..=binding.sources.len() {
            let key = format!("dial {name} source {number}");
            match errors.iter().find(|(failed, _)| *failed == number) {
                Some((_, message)) if stale.is_none() => {
                    report.problem(&key, message.clone());
                }
                _ => report.clear(&key),
            }
        }
        let shown = binding.shown(&values);
        let (mut percent, color) =
            binding.evaluate(shown.needle, config.defaults);
        // A stalled needle stays at the last reading that had one.
        if stale.is_some() {
            percent = None;
        }
        let screen = match (&stale, &binding.face) {
            (Some(_), Some(face)) => Some(Screen::StallFace(face.clone())),
            (Some(_), None) => Some(Screen::Stall),
            (None, face)
                if face.is_some()
                    || binding
                        .sources
                        .iter()
                        .any(|source| source.sink.is_display()) =>
            {
                Some(Screen::Picture(Picture {
                    face: face.clone(),
                    layout: face
                        .as_ref()
                        .map_or(config.base_layout(), Face::layout),
                    scale: shown.scale,
                    critical: binding.critical.clone(),
                    marks: shown.marks.clone(),
                }))
            }
            (None, _) => None,
        };
        if binding.debug() {
            let logged = (
                percent,
                shown.scale,
                shown.marks,
                online.contains(&uid),
                stale.clone(),
            );
            if logged_dials.get(&uid) != Some(&logged) {
                tracing::info!(target: DEBUG_LOG, dial = %name,
                    percent = ?logged.0.map(|percent| percent.raw()),
                    min = ?logged.1.map(|scale| scale.min().raw()),
                    max = ?logged.1.map(|scale| scale.max().raw()),
                    marks = ?logged.2,
                    online = logged.3,
                    error = ?logged.4,
                    "dial evaluated");
                logged_dials.insert(uid, logged);
            }
        }
        Wanted {
            screen,
            percent,
            scale: shown.scale,
            color,
            sources,
            stale,
        }
    }
    /// Admits to `uid` what differs from what it last received: the picture
    /// first, so a new range relabels the scale before the needle moves on it,
    /// then the needle and the backlight. Stops at the first failure.
    fn deliver(
        &mut self,
        uid: DialUid,
        label: &str,
        screen: Option<Screen>,
        percent: Option<Percent>,
        color: Option<Rgb>,
        debug: bool,
    ) -> (Vec<DeliveryGeneration>, Option<RpcError>) {
        let sent = self.sent.entry(uid).or_default();
        let mut generations = Vec::new();
        if let Some(screen) =
            screen.filter(|screen| sent.screen.as_ref() != Some(screen))
        {
            match screen
                .render()
                .and_then(|png| self.output.set_image(uid, &png))
            {
                Ok(generation) => {
                    sent.screen = Some(screen);
                    generations.extend(generation);
                    if debug {
                        tracing::info!(target: DEBUG_LOG, dial = %label, "picture update admitted");
                    }
                }
                Err(error) => return (generations, Some(error)),
            }
        }
        if let Some(percent) =
            percent.filter(|percent| sent.value != Some(*percent))
        {
            match self.output.set_value(uid, percent) {
                Ok(generation) => {
                    sent.value = Some(percent);
                    generations.push(generation);
                    if debug {
                        tracing::info!(target: DEBUG_LOG, dial = %label, percent = percent.raw(), generation = %generation, "needle update admitted");
                    }
                }
                Err(error) => {
                    if debug {
                        tracing::info!(target: DEBUG_LOG, dial = %label, percent = percent.raw(), error = %error, "needle update failed");
                    }
                    return (generations, Some(error));
                }
            }
        }
        if let Some(color) = color.filter(|color| sent.color != Some(*color)) {
            match self.output.set_backlight(uid, color) {
                Ok(generation) => {
                    sent.color = Some(color);
                    generations.push(generation);
                }
                Err(error) => return (generations, Some(error)),
            }
        }
        (generations, None)
    }
    /// The dial's status from its delivery and why it stalls, reported under
    /// `key`.
    fn status(
        &mut self,
        key: &str,
        generations: Vec<DeliveryGeneration>,
        failure: Option<RpcError>,
        stale: Option<String>,
    ) -> Status {
        match (failure, stale) {
            (Some(error), _) => {
                self.report.problem(key, format!("update failed: {error}"));
                Status::Failed(error)
            }
            (None, Some(message)) => {
                self.report.problem(key, format!("ERROR: {message}"));
                Status::Stale(message, generations)
            }
            (None, None) => {
                self.report.clear(key);
                if generations.is_empty() {
                    Status::Unchanged
                }
                else {
                    Status::Admitted(generations)
                }
            }
        }
    }
}

pub(crate) fn wait_until(
    deadline: Instant,
    stop: &AtomicBool,
) {
    while !stop.load(Ordering::Acquire) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return;
        }
        thread::sleep(remaining.min(Duration::from_millis(50)));
    }
}

/// Whether `run` provisions the bus in direct mode, where dials that lost their
/// bus address come back only through provisioning. Through a daemon, the
/// daemon provisions and this has no effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provisioning {
    /// Provision while a configured dial is missing (`provision = true`, the
    /// default), and suggest skipping it before the first time.
    Default,
    /// `--no-provision` or `provision = false`: never provision; only the dials
    /// the hub lists are used.
    Skip,
    /// `--with-provision`: provision at startup even with every configured dial
    /// online or `provision = false`, then as by default, without the
    /// suggestion.
    Forced,
}
impl Provisioning {
    /// The command line's choice, else what the config's `provision` says.
    fn chosen(
        cli: Option<Self>,
        config: &Config,
    ) -> Self {
        cli.unwrap_or(if config.provision {
            Self::Default
        }
        else {
            Self::Skip
        })
    }
    /// Logs, before the first default provisioning, how to skip it. It shares
    /// the provisioning progress target, so `--once` shows it too.
    fn suggest_skipping(self) {
        if self == Self::Default {
            tracing::info!(
                target: crate::serial::controller::PROGRESS_LOG,
                "pass -n/--no-provision or set provision = false in the config to skip provisioning and speed up startup; dials the hub does not list then stay offline"
            );
        }
    }
}

/// Streams until `stop` is set. With `once`, performs a single tick, waits for
/// delivery of what it admitted and fails when any bound dial was not updated.
/// `provisioning` is the command line's choice; unset, the config's
/// `provision` decides, as reloaded.
pub fn run(
    path: &Path,
    kind: Option<SourceKind>,
    target: Target,
    timeout: Duration,
    once: bool,
    provisioning: Option<Provisioning>,
    stop: &AtomicBool,
) -> Result<Value, RpcError> {
    let config = Config::load(path)?;
    let source = Source::from_config(&config, kind.unwrap_or(config.source));
    let output = Output::open(target, timeout)?;
    let mut stream = Stream {
        path,
        kind,
        stamp: stamp(path),
        resolution: config.resolve(&BTreeSet::new()),
        config,
        source,
        output,
        sent: BTreeMap::new(),
        online: BTreeSet::new(),
        trackers: BTreeMap::new(),
        anchors: BTreeMap::new(),
        held: BTreeMap::new(),
        taken: BTreeMap::new(),
        logged_sources: BTreeMap::new(),
        logged_dials: BTreeMap::new(),
        report: Reporter::default(),
    };
    let result = if once {
        run_once(&mut stream, timeout, provisioning, stop)
    }
    else {
        run_loop(&mut stream, provisioning, stop)
    };
    let closed = stream.output.close();
    let value = result?;
    closed?;
    Ok(value)
}

fn run_once(
    stream: &mut Stream<'_>,
    timeout: Duration,
    provisioning: Option<Provisioning>,
    stop: &AtomicBool,
) -> Result<Value, RpcError> {
    stream.output.connect()?;
    if stream.output.direct() {
        let provisioning = Provisioning::chosen(provisioning, &stream.config);
        let provision = match provisioning {
            Provisioning::Skip => false,
            Provisioning::Forced => true,
            Provisioning::Default => {
                let online = stream.output.online()?;
                !stream.config.resolve(&online).unmatched.is_empty()
            }
        };
        if provision {
            provisioning.suggest_skipping();
            stream.output.provision(stop)?;
        }
    }
    stream.refresh()?;
    // Which dial a pattern means is not guessed: no dial is updated.
    if !stream.resolution.problems.is_empty() {
        return Err(RpcError::validation(format!(
            "{}: {}",
            stream.path.display(),
            stream.resolution.problems.join("; ")
        )));
    }
    let outcomes = stream.tick();
    let total = outcomes.len();
    let mut bindings = Vec::with_capacity(total);
    let mut failed = 0;
    for Outcome {
        uid,
        name,
        percent,
        scale,
        color,
        sources,
        status,
    } in outcomes
    {
        let (status, error) = match status {
            Status::Unchanged => ("unchanged", None),
            Status::Admitted(generations) => {
                match generations.into_iter().try_for_each(|generation| {
                    stream.output.wait(generation, timeout, stop)
                }) {
                    Ok(()) => ("delivered", None),
                    Err(error) => ("failed", Some(error)),
                }
            }
            Status::Offline => ("offline", None),
            Status::Stale(message, generations) => {
                let error =
                    generations.into_iter().try_for_each(|generation| {
                        stream.output.wait(generation, timeout, stop)
                    });
                (
                    "stale",
                    Some(error.err().unwrap_or_else(|| {
                        RpcError::new("input_unavailable", message)
                    })),
                )
            }
            Status::Failed(error) => ("failed", Some(error)),
        };
        if !matches!(status, "unchanged" | "delivered") {
            failed += 1;
        }
        let sources: Vec<Value> = (1..)
            .zip(sources)
            .map(|(number, source)| {
                json!({"index": number, "input": stream.source.describe(&source.input),
                    "value": source.reading.as_ref().ok(), "error": source.reading.as_ref().err(),
                    "shown": source.shown, "min": source.scale.map(|scale| scale.min()),
                    "max": source.scale.map(|scale| scale.max())})
            })
            .collect();
        bindings.push(json!({"name": name, "uid": uid, "percent": percent, "min": scale.map(|scale| scale.min()), "max": scale.map(|scale| scale.max()), "color": color, "status": status, "error": error, "sources": sources}));
    }
    let result = json!({"source": stream.source.kind(), "bindings": bindings});
    if failed > 0 {
        return Err(RpcError {
            code: "incomplete".into(),
            message: format!("{failed} of {total} dial(s) were not updated"),
            details: Some(result),
        });
    }
    Ok(result)
}

fn run_loop(
    stream: &mut Stream<'_>,
    provisioning: Option<Provisioning>,
    stop: &AtomicBool,
) -> Result<Value, RpcError> {
    let mut backoff = RECONNECT_MIN;
    let mut next_connect = Instant::now();
    let mut next_refresh = Instant::now();
    let mut next_provision = Instant::now();
    let mut provisioned = false;
    let mut next_tick = Instant::now();
    while !stop.load(Ordering::Acquire) {
        stream.reload();
        let now = Instant::now();
        if !stream.output.connected() && now >= next_connect {
            match stream.output.connect() {
                Ok(()) => {
                    stream.report.clear("connection");
                    // A reconnected daemon may have restarted with zeroed dials.
                    stream.sent.clear();
                    stream.online.clear();
                    stream.resolve();
                    backoff = RECONNECT_MIN;
                    next_refresh = now;
                }
                Err(error) => {
                    stream.report.problem("connection", format!("cannot reach the target, retrying in {} s: {error}", backoff.as_secs()));
                    next_connect = now + backoff;
                    backoff = (backoff * 2).min(RECONNECT_MAX);
                }
            }
        }
        if stream.output.connected() {
            let missing = stream.missing();
            let provisioning =
                Provisioning::chosen(provisioning, &stream.config);
            let wanted = match provisioning {
                Provisioning::Skip => false,
                Provisioning::Forced => missing || !provisioned,
                Provisioning::Default => missing,
            };
            if stream.output.direct() && wanted && now >= next_provision {
                if !provisioned {
                    provisioning.suggest_skipping();
                }
                provisioned = true;
                match stream.output.provision(stop) {
                    Ok(()) => stream.report.clear("provision"),
                    // Interrupted: leave at once, closing the output stops it.
                    Err(_) if stop.load(Ordering::Acquire) => break,
                    Err(error) => stream.report.problem(
                        "provision",
                        format!("provisioning failed: {error}"),
                    ),
                }
                next_provision = now + REFRESH;
                next_refresh = now;
            }
            if now >= next_refresh {
                if let Err(error) = stream.refresh() {
                    stream.report.problem(
                        "dial list",
                        format!("dial list refresh failed: {error}"),
                    );
                }
                else {
                    stream.report.clear("dial list");
                }
                next_refresh = now + REFRESH;
            }
            if stream.output.connected() {
                stream.tick();
            }
            if !stream.output.connected() {
                stream.report.problem(
                    "connection",
                    "connection to the target was lost".into(),
                );
                next_connect = Instant::now();
            }
        }
        // Fixed rate on a monotonic clock; skip ticks missed while a slow tick ran.
        let interval = stream.config.interval;
        next_tick += interval;
        let now = Instant::now();
        if next_tick <= now {
            next_tick = now + interval;
        }
        wait_until(next_tick, stop);
    }
    Ok(json!({"stopped": true, "source": stream.source.kind()}))
}
