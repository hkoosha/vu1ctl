//! `vu1ctl sensors …` commands.
use std::collections::BTreeMap;
use std::fs;
use std::path::{
    Path,
    PathBuf,
};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use clap::{
    Args,
    Subcommand,
    ValueEnum,
};
use serde_json::{
    Value,
    json,
};

use super::binding::{
    Backlight,
    CommandTimeout,
    DialBinding,
    PollInterval,
    Rule,
    Scale,
    ScaleSetting,
    SensorValue,
};
use super::config::{
    self,
    Config,
    SourceKind,
};
use super::face::{
    Face,
    FaceText,
    Layout,
    LayoutPatch,
    NumberTop,
    Template,
    TextSize,
};
use super::input::{
    External,
    Input,
    Origin,
};
use super::matching::DialMatch;
use super::network::{
    Interface,
    Network,
};
use super::output::Output;
use super::preset::{
    Needs,
    Preset,
};
use super::range::{
    AutoRange,
    Span,
    WindowMillis,
    window_millis,
};
use super::reading::{
    Quantity,
    Reading,
    SensorId,
};
use super::{
    Source,
    config_store,
    stream,
};
use crate::args::{
    ColorNames,
    dial_match,
    parse_color,
    percent,
};
use crate::serial::backlight::Rgb;
use crate::serial::needle::Percent;
use crate::server::rpc::RpcError;
use crate::server::target::Target;

#[derive(Args)]
pub struct SensorsArgs {
    /// Sensor configuration file [default: vu1.toml in the vu1 configuration directory]
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Sensor source for this invocation, overriding the configured `source`
    #[arg(long, value_enum)]
    pub source: Option<SourceKind>,
    #[command(subcommand)]
    pub command: SensorsCommand,
}

/// `vu1ctl run`, short for `vu1ctl sensors run`, with the `sensors` options.
#[derive(Args)]
pub struct RunArgs {
    /// Sensor configuration file [default: vu1.toml in the vu1 configuration directory]
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Sensor source for this invocation, overriding the configured `source`
    #[arg(long, value_enum)]
    pub source: Option<SourceKind>,
    #[command(flatten)]
    pub run: RunOptions,
}
impl From<RunArgs> for SensorsArgs {
    fn from(args: RunArgs) -> Self {
        Self {
            config: args.config,
            source: args.source,
            command: SensorsCommand::Run(args.run),
        }
    }
}

#[derive(Args)]
pub struct RunOptions {
    /// Run one tick, wait for delivery and fail if any bound dial was not updated
    #[arg(long)]
    pub once: bool,
    /// Direct mode: skip provisioning and use only the dials the hub already lists; dials that lost their bus address stay offline. Overrides `provision = true` in the config
    #[arg(short = 'n', long, conflicts_with = "with_provision")]
    pub no_provision: bool,
    /// Direct mode: always provision at startup, even with `provision = false` in the config, and do not suggest --no-provision
    #[arg(long)]
    pub with_provision: bool,
}

