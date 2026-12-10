//! Hardware sensor readings, network throughput, CPU utilisation, command
//! output and file content streamed to dials.
pub mod binding;
pub mod cli;
pub mod config;
pub mod config_store;
pub mod cpu;
pub mod face;
pub mod input;
pub mod lhm;
pub mod lmsensors;
pub mod matching;
pub mod network;
pub mod output;
pub mod preset;
pub mod range;
pub mod reading;
pub mod smc;
pub mod stream;
pub mod windows;

use std::collections::{
    BTreeMap,
    BTreeSet,
};
use std::thread;
use std::time::{
    Duration,
    Instant,
};

use binding::SensorValue;
use cpu::Load;
use input::{
    Input,
    Trace,
};
use network::Counters;
use preset::{
    Needs,
    Preset,
};
use reading::{
    Reading,
    SensorId,
};

use crate::control::error::CommandError;
use crate::os::{
    HardwareSensors,
    Processes,
    SensorBackend,
};

/// Explicit per-dial diagnostics, enabled independently of RUST_LOG.
pub const DEBUG_LOG: &str = "vu1ctl::sensors::dial_debug";

/// How long a preset whose input was not found waits before looking again.
const RETRY_DETECTION: Duration = Duration::from_secs(30);

/// How long the first read of a counter waits for a second one, so even a
/// single tick (`show`, `run --once`) has a rate.
const PRIME: Duration = Duration::from_millis(250);

/// One reading, or why there is none, per distinct input: the sensors through
/// `source` in one sample (only when some input is a sensor), each command run and
/// each file read once. Presets find their inputs on first use (see
/// `Source::detect`). Each input comes with whether to log diagnostics and how
/// long its command may run; an input several sources share is debugged if any
/// of them asks, and runs for the longest of their timeouts. A debugged input
/// logs one line when its output, jq output or reading changes.
pub fn sample<'a>(
    source: &mut Source,
    inputs: impl IntoIterator<Item = (&'a Input, bool, Duration)>,
) -> BTreeMap<Input, Result<SensorValue, String>> {
    let mut distinct = BTreeMap::<&Input, (bool, Duration)>::new();
    for (input, debug, timeout) in inputs {
        let entry = distinct.entry(input).or_insert((false, timeout));
        entry.0 |= debug;
        entry.1 = entry.1.max(timeout);
    }
    source.detect(distinct.keys().filter_map(|input| match input {
        Input::Detected(preset) => Some(*preset),
        _ => None,
    }));
    // What each input reads: itself, or what its preset found.
    let resolved: Vec<(&Input, Result<&Input, &str>, bool, Duration)> =
        distinct
            .into_iter()
            .map(|(input, (debug, timeout))| {
                let concrete = match input {
                    Input::Detected(preset) => source
                        .detected
                        .get(preset)
                        .expect("detect looked up every preset")
                        .found
                        .as_ref()
                        .map_err(String::as_str),
                    _ => Ok(input),
                };
                (input, concrete, debug, timeout)
            })
            .collect();
    let ids: BTreeSet<SensorId> = resolved
        .iter()
        .filter_map(|(_, concrete, ..)| concrete.ok()?.sensor().cloned())
        .collect();
    let sensors = if ids.is_empty() {
        Ok(BTreeMap::new())
    }
    else {
        backend(&mut source.backend).and_then(|backend| backend.sample(&ids))
    };
    let networks = resolved
        .iter()
        .filter_map(|(_, concrete, ..)| match concrete {
            Ok(Input::Network(network)) => Some(network),
            _ => None,
        })
        .collect();
    let cpu = resolved
        .iter()
        .any(|(_, concrete, ..)| matches!(concrete, Ok(Input::Cpu(_))));
    // Counters read for the first time wait for their second read together.
    let primed = source.counters.prime(&networks) | (cpu && source.cpu.prime());
    if primed {
        thread::sleep(PRIME);
    }
    let rates = source.counters.rates(&networks);
    let load = if cpu {
        Some(source.cpu.percent())
    }
    else {
        source.cpu.forget();
        None
    };
    resolved
        .into_iter()
        .map(|(input, concrete, debug, timeout)| {
            let mut trace = debug.then(Trace::default);
            let reading = match concrete {
                Err(reason) => Err(reason.to_owned()),
                Ok(Input::Sensor(id)) => match &sensors {
                    Ok(values) => match values.get(id) {
                        None => Err(format!("sensor {id} not found")),
                        Some(None) => {
                            Err(format!("sensor {id} is unavailable"))
                        }
                        Some(Some(value)) => Ok(*value),
                    },
                    Err(error) => {
                        Err(format!("sensor source failed: {}", error.message))
                    }
                },
                Ok(Input::External(external)) => {
                    external.read(timeout, trace.as_mut())
                }
                Ok(Input::Network(network)) => rates
                    .get(network)
                    .cloned()
                    .unwrap_or_else(|| Err(format!("{network} was not read"))),
                Ok(Input::Cpu(_)) => load
                    .clone()
                    .expect("the load is read when an input needs it"),
                Ok(Input::Detected(_)) => {
                    unreachable!(
                        "detection finds a sensor, command, interface or CPUs"
                    )
                }
            };
            if let Some(trace) = trace {
                let logged = (trace, reading.clone());
                if source.traced.get(input) != Some(&logged) {
                    let (trace, reading) = &logged;
                    tracing::info!(target: DEBUG_LOG, input = %input,
                        output = trace.output.as_deref(),
                        filter = concrete.ok().and_then(Input::filter),
                        jq = trace.jq.as_deref().map(tracing::field::display),
                        reading = ?reading,
                        "input read");
                    source.traced.insert(input.clone(), logged);
                }
            }
            (input.clone(), reading)
        })
        .collect()
}

