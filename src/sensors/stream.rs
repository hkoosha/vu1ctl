//! The streaming loop: read every bound input once per tick, compute each dial's
//! range, needle, backlight and face, and deliver only what changed. A dial whose
//! input has no usable reading shows ERROR, its needle left at the last reading
//! that had one. What a dial does not set itself
//! comes from the defaults. Entries naming a UID pattern drive the one online
//! dial it matches (see `Config::resolve`); online dials no entry drives go
//! dark (see `Config::unconfigured_binding`).
use std::collections::{
    BTreeMap,
    BTreeSet,
};
use std::path::Path;
use std::sync::Arc;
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

use super::Source;
use super::binding::{
    CriticalRange,
    DialBinding,
    PollInterval,
    Scale,
    ScaleSetting,
    SensorValue,
};
use super::config::{
    Config,
    Resolution,
    SourceKind,
};
use super::face::{
    self,
    Face,
};
use super::input::Input;
use super::output::Output;
use super::preset::Preset;
use super::range::{
    AutoRange,
    Tracker,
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
    /// The generated face labelled for a scale.
    Face(Face, Scale, Arc<[CriticalRange]>),
    /// The generated face marked ERROR.
    StallFace(Face),
    /// A blank display marked ERROR, for a dial without a generated face. It stays
    /// after the input recovers: there is no image of the dial's own to go back to.
    Stall,
}
impl Screen {
    fn render(&self) -> Result<Vec<u8>, RpcError> {
        match self {
            Self::Face(face, scale, critical) => face.render(*scale, critical),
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

/// A dial's last reading, shown until its `poll_interval` lets its input be
/// read again.
struct Held {
    input: Input,
    poll_interval: PollInterval,
    /// When the input may be read again.
    until: Instant,
    reading: Result<SensorValue, String>,
}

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

/// The dial's auto-range settings with its preset's start margin and ceiling
/// and the configured default aim filled in where it sets none.
fn auto_range(
    binding: &DialBinding,
    config: &Config,
) -> Option<AutoRange> {
    binding.auto_range.map(|settings| {
        settings
            .start_around_or(binding.preset.map(Preset::start_around))
            .ceiling_or(binding.preset.and_then(Preset::ceiling))
            .aim_or(config.default_aim)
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

/// One dial's computed values and delivery outcome in one tick.
struct Outcome {
    uid: DialUid,
    value: Option<SensorValue>,
    scale: Option<Scale>,
    percent: Option<Percent>,
    color: Option<Rgb>,
    status: Status,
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
    /// Automatic ranges, kept while a dial is offline and restarted on config reload.
    trackers: BTreeMap<DialUid, Tracker>,
    /// Current-range scales: the first reading ±10 %, kept while its sensor is unchanged.
    anchors: BTreeMap<DialUid, Scale>,
    /// Readings of dials with a `poll_interval`, by dial.
    held: BTreeMap<DialUid, Held>,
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
    /// received, and automatic ranges carry on where the sensor, its range and the
    /// auto-range settings are unchanged.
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
                self.trackers.retain(|uid, _| {
                    match (
                        driven(&previous, &before, *uid),
                        driven(config, after, *uid),
                    ) {
                        (Some(old), Some(new)) => {
                            old.input == new.input
                                && auto_range(old, &previous)
                                    == auto_range(new, config)
                        }
                        _ => false,
                    }
                });
                self.anchors.retain(|uid, _| {
                    match (
                        driven(&previous, &before, *uid),
                        driven(config, after, *uid),
                    ) {
                        (Some(old), Some(new)) => {
                            old.input == new.input
                                && matches!(
                                    new.input,
                                    Some((_, ScaleSetting::Current))
                                )
                        }
                        _ => false,
                    }
                });
                self.source =
                    Source::from_config(&self.config, self.source_kind());
                self.report.clear("config");
                tracing::info!(path = %self.path.display(), "configuration reloaded");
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
    /// Reads every bound input, except those only dials in `held` read.
    fn sample(
        &mut self,
        held: &BTreeMap<DialUid, Result<SensorValue, String>>,
    ) -> BTreeMap<Input, Result<SensorValue, String>> {
        let config = &self.config;
        let inputs = self
            .resolution
            .dials
            .iter()
            .filter(|(uid, _)| !held.contains_key(uid))
            .filter_map(|&(_, index)| {
                let dial = &config.dials[index];
                dial.input.as_ref().map(|(input, _)| {
                    (input, dial.debug, config.input_timeout(dial))
                })
            });
        super::sample(&mut self.source, inputs)
    }
    /// The readings of dials whose `poll_interval` has not passed since their
    /// input was last read; a changed input or interval reads it again.
    fn held(
        &mut self,
        now: Instant,
    ) -> BTreeMap<DialUid, Result<SensorValue, String>> {
        let (config, resolution) = (&self.config, &self.resolution);
        self.held.retain(|uid, _| {
            driven(config, resolution, *uid)
                .is_some_and(|binding| binding.poll_interval.is_some())
        });
        resolution
            .dials
            .iter()
            .filter_map(|&(uid, index)| {
                let binding = &config.dials[index];
                let (input, _) = binding.input.as_ref()?;
                let held = self.held.get(&uid)?;
                (held.input == *input
                    && Some(held.poll_interval) == binding.poll_interval
                    && now < held.until)
                    .then(|| (uid, held.reading.clone()))
            })
            .collect()
    }
    /// Computes and admits every binding, and what online dials without one
    /// get (see `Config::unconfigured_binding`).
    fn tick(&mut self) -> Vec<Outcome> {
        let started = Instant::now();
        let held = self.held(started);
        let samples = self.sample(&held);
        let now = Instant::now();
        let unconfigured: Vec<DialBinding> = self
            .online
            .iter()
            .filter(|uid| !self.resolution.claims(**uid))
            .filter_map(|uid| self.config.unconfigured_binding(*uid))
            .collect();
        let mut outcomes = Vec::with_capacity(
            self.resolution.dials.len() + unconfigured.len(),
        );
        let driven: Vec<(DialUid, &DialBinding)> = self
            .resolution
            .dials
            .iter()
            .map(|&(uid, index)| (uid, &self.config.dials[index]))
            .chain(unconfigured.iter().map(|binding| {
                let uid =
                    binding.uid.uid().expect("an unconfigured dial has a UID");
                (uid, binding)
            }))
            .collect();
        for (uid, binding) in driven {
            let reading = binding.input.as_ref().map(|(input, _)| {
                if let Some(reading) = held.get(&uid) {
                    return reading.clone();
                }
                let reading = samples
                    .get(input)
                    .cloned()
                    .unwrap_or_else(|| Err(format!("{input} was not read")));
                if let Some(poll_interval) = binding.poll_interval {
                    self.held.insert(
                        uid,
                        Held {
                            input: input.clone(),
                            poll_interval,
                            until: started + poll_interval.get(),
                            reading: reading.clone(),
                        },
                    );
                }
                reading
            });
            let value = reading.clone().and_then(Result::ok);
            let mut scale =
                match binding.input.as_ref().map(|(_, setting)| setting) {
                    Some(ScaleSetting::Current) => {
                        if !self.anchors.contains_key(&uid)
                            && let Some(anchor) = value.and_then(Scale::around)
                        {
                            self.anchors.insert(uid, anchor);
                        }
                        self.anchors.get(&uid).copied()
                    }
                    _ => binding.scale_for(value),
                };
            if let (Some(settings), Some(initial)) =
                (auto_range(binding, &self.config), scale)
            {
                let tracker = self
                    .trackers
                    .entry(uid)
                    .or_insert_with(|| Tracker::new(settings, initial, now));
                if let Some(changed) =
                    value.and_then(|value| tracker.observe(value, now))
                {
                    tracing::debug!(dial = %uid, min = %changed.min(), max = %changed.max(), "range adjusted");
                }
                scale = Some(tracker.scale());
            }
            let (mut percent, color) =
                binding.evaluate_with(scale, value, self.config.defaults);
            let stale = match (reading, scale) {
                (Some(Err(message)), _) => Some(message),
                (Some(Ok(value)), None) => {
                    let (input, _) =
                        binding.input.as_ref().expect("a reading has an input");
                    Some(format!(
                        "{input} reads {value}, which gives no ±10 % range"
                    ))
                }
                _ => None,
            };
            let screen = match (&stale, &binding.face, scale) {
                (Some(_), Some(face), _) => {
                    Some(Screen::StallFace(face.clone()))
                }
                (Some(_), None, _) => Some(Screen::Stall),
                (None, Some(face), Some(scale)) => Some(Screen::Face(
                    face.clone(),
                    scale,
                    binding.critical.clone(),
                )),
                (None, _, _) => None,
            };
            // A stalled needle stays at the last reading that had one.
            if stale.is_some() {
                percent = None;
            }
            if binding.debug {
                tracing::info!(target: super::DEBUG_LOG, dial = %uid,
                    reading = ?value.map(|value| value.raw()),
                    min = ?scale.map(|scale| scale.min().raw()),
                    max = ?scale.map(|scale| scale.max().raw()),
                    percent = ?percent.map(|percent| percent.raw()),
                    cached = held.contains_key(&uid),
                    online = self.online.contains(&uid),
                    error = ?stale,
                    "dial evaluated");
            }
            let key = format!("dial {uid}");
            if !self.online.contains(&uid) {
                self.report.problem(&key, "dial is not online".into());
                outcomes.push(Outcome {
                    uid,
                    value,
                    scale,
                    percent,
                    color,
                    status: Status::Offline,
                });
                continue;
            }
            let sent = self.sent.entry(uid).or_default();
            let mut generations = Vec::new();
            let mut failure = None;
            // The screen first: a new range relabels the scale before the needle moves on it.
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
                    }
                    Err(error) => failure = Some(error),
                }
            }
            if failure.is_none()
                && let Some(percent) =
                    percent.filter(|percent| sent.value != Some(*percent))
            {
                match self.output.set_value(uid, percent) {
                    Ok(generation) => {
                        sent.value = Some(percent);
                        generations.push(generation);
                        if binding.debug {
                            tracing::info!(target: super::DEBUG_LOG, dial = %uid, percent = percent.raw(), generation = %generation, "needle update admitted");
                        }
                    }
                    Err(error) => {
                        if binding.debug {
                            tracing::info!(target: super::DEBUG_LOG, dial = %uid, percent = percent.raw(), error = %error, "needle update failed");
                        }
                        failure = Some(error);
                    }
                }
            }
            if failure.is_none()
                && let Some(color) =
                    color.filter(|color| sent.color != Some(*color))
            {
                match self.output.set_backlight(uid, color) {
                    Ok(generation) => {
                        sent.color = Some(color);
                        generations.push(generation);
                    }
                    Err(error) => failure = Some(error),
                }
            }
            let status = match (failure, stale) {
                (Some(error), _) => {
                    self.report
                        .problem(&key, format!("update failed: {error}"));
                    Status::Failed(error)
                }
                (None, Some(message)) => {
                    self.report.problem(&key, format!("ERROR: {message}"));
                    Status::Stale(message, generations)
                }
                (None, None) => {
                    self.report.clear(&key);
                    if generations.is_empty() {
                        if binding.debug {
                            tracing::debug!(target: super::DEBUG_LOG, dial = %uid, "dial unchanged; no update sent");
                        }
                        Status::Unchanged
                    }
                    else {
                        Status::Admitted(generations)
                    }
                }
            };
            let lost = !self.output.connected();
            outcomes.push(Outcome {
                uid,
                value,
                scale,
                percent,
                color,
                status,
            });
            if lost {
                break;
            }
        }
        outcomes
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
        value,
        scale,
        percent,
        color,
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
        let input = driven(&stream.config, &stream.resolution, uid).and_then(
            |binding| {
                binding
                    .input
                    .as_ref()
                    .map(|(input, _)| stream.source.describe(input))
            },
        );
        bindings.push(json!({"uid": uid, "input": input, "value": value, "min": scale.map(|scale| scale.min()), "max": scale.map(|scale| scale.max()), "percent": percent, "color": color, "status": status, "error": error}));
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