#[derive(Subcommand)]
pub enum SensorsCommand {
    /// List sensor readings from the selected source
    List {
        /// Include limits, alarms and other non-measurement subfeatures
        #[arg(long)]
        all: bool,
    },
    /// Bind a dial's needle to a sensor, a command's output or a file's content,
    /// scaled from --min to --max, or without them to ±10 % of the first reading
    ///
    /// A command runs without a shell and a file is read whole, once per tick; their output must be a number Rust can parse, or with --filter JSON that the jq filter reduces to one. Without a usable reading the dial shows ERROR and its needle stays at the last usable reading. Rewrites the config file without its comments.
    Bind {
        /// Dial UID from `vu1ctl dial list`, a UID pattern with `*`, or a:ALIAS; left out with --global
        #[arg(add = crate::completion::UidCompletion::Dial)]
        uid: Option<String>,
        /// Sensor identifier as printed by `vu1ctl sensors list`, e.g. k10temp-pci-00c3/temp1_input; left out with --file or --command
        sensor: Option<String>,
        /// Bind every dial in the configuration
        #[arg(short = 'g', long)]
        global: bool,
        /// File whose content is the reading
        #[arg(long, conflicts_with = "command")]
        file: Option<PathBuf>,
        /// jq filter reducing the command's or file's JSON output to the reading, e.g. .cpu.temp, or . for a bare JSON number
        #[arg(long)]
        filter: Option<String>,
        /// Reading shown as 0 %, a finite number; give with --max, or neither
        #[arg(long, allow_negative_numbers = true, requires = "max", value_parser = parse_reading)]
        min: Option<SensorValue>,
        /// Reading shown as 100 %, a finite number; give with --min, or neither
        #[arg(long, allow_negative_numbers = true, requires = "min", value_parser = parse_reading)]
        max: Option<SensorValue>,
        /// Program and its arguments whose output is the reading; takes every argument after it, so give it last
        #[arg(long, num_args = 1.., allow_hyphen_values = true, value_name = "PROGRAM [ARG]")]
        command: Vec<String>,
    },
    /// Remove a dial's entry
    ///
    /// Rewrites the config file without its comments.
    Unbind {
        #[command(flatten)]
        dials: Dials,
    },
    /// Set how a dial's backlight follows its reading, or that it inherits the default
    ///
    /// Rewrites the config file without its comments.
    Backlight {
        #[command(flatten)]
        dials: Dials,
        #[command(flatten)]
        mode: BacklightMode,
        /// Colour when no rule matches: a name such as red, or R,G,B
        #[arg(long, value_parser = ColorNames(parse_color), requires = "rule")]
        fallback: Option<Rgb>,
    },
    /// Draw a dial's background from a stock face labelled with the active range
    ///
    /// Rewrites the config file without its comments.
    Face {
        #[command(flatten)]
        dials: Dials,
        /// Stop generating the background; the last one stays on the dial
        #[arg(long, conflicts_with_all = ["template", "title", "unit", "danger_zone"])]
        off: bool,
        /// Stock face [default: cpu-temp for k10temp/coretemp/zenpower temperatures, gpu-temp for amdgpu/radeon/nouveau/i915/xe temperatures, fan-speed for fans, otherwise blank; --title or --unit alone means blank]
        #[arg(long, value_enum)]
        template: Option<Template>,
        /// Title drawn in capitals, replacing a stock face's own [default: on blank, the sensor's label; none for commands and files]
        #[arg(long, value_parser = parse_title)]
        title: Option<FaceText>,
        /// Unit drawn in capitals, replacing a stock face's own [default: on blank, from the sensor's quantity, e.g. DEGREES C; none for commands and files]
        #[arg(long, value_parser = parse_unit)]
        unit: Option<FaceText>,
        /// Keep the stock heavy wedge marking the top of the scale (about 82–100 %)
        #[arg(long)]
        danger_zone: bool,
    },
    /// Set where faces draw their parts and how large, for one dial or all
    ///
    /// Without a UID, sets the default every face inherits; with one, values of that dial's own. Only the given values change. Each value is absolute (e.g. 30, 6x9), N+/N- to add to or subtract from the inherited value, or %N/%N- to scale it up or down by N % (sizes: N+/N- step through 5x7, 6x9, 10x14, 12x18; %N picks the size nearest the scaled height). Rewrites the config file without its comments.
    Layout(LayoutArgs),
    /// Let a dial's range follow recent readings
    ///
    /// Refits the range every --window and widens it once a reading stays outside for --settle. A preset that turns auto-range on (cpu-load) supplies what is not given. Rewrites the config file without its comments.
    AutoRange {
        #[command(flatten)]
        dials: Dials,
        /// Keep the bound --min..--max range
        #[arg(long, conflicts_with_all = ["window", "settle", "min_zoom", "start_around", "aim", "ceiling"])]
        off: bool,
        /// How often the range is refit to the readings seen since it last changed, e.g. 30m, 1h, 90s, 1500ms [default: the preset's, else 30m]
        #[arg(long, value_parser = parse_window)]
        window: Option<WindowMillis>,
        /// How long a reading must stay outside the range before the range widens to include it [default: the preset's, else 5s]
        #[arg(long, value_parser = parse_window)]
        settle: Option<WindowMillis>,
        /// Narrowest range (max − min, in the reading's unit) the dial zooms in to, e.g. 0.5 for 0–0.5 Mbit/s; ranges never zoom below 0 when the readings do not, and the numbers on the scale stay whole for ranges at least 4 wide and in hundredths below that, so a range is at least 0.04 wide [default: the preset's, else a tenth of the bound --min..--max span]
        #[arg(long, value_parser = parse_span)]
        min_zoom: Option<Span>,
        /// Start from the first reading ± this margin instead of the bound --min..--max, e.g. 10 for current °C ± 10 [default: the preset's margin (±5 for temperatures, ±4 % CPU load, ±0.5 Mbit/s, ±400 RPM, ±200 for coolant flow); without a preset the bound range]
        #[arg(long, value_parser = parse_span)]
        start_around: Option<Span>,
        /// Needle percentage the current reading lands on after each zoom: 50 centres it, e.g. 20 keeps it near the beginning and 80 near the end. Readings near 0 of a range that cannot go below 0 still rest at the beginning [default: default_auto_range_aim in the file, else 50]
        #[arg(long, value_parser = percent)]
        aim: Option<Percent>,
        /// Highest the readings go, e.g. 100 for a percentage: no range passes it while the readings stay at or below it [default: the preset's (100 for cpu-load), else none]
        #[arg(long, allow_negative_numbers = true, value_parser = parse_reading)]
        ceiling: Option<SensorValue>,
    },
    /// Read a dial's input at most once per interval
    ///
    /// Between reads the dial keeps showing its last reading, e.g. for an input that is slow or costly to read or that changes slowly. Without this the input is read every tick (interval_ms). Rewrites the config file without its comments.
    PollInterval {
        #[command(flatten)]
        dials: Dials,
        /// Least time between two reads, 1s to 24h, e.g. 2m, 90s, 1h, 1500ms
        #[arg(long, required_unless_present = "off", value_parser = parse_poll_interval)]
        every: Option<PollInterval>,
        /// Read the input every tick again
        #[arg(long, conflicts_with = "every")]
        off: bool,
    },
    /// Write a dial's generated background to a PNG file, without touching the dial
    Preview {
        #[command(flatten)]
        dials: Dials,
        /// PNG file to write; with --global, one per dial named FILE-UID.png
        #[arg(long)]
        output: PathBuf,
    },
    /// Give the online dials presets in order: dials with an entry in the config file in file order, then the others in bus order (dial 0, dial 1, …)
    ///
    /// Each item is a preset name; PRESET=SENSOR reads that sensor instead (fan-speed and temperature need one, and so does any preset that finds several); net-in=IFACE and net-out=IFACE read that interface; - leaves its dial as it is. Dials without an entry get one at the end of the file, in that order; move `[[dial]]` entries in the file to reorder the dials. Every preset must find its input on this machine, or nothing is saved and the error names each dial that failed. Entries of the other dials are kept. Lists the dials through -t/-a, and rewrites the config file without its comments; a running `sensors run` applies it within a tick.
    Init {
        /// Comma- or space-separated, e.g. cpu-temp,gpu-temp,fan-speed=nct6687-isa-0a20/fan3_input,net-out
        #[arg(required = true, value_delimiter = ',', value_parser = parse_slot, value_name = "PRESET[=SENSOR|IFACE]")]
        presets: Vec<Slot>,
        /// Draw the stock faces with their icon for cpu-temp, gpu-temp, pump-speed and fan-speed, instead of blank faces with text
        #[arg(long)]
        icons: bool,
    },
    /// Give a dial a preset: its input, range, face and backlight in one go
    ///
    /// The preset finds its sensor or network interface on this machine where that can be done reliably (`vu1ctl sensors presets` shows what each finds); --sensor or --interface names one instead, and fan-speed and temperature need --sensor. `bind`, `backlight`, `face` and `auto-range` then override single settings, which the file keeps next to `preset`. Keeps the dial's auto-range and own face layout values and replaces the rest. Rewrites the config file without its comments.
    Preset {
        /// Dial UID from `vu1ctl dial list`, a UID pattern with `*` matching one online dial, or a:ALIAS from [aliases]
        #[arg(value_parser = dial_match, add = crate::completion::UidCompletion::Dial)]
        uid: DialMatch,
        #[arg(value_enum)]
        preset: Preset,
        /// Sensor identifier to read instead of the one the preset finds, as printed by `vu1ctl sensors list`
        #[arg(long, conflicts_with = "interface")]
        sensor: Option<String>,
        /// Network interface of net-in or net-out, e.g. wlan0, instead of the default route's; `*` matches any run of characters, e.g. 'enp*'
        #[arg(long)]
        interface: Option<String>,
        /// With an --interface pattern: add up the interfaces it matches (true, the default), or refuse more than one (false)
        #[arg(long, value_name = "BOOL", requires = "interface")]
        sum_interfaces: Option<bool>,
        /// Draw the stock face with its icon for cpu-temp, gpu-temp, pump-speed and fan-speed, instead of a blank face with text
        #[arg(long)]
        icons: bool,
    },
    /// List the presets, what each sets, and the input each finds on this machine
    Presets,
    /// Show every binding's reading, percent and colour, without touching dials
    Show,
    /// Stream readings to the dials until interrupted
    Run(RunOptions),
}