/// The selected sensor source, with what presets found and the network and
/// CPU counters read so far.
#[derive(Debug)]
pub struct Source {
    kind: config::SourceKind,
    /// The host's backend, or why it could not be built; the error is
    /// reported by every `list` and `sample`.
    backend: Result<Box<dyn SensorBackend>, CommandError>,
    detected: BTreeMap<Preset, Detection>,
    counters: Counters,
    cpu: Load,
    /// What each debugged input last logged, so it logs again only on change.
    traced: BTreeMap<Input, (Trace, Result<SensorValue, String>)>,
    /// What each preset was last logged to have found, kept by `reload`, so a
    /// find is logged only when it differs.
    reported: BTreeMap<Preset, Input>,
}
/// A preset's input, or why it was not found, and when it was looked up.
#[derive(Debug)]
struct Detection {
    at: Instant,
    found: Result<Input, String>,
}
impl Source {
    /// This host's `kind` backend and network and CPU counters, configured by
    /// `config`; the `sensors` deadline is `Config::command_timeout`.
    pub fn from_config(
        config: &config::Config,
        kind: config::SourceKind,
    ) -> Self {
        let host = crate::os::host();
        Self {
            kind,
            backend: host.backend(kind, config),
            detected: BTreeMap::new(),
            counters: Counters::new(host.net_stats(config)),
            cpu: Load::new(host.cpu_stats()),
            traced: BTreeMap::new(),
            reported: BTreeMap::new(),
        }
    }
    /// The source for a reloaded `config`: built anew, so presets look their
    /// inputs up again, but keeping what they were logged to have found.
    pub fn reload(
        &mut self,
        config: &config::Config,
        kind: config::SourceKind,
    ) {
        let reported = std::mem::take(&mut self.reported);
        *self = Self::from_config(config, kind);
        self.reported = reported;
    }
    pub fn kind(&self) -> config::SourceKind {
        self.kind
    }
    /// Every reading, values included (unavailable values are None). For `list`/`show`/`bind`.
    pub fn list(&mut self) -> Result<Vec<Reading>, CommandError> {
        backend(&mut self.backend)?.list()
    }
    /// Values for the requested ids only. Absent key = id not found; None = unavailable (unreadable, non-finite, or ambiguous because the id occurs more than once).
    pub fn sample(
        &mut self,
        ids: &BTreeSet<SensorId>,
    ) -> Result<BTreeMap<SensorId, Option<SensorValue>>, CommandError> {
        backend(&mut self.backend)?.sample(ids)
    }
    /// What `preset` found when last looked up, if it was.
    pub fn detected(
        &self,
        preset: Preset,
    ) -> Option<Result<&Input, &str>> {
        self.detected
            .get(&preset)
            .map(|detection| detection.found.as_ref().map_err(String::as_str))
    }
    /// `input` for people: for a preset's input, what it found once looked up.
    pub fn describe(
        &self,
        input: &Input,
    ) -> String {
        match input {
            Input::Detected(preset) => match self.detected(*preset) {
                Some(Ok(found)) => {
                    format!("{found} (preset {})", preset.name())
                }
                _ => input.to_string(),
            },
            _ => input.to_string(),
        }
    }
    /// Looks up the input of each preset not looked up yet, or not found for
    /// `RETRY_DETECTION`; the sensors are listed at most once. What is found is
    /// kept: a reading that later fails stalls the dial rather than switching
    /// sensors, until the configuration is reloaded.
    pub fn detect(
        &mut self,
        presets: impl IntoIterator<Item = Preset>,
    ) {
        let now = Instant::now();
        let due: BTreeSet<Preset> = presets
            .into_iter()
            .filter(|preset| {
                self.detected.get(preset).is_none_or(|detection| {
                    detection.found.is_err()
                        && now.duration_since(detection.at) >= RETRY_DETECTION
                })
            })
            .collect();
        let mut readings = None;
        for preset in due {
            let found = match preset.needs() {
                Needs::Readings => readings
                    .get_or_insert_with(|| {
                        backend(&mut self.backend)
                            .and_then(|backend| backend.list())
                            .map_err(|error| {
                                format!(
                                    "sensor source failed: {}",
                                    error.message
                                )
                            })
                    })
                    .as_ref()
                    .map_err(Clone::clone)
                    .and_then(|readings| {
                        preset.detect_sensor(
                            readings,
                            crate::os::host()
                                .find_executable("nvidia-smi")
                                .is_some(),
                        )
                    }),
                Needs::Routes => preset.detect_interface(self.counters.stats()),
                Needs::Cpu => self.cpu.cpus().map(Input::Cpu),
                Needs::Nothing => Err(preset.missing()),
            };
            if let Ok(input) = &found
                && self.reported.get(&preset) != Some(input)
            {
                match self.reported.insert(preset, input.clone()) {
                    Some(was) => {
                        tracing::info!(preset = preset.name(), was = %was, "found {input}");
                    }
                    None => {
                        tracing::info!(preset = preset.name(), "found {input}");
                    }
                }
            }
            self.detected.insert(preset, Detection { at: now, found });
        }
    }
}

/// The backend, or why there is none.
fn backend(
    backend: &mut Result<Box<dyn SensorBackend>, CommandError>
) -> Result<&mut dyn SensorBackend, CommandError> {
    match backend {
        Ok(backend) => Ok(backend.as_mut()),
        Err(error) => Err(error.clone()),
    }
}