#[derive(Args)]
#[group(required = true, multiple = false)]
pub struct BacklightMode {
    /// Use `default_backlight`, as an entry without a `backlight` key does
    #[arg(long)]
    inherit: bool,
    /// Never touch the backlight, even when a default is set
    #[arg(long)]
    none: bool,
    /// Constant colour: a name such as green, or R,G,B (0–255 each)
    #[arg(long, value_parser = ColorNames(parse_color))]
    fixed: Option<Rgb>,
    /// Colour up to a dial percentage as UP_TO=COLOR, e.g. 60=green or 60=0,255,0; repeat in ascending order
    #[arg(long, value_parser = parse_rule)]
    rule: Vec<Rule>,
}

/// One configured dial by UID, pattern or alias, or with --global every dial
/// the command applies to.
#[derive(Args, Clone)]
pub struct Dials {
    /// Dial UID from `vu1ctl dial list`, a UID pattern with `*`, or a:ALIAS from [aliases]
    #[arg(required_unless_present = "global", conflicts_with = "global", value_parser = dial_match, add = crate::completion::UidCompletion::Dial)]
    uid: Option<DialMatch>,
    /// Apply to every dial in the configuration (face, auto-range, poll-interval: those with a bound input; preview: those with a face)
    #[arg(short = 'g', long)]
    global: bool,
}
impl Dials {
    /// The given dial as its entry names it, or with --global every
    /// configured entry that `applies`.
    fn select(
        &self,
        config: &Config,
        applies: impl Fn(&DialBinding) -> bool,
        what: &str,
    ) -> Result<Vec<DialMatch>, RpcError> {
        if let Some(uid) = &self.uid {
            return Ok(vec![config.key(uid.clone())]);
        }
        let uids: Vec<_> = config
            .dials
            .iter()
            .filter(|dial| applies(dial))
            .map(|dial| dial.uid.clone())
            .collect();
        if uids.is_empty() {
            return Err(RpcError::validation(format!(
                "--global found no {what} in the configuration"
            )));
        }
        Ok(uids)
    }
}

#[derive(Args)]
pub struct LayoutArgs {
    /// Dial whose own values to set; without it, the default every face inherits
    #[arg(conflicts_with = "global", value_parser = dial_match, add = crate::completion::UidCompletion::Dial)]
    uid: Option<DialMatch>,
    /// Set the default every face inherits, the same as giving no UID
    #[arg(short = 'g', long)]
    global: bool,
    /// Forget the values set at this level first, so they are inherited again
    #[arg(long)]
    reset: bool,
    #[command(flatten)]
    values: LayoutPatch,
}

/// `FILE-DIAL.ext` beside `path`, for commands writing one file per dial; a
/// pattern's `*` becomes `_` and an alias's `:` `-`.
pub fn per_dial_path(
    path: &Path,
    uid: &DialMatch,
) -> PathBuf {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let dial = uid.to_string().replace('*', "_").replace(':', "-");
    path.with_file_name(match path.extension() {
        Some(extension) => {
            format!("{stem}-{dial}.{}", extension.to_string_lossy())
        }
        None => format!("{stem}-{dial}"),
    })
}

/// Replaces each selected entry's binding by `change` and saves once. With
/// `global`, an error names its dial and nothing is saved.
fn edit_each(
    path: &Path,
    config: &mut Config,
    global: bool,
    uids: Vec<DialMatch>,
    change: impl Fn(&Config, DialMatch) -> Result<DialBinding, RpcError>,
) -> Result<Value, RpcError> {
    let mut saved = Vec::with_capacity(uids.len());
    for uid in uids {
        let binding = change(config, uid.clone()).map_err(|error| {
            if global {
                RpcError {
                    message: format!("dial {uid}: {}", error.message),
                    ..error
                }
            }
            else {
                error
            }
        })?;
        saved.push(describe(&binding));
        config.set_binding(binding);
    }
    config_store::save(path, config)?;
    Ok(if global {
        json!({"config": path, "bindings": saved})
    }
    else {
        json!({"config": path, "binding": saved.pop()})
    })
}

fn parse_rule(text: &str) -> Result<Rule, String> {
    let (up_to, color) = text.split_once('=').ok_or("expected UP_TO=COLOR")?;
    Ok(Rule {
        up_to: percent(up_to)?,
        color: parse_color(color)?,
    })
}
fn parse_reading(text: &str) -> Result<SensorValue, String> {
    text.trim().parse().map_err(|_| {
        format!(
            "`{text}` is not a reading: give a finite number, e.g. 30 or -5.5"
        )
    })
}
/// `auto-range` without `--window`, `--settle` or a preset's.
const DEFAULT_WINDOW: WindowMillis = window_millis!(30 * 60 * 1000);
const DEFAULT_SETTLE: WindowMillis = window_millis!(5_000);
fn parse_span(text: &str) -> Result<Span, String> {
    text.trim().parse().map_err(|_| {
        format!("`{text}` is not a width: give a positive number, e.g. 10")
    })
}
fn parse_title(text: &str) -> Result<FaceText, String> {
    FaceText::parse("title", text).map_err(|error| error.message)
}
fn parse_unit(text: &str) -> Result<FaceText, String> {
    FaceText::parse("unit", text).map_err(|error| error.message)
}

/// One item of `init`: a dial's preset, with a sensor or interface of its own,
/// or a dial to leave as it is.
#[derive(Clone, Debug)]
pub enum Slot {
    Keep,
    Preset(Preset, Option<String>),
}
fn parse_slot(text: &str) -> Result<Slot, String> {
    let text = text.trim();
    if text == "-" {
        return Ok(Slot::Keep);
    }
    let (name, choice) = match text.split_once('=') {
        Some((name, choice)) if !choice.trim().is_empty() => {
            (name.trim(), Some(choice.trim().to_owned()))
        }
        Some(_) => {
            return Err(format!(
                "`{text}` names no sensor or interface after ="
            ));
        }
        None => (text, None),
    };
    let preset = Preset::from_str(name, true).map_err(|_| {
        format!(
            "`{name}` is not a preset; use one of {}, or - to leave a dial as it is",
            Preset::value_variants()
                .iter()
                .map(|preset| preset.name())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    Ok(Slot::Preset(preset, choice))
}

/// Interface `name` of a net-in or net-out dial, a pattern with `*` whose
/// interfaces are added up with `sum`.
fn interface_input(
    preset: Preset,
    name: &str,
    sum: bool,
) -> Result<Input, RpcError> {
    let direction = preset.direction().ok_or_else(|| {
        RpcError::validation("an interface needs preset net-in or net-out")
    })?;
    let interface = Interface::try_from_str(name).map_err(|_| {
        RpcError::validation(format!(
            "{name:?} is not a network interface name"
        ))
    })?;
    Ok(Input::Network(Network {
        interface,
        direction,
        sum,
    }))
}

/// Dial `uid` with `preset`'s settings, reading `input`, with the stock face
/// and its icon when asked and the preset has one; keeps the dial's
/// auto-range and own face layout values.
fn preset_binding(
    config: &Config,
    uid: DialMatch,
    preset: Preset,
    input: Input,
    icons: bool,
) -> Result<DialBinding, RpcError> {
    let existing = config.entry(&uid);
    let timeout = existing
        .and_then(|binding| binding.timeout)
        .filter(|_| input.may_run_command());
    let (template, title, unit) = icons
        .then(|| preset.icon_face())
        .flatten()
        .unwrap_or_else(|| preset.face());
    let face = Face::new(template, title, unit)?.with_layout(
        config.base_layout(),
        existing
            .and_then(|binding| binding.face.as_ref())
            .map_or_else(LayoutPatch::default, Face::overrides),
    )?;
    DialBinding::new(
        uid,
        Some((input, ScaleSetting::Fixed(preset.scale()))),
        Backlight::Inherit,
    )?
    .with_debug(existing.is_some_and(|binding| binding.debug))
    .with_critical(
        existing
            .map(|binding| binding.critical.clone())
            .unwrap_or_default(),
    )
    .with_preset(Some(preset))?
    .with_face(Some(face))?
    .with_auto_range(
        existing
            .and_then(|binding| binding.auto_range)
            .or(preset.auto_range()),
    )?
    .with_poll_interval(existing.and_then(|binding| binding.poll_interval))?
    .with_timeout(timeout)
}

/// Executes a sensors command; only `run` and `init` resolve and contact a target.
pub fn execute(
    args: SensorsArgs,
    target: impl FnOnce() -> Result<Target, RpcError>,
    timeout: Duration,
    stop: &AtomicBool,
) -> Result<Value, RpcError> {
    if let Some(kind) = args.source {
        config::offered(kind).map_err(RpcError::validation)?;
    }
    let path = match args.config {
        Some(path) => path,
        None => config::default_path()?,
    };
    match args.command {
        SensorsCommand::List { all } => {
            let config = Config::load_or_default(&path)?;
            let kind = args.source.unwrap_or(config.source);
            let readings: Vec<_> = Source::from_config(&config, kind)
                .list()?
                .into_iter()
                .filter(|reading| all || reading.measurement)
                .collect();
            Ok(json!({"source": kind, "readings": readings}))
        }
        SensorsCommand::Bind {
            uid,
            sensor,
            global,
            file,
            filter,
            min,
            max,
            command,
        } => {
            // Two optional positionals: with --global the first one is the sensor.
            let (uid, sensor) = match (global, uid, sensor) {
                (true, Some(_), Some(_)) => {
                    return Err(RpcError::validation("--global takes no UID"));
                }
                (true, first, second) => (None, first.or(second)),
                (false, Some(uid), sensor) => (
                    Some(dial_match(&uid).map_err(RpcError::validation)?),
                    sensor,
                ),
                (false, None, _) => {
                    return Err(RpcError::validation(
                        "give a dial UID, or --global",
                    ));
                }
            };
            let dials = Dials { uid, global };
            let sensor =
                sensor.map(|text| text.parse::<SensorId>()).transpose()?;
            let mut config = Config::load_or_default(&path)?;
            let input = match (sensor, file, command.is_empty()) {
                (Some(sensor), None, true) => {
                    if filter.is_some() {
                        return Err(RpcError::validation(
                            "--filter needs --file or --command",
                        ));
                    }
                    check_reported(
                        &config,
                        args.source.unwrap_or(config.source),
                        &sensor,
                    )?;
                    Input::Sensor(sensor)
                }
                (None, Some(file), true) => {
                    Input::External(External::file(file, filter)?)
                }
                (None, None, false) => {
                    Input::External(External::command(command, filter)?)
                }
                _ => {
                    return Err(RpcError::validation(
                        "give one of SENSOR, --file and --command",
                    ));
                }
            };
            let setting = match (min, max) {
                (Some(min), Some(max)) => {
                    Some(ScaleSetting::Fixed(Scale::new(min, max)?))
                }
                (None, None) => None,
                _ => {
                    return Err(RpcError::validation(
                        "--min and --max must be given together",
                    ));
                }
            };
            let uids = dials.select(&config, |_| true, "dials")?;
            edit_each(&path, &mut config, dials.global, uids, |config, uid| {
                let existing = config.entry(&uid);
                let preset = existing.and_then(|binding| binding.preset);
                // A preset dial keeps its range unless --min and --max are given.
                let kept = existing
                    .filter(|_| preset.is_some())
                    .and_then(|binding| binding.input.as_ref())
                    .map(|(_, setting)| *setting);
                DialBinding::new(
                    uid,
                    Some((
                        input.clone(),
                        setting.or(kept).unwrap_or(ScaleSetting::Current),
                    )),
                    existing.map_or(Backlight::Inherit, |binding| {
                        binding.backlight.clone()
                    }),
                )?
                .with_debug(existing.is_some_and(|binding| binding.debug))
                .with_critical(
                    existing
                        .map(|binding| binding.critical.clone())
                        .unwrap_or_default(),
                )
                .with_preset(preset)?
                .with_face(existing.and_then(|binding| binding.face.clone()))?
                .with_auto_range(
                    existing.and_then(|binding| binding.auto_range),
                )?
                .with_poll_interval(
                    existing.and_then(|binding| binding.poll_interval),
                )?
                // A command's timeout means nothing to another kind of input.
                .with_timeout(
                    existing
                        .and_then(|binding| binding.timeout)
                        .filter(|_| input.may_run_command()),
                )
            })
        }
        SensorsCommand::Unbind { dials } => {
            let mut config = Config::load_or_default(&path)?;
            let uids = dials.select(&config, |_| true, "dials")?;
            for uid in &uids {
                if !config.remove(uid) {
                    return Err(RpcError::validation(format!(
                        "dial {uid} has no entry in {}",
                        path.display()
                    )));
                }
            }
            config_store::save(&path, &config)?;
            Ok(if dials.global {
                json!({"config": path, "removed": uids})
            }
            else {
                json!({"config": path, "removed": uids[0]})
            })
        }
        SensorsCommand::Backlight {
            dials,
            mode,
            fallback,
        } => {
            let mut config = Config::load_or_default(&path)?;
            let backlight = if mode.inherit {
                Backlight::Inherit
            }
            else if mode.none {
                Backlight::None
            }
            else if let Some(color) = mode.fixed {
                Backlight::Fixed(color)
            }
            else {
                Backlight::rules(mode.rule, fallback)?
            };
            let uids = dials.select(&config, |_| true, "dials")?;
            edit_each(&path, &mut config, dials.global, uids, |config, uid| {
                let existing = config.entry(&uid);
                DialBinding::new(
                    uid,
                    existing.and_then(|binding| binding.input.clone()),
                    backlight.clone(),
                )?
                .with_debug(existing.is_some_and(|binding| binding.debug))
                .with_critical(
                    existing
                        .map(|binding| binding.critical.clone())
                        .unwrap_or_default(),
                )
                .with_preset(existing.and_then(|binding| binding.preset))?
                .with_face(existing.and_then(|binding| binding.face.clone()))?
                .with_auto_range(
                    existing.and_then(|binding| binding.auto_range),
                )?
                .with_poll_interval(
                    existing.and_then(|binding| binding.poll_interval),
                )?
                .with_timeout(existing.and_then(|binding| binding.timeout))?
                .with_value(existing.and_then(|binding| binding.value))
            })
        }
        SensorsCommand::Face {
            dials,
            off,
            template,
            title,
            unit,
            danger_zone,
        } => {
            let mut config = Config::load_or_default(&path)?;
            let uids = dials.select(
                &config,
                |dial| dial.input.is_some(),
                "dial with a bound input",
            )?;
            // The sensors are consulted only for what was not given, and only
            // when some selected dial reads a sensor.
            let reads_sensor = uids.iter().any(|uid| {
                config
                    .entry(uid)
                    .and_then(|binding| binding.input.as_ref())
                    .is_some_and(|(input, _)| input.sensor().is_some())
            });
            let readings = if !off
                && reads_sensor
                && matches!(template, None | Some(Template::Blank))
                && (title.is_none() || unit.is_none())
            {
                Some(
                    Source::from_config(
                        &config,
                        args.source.unwrap_or(config.source),
                    )
                    .list()?,
                )
            }
            else {
                None
            };
            edit_each(&path, &mut config, dials.global, uids, |config, uid| {
                let binding = bound(config, &uid)?;
                let face = if off {
                    None
                }
                else {
                    let (input, _) =
                        binding.input.as_ref().ok_or_else(|| {
                            RpcError::validation(format!(
                                "dial {uid} has no bound input"
                            ))
                        })?;
                    // Commands and files have no label or quantity to default from.
                    let reading = match (input.sensor(), readings.as_ref()) {
                        (Some(id), Some(readings)) => Some(readings.iter().find(|reading| &reading.id == id)
                            .ok_or_else(|| RpcError::validation(format!("sensor {id} is not reported now; pass --template, or --title and --unit")))?),
                        _ => None,
                    };
                    let template = template.unwrap_or_else(|| {
                        match (&title, &unit, reading) {
                            (None, None, Some(reading)) => {
                                stock_template(reading)
                            }
                            _ => Template::Blank,
                        }
                    });
                    let face = if template == Template::Blank {
                        let title = match (&title, reading) {
                            (Some(title), _) => title.clone(),
                            (None, Some(reading)) => FaceText::parse(
                                "title",
                                reading.label.as_str(),
                            )?,
                            (None, None) => FaceText::default(),
                        };
                        let unit = match (&unit, reading) {
                            (Some(unit), _) => unit.clone(),
                            (None, Some(reading)) => FaceText::parse(
                                "unit",
                                stock_unit(reading.quantity),
                            )?,
                            (None, None) => FaceText::default(),
                        };
                        Face::new(template, title, unit)?
                    }
                    else {
                        Face::new(
                            template,
                            title.clone().unwrap_or_default(),
                            unit.clone().unwrap_or_default(),
                        )?
                    };
                    // A new face keeps the dial's own layout values.
                    Some(
                        face.with_danger_zone(danger_zone).with_layout(
                            config.base_layout(),
                            binding.face.as_ref().map_or_else(
                                LayoutPatch::default,
                                Face::overrides,
                            ),
                        )?,
                    )
                };
                binding.with_face(face)
            })
        }
        SensorsCommand::Layout(LayoutArgs {
            uid: Some(uid),
            reset,
            values,
            ..
        }) => {
            let mut config = Config::load_or_default(&path)?;
            let uid = config.key(uid);
            let binding = bound(&config, &uid)?;
            let face = binding.face.clone().ok_or_else(|| RpcError::validation(format!("dial {uid} has no generated face; enable it with `vu1ctl sensors face {uid}`")))?;
            let overrides = if reset {
                LayoutPatch::default()
            }
            else {
                face.overrides()
            }
            .merge(values);
            let binding = binding.with_face(Some(
                face.with_layout(config.base_layout(), overrides)?,
            ))?;
            let saved = describe(&binding);
            config.set_binding(binding);
            config_store::save(&path, &config)?;
            Ok(json!({"config": path, "binding": saved}))
        }
        SensorsCommand::Layout(LayoutArgs {
            uid: None,
            reset,
            values,
            ..
        }) => {
            let mut config = Config::load_or_default(&path)?;
            config.set_face_layout(
                if reset {
                    LayoutPatch::default()
                }
                else {
                    config.face_layout()
                }
                .merge(values),
            )?;
            config_store::save(&path, &config)?;
            Ok(
                json!({"config": path, "face_layout": describe_layout(config.base_layout()), "set": config.face_layout()}),
            )
        }
        SensorsCommand::AutoRange {
            dials,
            off,
            window,
            settle,
            min_zoom,
            start_around,
            aim,
            ceiling,
        } => {
            let mut config = Config::load_or_default(&path)?;
            let uids = dials.select(
                &config,
                |dial| dial.input.is_some(),
                "dial with a bound input",
            )?;
            let given = |config: &Config, uid: &DialMatch| {
                config
                    .entry(uid)
                    .and_then(|binding| binding.preset)
                    .and_then(Preset::auto_range)
            };
            // Without a preset's, the default min_zoom is a tenth of the dial's
            // span; a ±10 % range only has one once the input has been read.
            let samples = if !off
                && min_zoom.is_none()
                && uids.iter().any(|uid| given(&config, uid).is_none())
            {
                bound_samples(
                    &config,
                    &mut Source::from_config(
                        &config,
                        args.source.unwrap_or(config.source),
                    ),
                    true,
                )
            }
            else {
                BTreeMap::new()
            };
            edit_each(&path, &mut config, dials.global, uids, |config, uid| {
                let binding = bound(config, &uid)?;
                let given = given(config, &uid);
                let auto_range = if off {
                    None
                }
                else {
                    let min_zoom = match min_zoom
                        .or(given.map(|given| given.min_zoom()))
                    {
                        Some(min_zoom) => min_zoom,
                        None => {
                            let scale = current_scale(&binding, &samples)
                                .map_err(|reason| {
                                    RpcError::validation(format!(
                                        "dial {uid}: no range to size min_zoom from ({reason}); pass --min-zoom"
                                    ))
                                })?;
                            let span = (scale.max() - scale.min()).abs();
                            Span::try_make(span / 10.0).map_err(|_| {
                                RpcError::validation(
                                    "auto-range min_zoom must be a positive number",
                                )
                            })?
                        }
                    };
                    Some(
                        AutoRange::new(
                            window
                                .or(given.map(|given| given.window()))
                                .unwrap_or(DEFAULT_WINDOW),
                            settle
                                .or(given.map(|given| given.settle()))
                                .unwrap_or(DEFAULT_SETTLE),
                            min_zoom,
                        )?
                        .with_start_around(start_around)
                        .with_aim(aim)
                        .with_ceiling(ceiling),
                    )
                };
                binding.with_auto_range(auto_range)
            })
        }
        SensorsCommand::PollInterval {
            dials,
            every,
            off: _,
        } => {
            let mut config = Config::load_or_default(&path)?;
            let uids = dials.select(
                &config,
                |dial| dial.input.is_some(),
                "dial with a bound input",
            )?;
            edit_each(&path, &mut config, dials.global, uids, |config, uid| {
                bound(config, &uid)?.with_poll_interval(every)
            })
        }
        SensorsCommand::Preview { dials, output } => {
            let config = Config::load(&path)?;
            let kind = args.source.unwrap_or(config.source);
            let samples = bound_samples(
                &config,
                &mut Source::from_config(&config, kind),
                true,
            );
            let uids = dials.select(
                &config,
                |dial| dial.face.is_some() && dial.input.is_some(),
                "dial with a generated face",
            )?;
            let mut written = Vec::with_capacity(uids.len());
            for uid in uids {
                let binding = bound(&config, &uid)?;
                let face = binding.face.as_ref()
                    .ok_or_else(|| RpcError::validation(format!("dial {uid} has no generated face; enable it with `vu1ctl sensors face {uid}`")))?;
                let scale =
                    current_scale(&binding, &samples).map_err(|reason| {
                        RpcError::validation(format!(
                            "dial {uid}: no range to label: {reason}"
                        ))
                    })?;
                let png = face.render(scale, &binding.critical)?;
                let file = if dials.global {
                    per_dial_path(&output, &uid)
                }
                else {
                    output.clone()
                };
                fs::write(&file, &png).map_err(|error| {
                    RpcError::new(
                        "storage",
                        format!("{}: {error}", file.display()),
                    )
                })?;
                written.push(json!({"uid": uid, "output": file, "bytes": png.len(), "min": scale.min(), "max": scale.max()}));
            }
            Ok(if dials.global {
                json!({"outputs": written})
            }
            else {
                written.pop().unwrap_or_default()
            })
        }
        SensorsCommand::Show => {
            let config = Config::load(&path)?;
            let kind = args.source.unwrap_or(config.source);
            let mut source = Source::from_config(&config, kind);
            let samples = bound_samples(&config, &mut source, false);
            let bindings: Vec<_> = config
                .dials
                .iter()
                .map(|binding| {
                    let reading = binding
                        .input
                        .as_ref()
                        .map(|(input, _)| reading_of(&samples, input));
                    let value = reading.clone().and_then(Result::ok);
                    let scale = binding.scale_for(value);
                    let (percent, color) =
                        binding.evaluate_with(scale, value, config.defaults);
                    let mut entry = describe(binding);
                    let input = binding
                        .input
                        .as_ref()
                        .map(|(input, _)| source.describe(input));
                    if let Some(object) = entry.as_object_mut() {
                        object.insert("input".into(), json!(input));
                        object.insert("value".into(), json!(value));
                        object.insert(
                            "error".into(),
                            json!(reading.and_then(Result::err)),
                        );
                        object.insert(
                            "min".into(),
                            json!(scale.map(|scale| scale.min())),
                        );
                        object.insert(
                            "max".into(),
                            json!(scale.map(|scale| scale.max())),
                        );
                        object.insert("percent".into(), json!(percent));
                        object.insert("color".into(), json!(color));
                    }
                    entry
                })
                .collect();
            Ok(
                json!({"source": kind, "config": path, "defaults": {"backlight": config.defaults.backlight, "value": config.defaults.value, "auto_range_aim": config.default_aim}, "unconfigured": config.unconfigured.name(), "bindings": bindings}),
            )
        }
        SensorsCommand::Preset {
            uid,
            preset,
            sensor,
            interface,
            sum_interfaces,
            icons,
        } => {
            let mut config = Config::load_or_default(&path)?;
            let kind = args.source.unwrap_or(config.source);
            let input = match (sensor, interface) {
                (Some(sensor), None) => {
                    let sensor = sensor.parse::<SensorId>()?;
                    check_reported(&config, kind, &sensor)?;
                    Input::Sensor(sensor)
                }
                (None, Some(name)) => interface_input(
                    preset,
                    &name,
                    sum_interfaces.unwrap_or(true),
                )?,
                (None, None) => preset
                    .input()
                    .ok_or_else(|| RpcError::validation(preset.missing()))?,
                (Some(_), Some(_)) => {
                    return Err(RpcError::validation(
                        "give --sensor or --interface, not both",
                    ));
                }
            };
            let uid = config.key(uid);
            let binding = preset_binding(&config, uid, preset, input, icons)?;
            // What the preset finds here, for the record; another machine may differ.
            let mut source = Source::from_config(&config, kind);
            let (input, _) =
                binding.input.as_ref().expect("a preset dial has an input");
            if let Input::Detected(preset) = input {
                source.detect([*preset]);
            }
            let mut saved = describe(&binding);
            if let Some(object) = saved.as_object_mut() {
                object.insert("input".into(), json!(source.describe(input)));
            }
            config.set_binding(binding);
            config_store::save(&path, &config)?;
            Ok(json!({"config": path, "binding": saved}))
        }
        SensorsCommand::Presets => {
            let config = Config::load_or_default(&path)?;
            let kind = args.source.unwrap_or(config.source);
            let mut source = Source::from_config(&config, kind);
            let presets = Preset::value_variants();
            source.detect(
                presets
                    .iter()
                    .copied()
                    .filter(|preset| preset.needs() != Needs::Nothing),
            );
            let described: Vec<_> = presets
                .iter()
                .map(|preset| {
                    let (template, title, unit) = preset.face();
                    let scale = preset.scale();
                    let (found, error) = match source.detected(*preset) {
                        Some(Ok(input)) => (Some(input.to_string()), None),
                        Some(Err(error)) => (None, Some(error.to_owned())),
                        None => (None, Some(preset.missing())),
                    };
                    json!({"name": preset.name(), "reads": preset.what(), "min": scale.min(), "max": scale.max(),
                        "face": {"template": template.name(), "title": title, "unit": unit},
                        "start_around": preset.start_around(), "found": found, "error": error})
                })
                .collect();
            Ok(json!({"source": kind, "presets": described}))
        }
        SensorsCommand::Init {
            presets: slots,
            icons,
        } => {
            let mut config = Config::load_or_default(&path)?;
            let kind = args.source.unwrap_or(config.source);
            let mut output = Output::open(target()?, timeout)?;
            let listed = output.connect().and_then(|()| output.listed());
            let closed = output.close();
            let mut listed = listed?;
            closed?;
            // Dials with an entry first, in file order; the rest follow in bus order.
            let resolution =
                config.resolve(&listed.iter().map(|&(_, uid)| uid).collect());
            listed.sort_by_key(|&(index, uid)| {
                let order = resolution.order(uid);
                (order.is_none(), order, index)
            });
            if slots.len() > listed.len() {
                return Err(RpcError::validation(format!(
                    "{} presets for {} online dial(s); `vu1ctl dial list` shows them",
                    slots.len(),
                    listed.len()
                )));
            }
            let mut source = Source::from_config(&config, kind);
            source.detect(slots.iter().filter_map(|slot| match slot {
                Slot::Preset(preset, None) => Some(*preset),
                _ => None,
            }));
            let names_sensor = slots.iter().any(|slot| {
                matches!(slot, Slot::Preset(preset, Some(_)) if preset.direction().is_none())
            });
            let readings = if names_sensor {
                Some(source.list()?)
            }
            else {
                None
            };
            let mut assigned = Vec::with_capacity(slots.len());
            let mut failures = Vec::new();
            for (slot, (index, uid)) in slots.iter().zip(&listed) {
                let Slot::Preset(preset, choice) = slot
                else {
                    continue;
                };
                let input = match (choice, preset.direction()) {
                    (Some(name), Some(_)) => {
                        interface_input(*preset, name, true)
                            .map_err(|error| error.message)
                    }
                    (Some(sensor), None) => sensor
                        .parse::<SensorId>()
                        .and_then(|sensor| {
                            check_listed(
                                readings.as_deref().expect(
                                    "listed when a slot names a sensor",
                                ),
                                kind,
                                &sensor,
                            )
                            .map(|()| Input::Sensor(sensor))
                        })
                        .map_err(|error| error.message),
                    // The file keeps the preset's own input; it must be found here.
                    (None, _) => match preset.input() {
                        None => Err(format!(
                            "{}; give it as {}=SENSOR",
                            preset.missing(),
                            preset.name()
                        )),
                        Some(input) => match source.detected(*preset) {
                            Some(Ok(_)) => Ok(input),
                            Some(Err(error)) => Err(error.to_owned()),
                            None => Err(preset.missing()),
                        },
                    },
                };
                match input {
                    Ok(input) => assigned.push((*index, *uid, *preset, input)),
                    Err(error) => failures.push(format!(
                        "dial {index} ({uid}) {}: {error}",
                        preset.name()
                    )),
                }
            }
            if !failures.is_empty() {
                return Err(RpcError::validation(format!(
                    "nothing saved; {}",
                    failures.join("; ")
                )));
            }
            let mut described: Vec<_> = listed
                .iter()
                .map(|(index, uid)| {
                    json!({"order": null, "index": index, "uid": uid, "preset": null, "input": null})
                })
                .collect();
            for (index, uid, preset, input) in assigned {
                // The entry driving the dial, when one does, else a new one.
                let key = resolution.entry(uid).map_or_else(
                    || config.key_for(uid),
                    |entry| config.dials[entry].uid.clone(),
                );
                let binding =
                    preset_binding(&config, key, preset, input, icons)?;
                let (input, _) =
                    binding.input.as_ref().expect("a preset dial has an input");
                if let Some(entry) = described
                    .iter_mut()
                    .find(|entry| entry["index"] == index.raw())
                {
                    entry["preset"] = json!(preset.name());
                    entry["input"] = json!(source.describe(input));
                }
                config.set_binding(binding);
            }
            // New entries were appended as listed; report where each now stands.
            let resolution =
                config.resolve(&listed.iter().map(|&(_, uid)| uid).collect());
            for (entry, (_, uid)) in described.iter_mut().zip(&listed) {
                entry["order"] = json!(resolution.order(*uid));
            }
            config_store::save(&path, &config)?;
            Ok(json!({"config": path, "assigned": described}))
        }
        SensorsCommand::Run(RunOptions {
            once,
            no_provision,
            with_provision,
        }) => {
            // Unset, the config's `provision` decides.
            let provisioning = if no_provision {
                Some(stream::Provisioning::Skip)
            }
            else if with_provision {
                Some(stream::Provisioning::Forced)
            }
            else {
                None
            };
            stream::run(
                &path,
                args.source,
                target()?,
                timeout,
                once,
                provisioning,
                stop,
            )
        }
    }
}

/// True when the command contacts dials and therefore uses `-t`/`-a`.
pub fn uses_target(args: &SensorsArgs) -> bool {
    matches!(
        args.command,
        SensorsCommand::Run(_) | SensorsCommand::Init { .. }
    )
}

fn source_name(kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::Sensors => "`sensors`",
        SourceKind::Hwmon => "hwmon",
        SourceKind::Smc => "SMC",
        SourceKind::Windows => "Windows",
        SourceKind::Lhm => "LibreHardwareMonitor",
    }
}

/// Fails unless the `kind` source reports `sensor` exactly once.
fn check_reported(
    config: &Config,
    kind: SourceKind,
    sensor: &SensorId,
) -> Result<(), RpcError> {
    check_listed(&Source::from_config(config, kind).list()?, kind, sensor)
}

/// Fails unless `readings` from the `kind` source hold `sensor` exactly once.
fn check_listed(
    readings: &[Reading],
    kind: SourceKind,
    sensor: &SensorId,
) -> Result<(), RpcError> {
    let found = readings
        .iter()
        .filter(|reading| reading.id == *sensor)
        .count();
    match found {
        0 => Err(RpcError::validation(format!(
            "sensor {sensor} is not reported by the {} source; see `vu1ctl sensors list --all`",
            source_name(kind)
        ))),
        1 => Ok(()),
        _ => Err(RpcError::validation(format!(
            "sensor {sensor} is ambiguous: {found} chips share that name"
        ))),
    }
}

/// A reading, or why there is none, per input of `config`'s dials from
/// `source`; with `ranging_only`, just of dials whose range comes from the reading.
fn bound_samples(
    config: &Config,
    source: &mut Source,
    ranging_only: bool,
) -> Samples {
    let inputs = config.dials.iter().filter_map(|dial| match &dial.input {
        Some((_, ScaleSetting::Fixed(_))) if ranging_only => None,
        Some((input, _)) => {
            Some((input, dial.debug, config.input_timeout(dial)))
        }
        None => None,
    });
    super::sample(source, inputs)
}
type Samples = BTreeMap<Input, Result<SensorValue, String>>;

fn reading_of(
    samples: &Samples,
    input: &Input,
) -> Result<SensorValue, String> {
    samples
        .get(input)
        .cloned()
        .unwrap_or_else(|| Err(format!("{input} was not read")))
}

/// The dial's scale now: the fixed one, or from its input's reading in `samples`.
fn current_scale(
    binding: &DialBinding,
    samples: &Samples,
) -> Result<Scale, String> {
    let (input, _) = binding.input.as_ref().ok_or("no bound input")?;
    let reading = reading_of(samples, input);
    match (binding.scale_for(reading.clone().ok()), reading) {
        (Some(scale), _) => Ok(scale),
        (None, Err(reason)) => Err(reason),
        (None, Ok(value)) => {
            Err(format!("{input} reads {value}, which gives no ±10 % range"))
        }
    }
}

fn describe_backlight(backlight: &Backlight) -> Value {
    match backlight {
        Backlight::Inherit => json!({"mode": "inherit"}),
        Backlight::None => json!({"mode": "none"}),
        Backlight::Fixed(color) => json!({"mode": "fixed", "color": color}),
        Backlight::Rules { rules, fallback } => {
            json!({"mode": "rules", "rules": rules.iter().map(|rule| json!({"up_to": rule.up_to, "color": rule.color})).collect::<Vec<_>>(), "fallback": fallback})
        }
    }
}

fn describe(binding: &DialBinding) -> Value {
    let backlight = describe_backlight(&binding.backlight);
    let (input, min, max) = match &binding.input {
        Some((input, ScaleSetting::Fixed(scale))) => {
            (Some(input), Some(scale.min()), Some(scale.max()))
        }
        Some((input, ScaleSetting::Current)) => (Some(input), None, None),
        None => (None, None, None),
    };
    let (sensor, command, file, filter, interface) = match input {
        None | Some(Input::Detected(_) | Input::Cpu(_)) => {
            (None, None, None, None, None)
        }
        Some(Input::Sensor(id)) => {
            (Some(id.to_string()), None, None, None, None)
        }
        Some(Input::External(external)) => match external.origin() {
            Origin::Command(argv) => {
                (None, Some(argv), None, external.filter(), None)
            }
            Origin::File(path) => {
                (None, None, Some(path), external.filter(), None)
            }
        },
        Some(Input::Network(network)) => {
            (None, None, None, None, Some(network.interface.as_str()))
        }
    };
    let face = binding.face.as_ref().map(|face| json!({"template": face.template().name(), "title": face.title(), "unit": face.unit(), "danger_zone": face.danger_zone(),
        "layout": describe_layout(face.layout()), "layout_set": face.overrides()}));
    let auto_range = binding.auto_range.map(|auto| json!({"window_ms": auto.window().count(), "settle_ms": auto.settle().count(), "min_zoom": auto.min_zoom(), "start_around": auto.start_around(), "aim": auto.aim(), "ceiling": auto.ceiling()}));
    json!({"uid": binding.uid, "preset": binding.preset.map(Preset::name), "sensor": sensor, "command": command, "file": file, "filter": filter, "interface": interface, "min": min, "max": max, "fixed_percent": binding.value, "backlight": backlight, "critical": binding.critical, "face": face, "auto_range": auto_range,
        "poll_interval_ms": binding.poll_interval.map(PollInterval::count), "timeout_ms": binding.timeout.map(CommandTimeout::count)})
}

fn describe_layout(layout: Layout) -> Value {
    let top = |top: NumberTop| match top {
        NumberTop::Row(row) => json!(row),
        automatic => json!(automatic.to_string()),
    };
    json!({
        "title_top": top(layout.title_top), "title_size": layout.title_size.map_or("auto", TextSize::name),
        "unit_top": layout.unit_top, "unit_size": layout.unit_size.name(),
        "middle_number_top": top(layout.middle_number_top), "quarter_numbers_top": top(layout.quarter_numbers_top), "number_size": layout.number_size.name(),
        "arc_diameter": layout.arc_diameter, "major_tick_length": layout.major_tick_length, "minor_tick_length": layout.minor_tick_length,
    })
}

fn bound(
    config: &Config,
    uid: &DialMatch,
) -> Result<DialBinding, RpcError> {
    config.entry(uid).cloned().ok_or_else(|| RpcError::validation(format!("dial {uid} has no entry; bind a sensor first with `vu1ctl sensors bind`")))
}

/// The stock face matching a sensor, by chip driver and quantity.
fn stock_template(reading: &Reading) -> Template {
    let driver = reading.id.chip().split('-').next().unwrap_or_default();
    match reading.quantity {
        Quantity::Temperature
            if matches!(driver, "k10temp" | "coretemp" | "zenpower") =>
        {
            Template::CpuTemp
        }
        Quantity::Temperature
            if matches!(
                driver,
                "amdgpu" | "radeon" | "nouveau" | "i915" | "xe"
            ) =>
        {
            Template::GpuTemp
        }
        Quantity::Rpm => Template::FanSpeed,
        _ => Template::Blank,
    }
}

/// Unit wording in the stock faces' style.
fn stock_unit(quantity: Quantity) -> &'static str {
    match quantity {
        Quantity::Temperature => "DEGREES C",
        Quantity::Rpm => "RPM",
        Quantity::Voltage => "VOLTS",
        Quantity::Power => "WATTS",
        Quantity::Current => "AMPS",
        Quantity::Energy => "JOULES",
        Quantity::Interval => "SECONDS",
        Quantity::Frequency => "HZ",
        Quantity::Humidity => "% RH",
        Quantity::Pwm => "%",
        Quantity::Boolean | Quantity::None => "",
    }
}

/// A whole number with an optional unit: 1500ms, 90 or 90s, 30m, 1h.
pub fn parse_duration(text: &str) -> Result<Duration, String> {
    let (number, unit) = text
        .find(|c: char| !c.is_ascii_digit())
        .map_or((text, ""), |at| text.split_at(at));
    let millis_per_unit = match unit {
        "ms" => 1,
        "" | "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => {
            return Err(format!(
                "`{text}` is not a duration such as 1500ms, 90s, 30m or 1h"
            ));
        }
    };
    let value: u64 = number.parse().map_err(|_| {
        format!("`{text}` is not a duration such as 1500ms, 90s, 30m or 1h")
    })?;
    value
        .checked_mul(millis_per_unit)
        .map(Duration::from_millis)
        .ok_or_else(|| format!("`{text}` is too long"))
}

fn parse_poll_interval(text: &str) -> Result<PollInterval, String> {
    PollInterval::try_make(parse_duration(text)?)
        .map_err(|_| format!("`{text}` is not a poll interval from 1s to 24h"))
}

fn parse_window(text: &str) -> Result<WindowMillis, String> {
    WindowMillis::try_make(parse_duration(text)?).map_err(|_| {
        format!("`{text}` is not an auto-range time from 1s to 24h")
    })
}
