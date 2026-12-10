//! `vu1ctl sensors …` commands.
use std::collections::BTreeMap;
use std::path::{
    Path,
    PathBuf,
};
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use std::{
    fmt,
    fs,
};

use clap::{
    Args,
    Subcommand,
    ValueEnum,
};
use serde_json::{
    Map,
    Value,
    json,
};

use super::binding::{
    ARC_GAP,
    ARC_THICKNESS,
    AverageTime,
    BAR_THICKNESS,
    Backlight,
    BackoffDelay,
    CommandTimeout,
    Curve,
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
use super::config::{
    self,
    Config,
    SourceKind,
};
use super::face::{
    Column,
    Decimals,
    Face,
    FaceText,
    Gap,
    Layout,
    LayoutPatch,
    NumberTop,
    Picture,
    Row,
    Side,
    Template,
    TextSize,
    Thickness,
};
use super::input::{
    External,
    Input,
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
    dial_ref,
    parse_color,
    percent,
};
use crate::completion::UidCompletion;
use crate::control::error::CommandError;
use crate::control::target::Target;
use crate::serial::backlight::Rgb;
use crate::serial::device::DialUid;
use crate::serial::needle::Percent;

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
    /// Skip provisioning and use only the dials the hub already lists; dials that lost their bus address stay offline. Overrides `provision = true` in the config
    #[arg(short = 'n', long, conflicts_with = "with_provision")]
    pub no_provision: bool,
    /// Always provision at startup, even with `provision = false` in the config, and do not suggest --no-provision
    #[arg(long)]
    pub with_provision: bool,
    /// Keep the configuration read at startup: do not apply edits of the config file while running
    #[arg(long, conflicts_with = "once")]
    pub no_reload: bool,
}

#[derive(Subcommand)]
pub enum SensorsCommand {
    /// List sensor readings from the selected source
    List {
        /// Include limits, alarms and other non-measurement subfeatures
        #[arg(long)]
        all: bool,
    },
    /// Set what one of a dial's sources reads: a sensor, a command's output or a file's content, scaled from --min to --max, or without them to ±10 % of the first reading
    ///
    /// Sets source --source of the dial; one past its last source adds a source that drives the needle. The source keeps where its reading shows, its settings and its auto-range; a source with a preset keeps the preset, and its range unless --min and --max are given. A dial without an entry gets one with this source as its needle, named --name, else as [uids] names it, else dial_UID. A command runs without a shell and a file is read whole, once per tick; their output must be a number Rust can parse, or with --filter JSON that the jq filter reduces to one. Rewrites the config file without its comments.
    Bind {
        /// Dial name, UID from `vu1ctl dial list`, or UID pattern with `*`; left out with --global
        #[arg(value_name = "DIAL", add = UidCompletion::Dial)]
        dial: Option<String>,
        /// Sensor identifier as printed by `vu1ctl sensors list`, e.g. k10temp-pci-00c3/temp1_input; left out with --file or --command
        sensor: Option<String>,
        /// Set that source of every dial in the configuration
        #[arg(short = 'g', long)]
        global: bool,
        /// Source to set, counting from 1 in file order; one past the last adds a source
        #[arg(long, value_name = "N", default_value_t = 1, value_parser = parse_source)]
        source: usize,
        /// Name of the entry a dial without one gets [default: the name [uids] gives the UID, else dial_UID]
        #[arg(long, conflicts_with = "global", value_parser = parse_name)]
        name: Option<EntryName>,
        #[command(flatten)]
        input: InputArgs,
    },
    /// Remove a dial's entry, or one of its sources
    ///
    /// Rewrites the config file without its comments.
    Unbind {
        #[command(flatten)]
        dials: Dials,
        /// Remove only this source, counting from 1 in file order; the sources after it move up
        #[arg(long, value_name = "N", value_parser = parse_source)]
        source: Option<usize>,
    },
    /// Add, remove or redirect a dial's sources
    #[command(subcommand)]
    Source(SourceCommand),
    /// Set what a dial's sources inherit, or what one source uses itself
    ///
    /// Without --source, sets the dial's own values, which each source uses unless it sets its own; with --source, that source's. Only the given values change; `inherit` unsets one, so it is inherited again. Rewrites the config file without its comments.
    Settings {
        #[command(flatten)]
        dials: Dials,
        /// Set this source's own values, counting from 1 in file order
        #[arg(long, value_name = "N", value_parser = parse_source)]
        source: Option<usize>,
        #[command(flatten)]
        values: SettingArgs,
    },
    /// Rename a dial's entry
    ///
    /// Rewrites the config file without its comments.
    Name {
        /// Dial name, UID from `vu1ctl dial list`, or UID pattern with `*`
        #[arg(value_parser = dial_ref, add = UidCompletion::Dial)]
        dial: DialRef,
        /// New name: a lowercase letter or _, then lowercase letters, digits and _, at most 32 characters
        #[arg(value_parser = parse_name)]
        name: EntryName,
    },
    /// Set how a dial's backlight follows its needle, or that it inherits the default
    ///
    /// Rules need a source that drives the needle. Rewrites the config file without its comments.
    Backlight {
        #[command(flatten)]
        dials: Dials,
        #[command(flatten)]
        mode: BacklightMode,
        /// Colour when no rule matches: a name such as red, or R,G,B
        #[arg(long, value_parser = ColorNames(parse_color), requires = "rule")]
        fallback: Option<Rgb>,
    },
    /// Draw a dial's background from a stock face labelled with the needle's range
    ///
    /// Rewrites the config file without its comments.
    Face {
        #[command(flatten)]
        dials: Dials,
        /// Stop generating the background; the last one stays on the dial
        #[arg(long, conflicts_with_all = ["template", "title", "unit", "danger_zone"])]
        off: bool,
        /// Stock face [default: for the sensor of the first needle source, else of the first source: cpu-temp for k10temp/coretemp/zenpower temperatures, gpu-temp for amdgpu/radeon/nouveau/i915/xe temperatures, fan-speed for fans; otherwise, and with --title or --unit alone, blank]
        #[arg(long, value_enum)]
        template: Option<Template>,
        /// Title drawn in capitals, replacing a stock face's own [default: on blank, that sensor's label; none for commands and files]
        #[arg(long, value_parser = parse_title)]
        title: Option<FaceText>,
        /// Unit drawn in capitals, replacing a stock face's own [default: on blank, from that sensor's quantity, e.g. DEGREES C; none for commands and files]
        #[arg(long, value_parser = parse_unit)]
        unit: Option<FaceText>,
        /// Keep the stock heavy wedge marking the top of the scale (about 82–100 %)
        #[arg(long)]
        danger_zone: bool,
    },
    /// Set where faces draw their parts and how large, for one dial or all
    ///
    /// Without a dial, sets the default every face inherits; with one, values of that dial's own. Only the given values change. Each value is absolute (e.g. 30, 6x9), N+/N- to add to or subtract from the inherited value, or %N/%N- to scale it up or down by N % (sizes: N+/N- step through 5x7, 6x9, 10x14, 12x18; %N picks the size nearest the scaled height). Rewrites the config file without its comments.
    Layout(LayoutArgs),
    /// Let a source's range follow recent readings
    ///
    /// Refits the range every --window and widens it once a reading stays outside for --settle. A preset that turns auto-range on (cpu-load) supplies what is not given. Rewrites the config file without its comments.
    AutoRange {
        #[command(flatten)]
        dials: Dials,
        /// Source whose range follows its readings, counting from 1 in file order
        #[arg(long, value_name = "N", default_value_t = 1, value_parser = parse_source)]
        source: usize,
        /// Keep the source's --min..--max range
        #[arg(long, conflicts_with_all = ["window", "settle", "min_zoom", "start_around", "aim", "ceiling"])]
        off: bool,
        /// How often the range is refit to the readings seen since it last changed, e.g. 30m, 1h, 90s, 1500ms [default: the preset's, else 30m]
        #[arg(long, value_parser = parse_window)]
        window: Option<WindowMillis>,
        /// How long a reading must stay outside the range before the range widens to include it [default: the preset's, else 5s]
        #[arg(long, value_parser = parse_window)]
        settle: Option<WindowMillis>,
        /// Narrowest range (max − min, in the reading's unit) the source zooms in to, e.g. 0.5 for 0–0.5 Mbit/s; ranges never zoom below 0 when the readings do not, and the numbers on the scale stay whole for ranges at least 4 wide and in hundredths below that, so a range is at least 0.04 wide [default: the preset's, else a tenth of the source's --min..--max span]
        #[arg(long, value_parser = parse_span)]
        min_zoom: Option<Span>,
        /// Start from the first reading ± this margin instead of --min..--max, e.g. 10 for current °C ± 10 [default: the preset's margin (±5 for temperatures, ±4 % CPU load, ±0.5 Mbit/s, ±400 RPM, ±200 for coolant flow); without a preset --min..--max]
        #[arg(long, value_parser = parse_span)]
        start_around: Option<Span>,
        /// Percentage of the range the current reading lands on after each zoom: 50 centres it, e.g. 20 keeps it near the beginning and 80 near the end. Readings near 0 of a range that cannot go below 0 still rest at the beginning [default: default_auto_range_aim in the file, else 50]
        #[arg(long, value_parser = percent)]
        aim: Option<Percent>,
        /// Highest the readings go, e.g. 100 for a percentage: no range passes it while the readings stay at or below it [default: the preset's (100 for cpu-load), else none]
        #[arg(long, allow_negative_numbers = true, value_parser = parse_reading)]
        ceiling: Option<SensorValue>,
    },
    /// Write what a dial's display shows now to a PNG file, without touching the dial
    ///
    /// Draws the dial's face labelled with its needle's range and the marks of its bar, arc and number sources from their current readings.
    Preview {
        #[command(flatten)]
        dials: Dials,
        /// PNG file to write; with --global, one per dial named FILE-NAME.png
        #[arg(long)]
        output: PathBuf,
    },
    /// Give the online dials presets in order: dials with an entry in the config file in file order, then the others in bus order (dial 0, dial 1, …)
    ///
    /// Each item is a preset name; PRESET=SENSOR reads that sensor instead (fan-speed and temperature need one, and so does any preset that finds several); net-in=IFACE and net-out=IFACE read that interface; - leaves its dial as it is. The preset sets each dial's first source and its face. Dials without an entry get one at the end of the file, in that order, named after the preset (cpu_temp, then cpu_temp_2, …); move `[[dial]]` entries in the file to reorder the dials. Every preset must find its input on this machine, or nothing is saved and the error names each dial that failed. Entries of the other dials are kept. Lists the dials through -t/-a, and rewrites the config file without its comments; a running `sensors run` applies it within a tick.
    Init {
        /// Comma- or space-separated, e.g. cpu-temp,gpu-temp,fan-speed=nct6687-isa-0a20/fan3_input,net-out
        #[arg(required = true, value_delimiter = ',', value_parser = parse_slot, value_name = "PRESET[=SENSOR|IFACE]")]
        presets: Vec<Slot>,
        /// Draw the stock faces with their icon for cpu-temp, gpu-temp, pump-speed and fan-speed, instead of blank faces with text
        #[arg(long)]
        icons: bool,
    },
    /// Give one of a dial's sources a preset: its input, range and auto-range, and the dial the preset's face
    ///
    /// The preset finds its sensor or network interface on this machine where that can be done reliably (`vu1ctl sensors presets` shows what each finds); --sensor or --interface names one instead, and fan-speed and temperature need --sensor. One past the dial's last source adds a source that drives the needle. The source keeps where its reading shows, its settings and its own auto-range; the face keeps the dial's own layout values. `bind`, `face` and `auto-range` then override single settings, which the file keeps next to `preset`. A dial without an entry gets one, named --name, else as [uids] names it, else dial_UID. Rewrites the config file without its comments.
    Preset {
        /// Dial name, UID from `vu1ctl dial list`, or UID pattern with `*`
        #[arg(value_parser = dial_ref, add = UidCompletion::Dial)]
        dial: DialRef,
        #[arg(value_enum)]
        preset: Preset,
        /// Source to set, counting from 1 in file order; one past the last adds a source
        #[arg(long, value_name = "N", default_value_t = 1, value_parser = parse_source)]
        source: usize,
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
        /// Name of the entry a dial without one gets [default: the name [uids] gives the UID, else dial_UID]
        #[arg(long, value_parser = parse_name)]
        name: Option<EntryName>,
    },
    /// List the presets, what each sets, and the input each finds on this machine
    Presets,
    /// Show each dial's needle and colour, and each source's reading and percent, without touching dials
    Show,
    /// Stream readings to the dials until interrupted
    Run(RunOptions),
}

#[derive(Subcommand)]
pub enum SourceCommand {
    /// Add a source to a dial: a sensor, a command's output or a file's content, shown by the needle or drawn on the display
    ///
    /// The needle follows the last needle source with a reading; bars, arcs and numbers are drawn in file order, later ones on top. Without --min and --max the range is ±10 % of the first reading. A dial without an entry gets one, named --name, else as [uids] names it, else dial_UID. Rewrites the config file without its comments.
    Add {
        /// Dial name, UID from `vu1ctl dial list`, or UID pattern with `*`
        #[arg(value_parser = dial_ref, add = UidCompletion::Dial)]
        dial: DialRef,
        /// Sensor identifier as printed by `vu1ctl sensors list`; left out with --file or --command
        sensor: Option<String>,
        /// Where the reading shows: the needle, a bar along the scale, an arc below or above it, or a number on the display
        #[arg(long, value_enum, default_value = "needle")]
        sink: SinkKind,
        #[command(flatten)]
        options: SinkOptions,
        /// Name of the entry a dial without one gets [default: the name [uids] gives the UID, else dial_UID]
        #[arg(long, value_parser = parse_name)]
        name: Option<EntryName>,
        #[command(flatten)]
        input: InputArgs,
    },
    /// Remove one of a dial's sources; the sources after it move up
    ///
    /// Rewrites the config file without its comments.
    Remove {
        /// Dial name, UID from `vu1ctl dial list`, or UID pattern with `*`
        #[arg(value_parser = dial_ref, add = UidCompletion::Dial)]
        dial: DialRef,
        /// Source to remove, counting from 1 in file order
        #[arg(value_name = "N", value_parser = parse_source)]
        source: usize,
    },
    /// Change where one of a dial's sources shows its reading
    ///
    /// Options the kind does not set take their defaults. Rewrites the config file without its comments.
    Sink {
        /// Dial name, UID from `vu1ctl dial list`, or UID pattern with `*`
        #[arg(value_parser = dial_ref, add = UidCompletion::Dial)]
        dial: DialRef,
        /// Source to change, counting from 1 in file order
        #[arg(value_name = "N", value_parser = parse_source)]
        source: usize,
        /// Where the reading shows: the needle, a bar along the scale, an arc below or above it, or a number on the display
        #[arg(long, value_enum)]
        sink: SinkKind,
        #[command(flatten)]
        options: SinkOptions,
    },
}

/// What a source reads, and its range.
#[derive(Args)]
pub struct InputArgs {
    /// File whose content is the reading
    #[arg(long, conflicts_with = "command")]
    file: Option<PathBuf>,
    /// jq filter reducing the command's or file's JSON output to the reading, e.g. .cpu.temp, or . for a bare JSON number
    #[arg(long)]
    filter: Option<String>,
    /// Reading at 0 % of the range, a finite number; give with --max, or neither
    #[arg(long, allow_negative_numbers = true, requires = "max", value_parser = parse_reading)]
    min: Option<SensorValue>,
    /// Reading at 100 % of the range, a finite number; give with --min, or neither
    #[arg(long, allow_negative_numbers = true, requires = "min", value_parser = parse_reading)]
    max: Option<SensorValue>,
    /// Program and its arguments whose output is the reading; takes every argument after it, so give it last
    #[arg(long, num_args = 1.., allow_hyphen_values = true, value_name = "PROGRAM [ARG]")]
    command: Vec<String>,
}
impl InputArgs {
    /// The input `sensor` or these options name, checking that the `kind`
    /// source reports a sensor, and the range when one is given.
    fn resolve(
        self,
        sensor: Option<String>,
        config: &Config,
        kind: SourceKind,
    ) -> Result<(Input, Option<ScaleSetting>), CommandError> {
        let sensor = sensor.map(|text| text.parse::<SensorId>()).transpose()?;
        let input = match (sensor, self.file, self.command.is_empty()) {
            (Some(sensor), None, true) => {
                if self.filter.is_some() {
                    return Err(CommandError::validation(
                        "--filter needs --file or --command",
                    ));
                }
                check_reported(config, kind, &sensor)?;
                Input::Sensor(sensor)
            }
            (None, Some(file), true) => {
                Input::External(External::file(file, self.filter)?)
            }
            (None, None, false) => {
                Input::External(External::command(self.command, self.filter)?)
            }
            _ => {
                return Err(CommandError::validation(
                    "give one of SENSOR, --file and --command",
                ));
            }
        };
        let scale = match (self.min, self.max) {
            (Some(min), Some(max)) => {
                Some(ScaleSetting::Fixed(Scale::new(min, max)?))
            }
            (None, None) => None,
            _ => {
                return Err(CommandError::validation(
                    "--min and --max must be given together",
                ));
            }
        };
        Ok((input, scale))
    }
}

/// Where a source's reading shows, as the command line names it.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum SinkKind {
    /// The dial's needle
    Needle,
    /// A black bar along the face's scale
    Bar,
    /// A progress arc below the face's scale
    ArcBelow,
    /// A progress arc above the face's scale
    ArcAbove,
    /// The reading as text at a place on the display
    Number,
}
impl SinkKind {
    fn name(self) -> &'static str {
        match self {
            Self::Needle => "needle",
            Self::Bar => "bar",
            Self::ArcBelow => "arc-below",
            Self::ArcAbove => "arc-above",
            Self::Number => "number",
        }
    }
}

/// How a bar, arc or number draws.
#[derive(Args)]
pub struct SinkOptions {
    /// Depth in pixels of a bar or arc, 1–40 [default: 8 for a bar, 4 for an arc]
    #[arg(long, value_parser = parse_thickness)]
    thickness: Option<Thickness>,
    /// Pixels between the scale and an arc, 0–40 [default: 3]
    #[arg(long, value_parser = parse_gap)]
    gap: Option<Gap>,
    /// Left pixel column of a number, 0–199; numbers need it
    #[arg(long = "x", value_name = "COLUMN", value_parser = parse_column)]
    x: Option<Column>,
    /// Top pixel row of a number, 0–143; numbers need it
    #[arg(long = "y", value_name = "ROW", value_parser = parse_row)]
    y: Option<Row>,
    /// Lettering of a number [default: 10x14]
    #[arg(long, value_enum)]
    size: Option<TextSize>,
    /// Digits a number shows after the decimal point, 0–6 [default: 0]
    #[arg(long, value_parser = parse_decimals)]
    decimals: Option<Decimals>,
    /// Text after a number, e.g. C or % [default: none]
    #[arg(long, value_parser = parse_suffix)]
    suffix: Option<FaceText>,
    /// Text following an arc, on its side away from the scale, e.g. "disk" [default: none]
    #[arg(long, value_parser = parse_label)]
    label: Option<FaceText>,
    /// Range a bar or arc spans: own (its source's min..max) or needle (the needle's current range, full beyond its end) [default: own]
    #[arg(long, value_enum)]
    range: Option<MarkRange>,
    /// How a bar or arc grows along its range: linear, sqrt (4% of the range draws 20%) or log (1% draws 15%, 10% draws 52%) [default: linear]
    #[arg(long, value_enum)]
    curve: Option<Curve>,
}
impl SinkOptions {
    /// A `kind` sink with these options, the defaults filling in the rest;
    /// fails on options `kind` does not take.
    fn sink(
        self,
        kind: SinkKind,
    ) -> Result<Sink, CommandError> {
        let Self {
            thickness,
            gap,
            x,
            y,
            size,
            decimals,
            suffix,
            label,
            range,
            curve,
        } = self;
        let given = [
            ("--thickness", thickness.is_some()),
            ("--gap", gap.is_some()),
            ("--x", x.is_some()),
            ("--y", y.is_some()),
            ("--size", size.is_some()),
            ("--decimals", decimals.is_some()),
            ("--suffix", suffix.is_some()),
            ("--label", label.is_some()),
            ("--range", range.is_some()),
            ("--curve", curve.is_some()),
        ];
        let takes: &[&str] = match kind {
            SinkKind::Needle => &[],
            SinkKind::Bar => &[
                "--thickness",
                "--range",
                "--curve",
            ],
            SinkKind::ArcBelow | SinkKind::ArcAbove => &[
                "--thickness",
                "--gap",
                "--label",
                "--range",
                "--curve",
            ],
            SinkKind::Number => &[
                "--x",
                "--y",
                "--size",
                "--decimals",
                "--suffix",
            ],
        };
        if let Some((option, _)) = given
            .iter()
            .find(|(option, set)| *set && !takes.contains(option))
        {
            return Err(CommandError::validation(format!(
                "{option} does not apply to a {} sink",
                kind.name()
            )));
        }
        let range = range.unwrap_or_default();
        let curve = curve.unwrap_or_default();
        let arc = |side| Sink::Arc {
            side,
            thickness: thickness.unwrap_or(ARC_THICKNESS),
            gap: gap.unwrap_or(ARC_GAP),
            label: label.clone().unwrap_or_default(),
            range,
            curve,
        };
        Ok(match kind {
            SinkKind::Needle => Sink::Needle,
            SinkKind::Bar => Sink::Bar {
                thickness: thickness.unwrap_or(BAR_THICKNESS),
                range,
                curve,
            },
            SinkKind::ArcBelow => arc(Side::Inside),
            SinkKind::ArcAbove => arc(Side::Outside),
            SinkKind::Number => {
                let (Some(x), Some(y)) = (x, y)
                else {
                    return Err(CommandError::validation(
                        "a number sink needs --x and --y",
                    ));
                };
                Sink::Number {
                    x,
                    y,
                    size: size.unwrap_or(NUMBER_SIZE),
                    decimals: decimals.unwrap_or(NUMBER_DECIMALS),
                    suffix: suffix.unwrap_or_default(),
                }
            }
        })
    }
}

/// A setting's new value, or `inherit` to unset it.
#[derive(Clone, Copy, Debug)]
enum Own<T> {
    Set(T),
    Inherit,
}
impl<T> Own<T> {
    fn apply(
        self,
        slot: &mut Option<T>,
    ) {
        *slot = match self {
            Self::Set(value) => Some(value),
            Self::Inherit => None,
        };
    }
}
/// `inherit`, or what `parse` makes of `text`.
fn inheritable<T>(
    text: &str,
    parse: impl FnOnce(&str) -> Result<T, String>,
) -> Result<Own<T>, String> {
    if text.trim() == "inherit" {
        Ok(Own::Inherit)
    }
    else {
        parse(text).map(Own::Set)
    }
}

#[derive(Args)]
#[group(required = true, multiple = true)]
pub struct SettingArgs {
    /// Log the input's output and readings and what they drive: true, false, or inherit [default: false]
    #[arg(long, value_name = "BOOL|inherit", value_parser = parse_bool)]
    debug: Option<Own<bool>>,
    /// Least time between two reads of the input, 1s to 24h, e.g. 2m, 90s, 1500ms; or inherit [default: every tick]
    #[arg(long, value_name = "DURATION|inherit", value_parser = parse_poll_interval)]
    poll_interval: Option<Own<PollInterval>>,
    /// How long the input's command may run, 100ms to 60s; or inherit [default: sensors_timeout_ms, at most interval_ms]
    #[arg(long = "timeout", value_name = "DURATION|inherit", value_parser = parse_timeout)]
    command_timeout: Option<Own<CommandTimeout>>,
    /// Least time between two redraws a bar, arc or number causes, 0 (none) to 24h; or inherit [default: 5s]
    #[arg(long, value_name = "DURATION|inherit", value_parser = parse_redraw_interval)]
    redraw_interval: Option<Own<RedrawInterval>>,
    /// Least change of the reading its sink takes: a number in the reading's unit, e.g. 2.5, or a percentage of the source's range, e.g. 5%; or inherit [default: any change]
    #[arg(long, value_name = "DELTA|inherit", value_parser = parse_delta)]
    delta: Option<Own<Delta>>,
    /// Time constant of the moving average its sink shows instead of the latest reading, as top's load averages (1m, 5m, 15m), 0 (the latest reading) to 24h; or inherit [default: 0]
    #[arg(long, value_name = "DURATION|inherit", value_parser = parse_average)]
    average: Option<Own<AverageTime>>,
    /// Whether a failing input is read again only after waits that double from --backoff-initial up to --backoff-max, rather than every tick: true, false, or inherit [default: backoff in the file, else true]
    #[arg(long, value_name = "BOOL|inherit", value_parser = parse_bool)]
    backoff: Option<Own<bool>>,
    /// First backoff wait, 100ms to 24h; or inherit [default: backoff_initial_ms in the file, else 1s]
    #[arg(long, value_name = "DURATION|inherit", value_parser = parse_backoff_delay)]
    backoff_initial: Option<Own<BackoffDelay>>,
    /// Longest backoff wait, 100ms to 24h; or inherit [default: backoff_max_ms in the file, else 1m]
    #[arg(long, value_name = "DURATION|inherit", value_parser = parse_backoff_delay)]
    backoff_max: Option<Own<BackoffDelay>>,
}
impl SettingArgs {
    fn apply(
        &self,
        settings: &mut Settings,
    ) {
        if let Some(debug) = self.debug {
            debug.apply(&mut settings.debug);
        }
        if let Some(poll_interval) = self.poll_interval {
            poll_interval.apply(&mut settings.poll_interval);
        }
        if let Some(timeout) = self.command_timeout {
            timeout.apply(&mut settings.timeout);
        }
        if let Some(redraw_interval) = self.redraw_interval {
            redraw_interval.apply(&mut settings.redraw_interval);
        }
        if let Some(delta) = self.delta {
            delta.apply(&mut settings.delta);
        }
        if let Some(average) = self.average {
            average.apply(&mut settings.average);
        }
        if let Some(backoff) = self.backoff {
            backoff.apply(&mut settings.backoff);
        }
        if let Some(initial) = self.backoff_initial {
            initial.apply(&mut settings.backoff_initial);
        }
        if let Some(max) = self.backoff_max {
            max.apply(&mut settings.backoff_max);
        }
    }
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
    /// Colour up to a needle percentage as UP_TO=COLOR, e.g. 60=green or 60=0,255,0; repeat in ascending order
    #[arg(long, value_parser = parse_rule)]
    rule: Vec<Rule>,
}

/// One configured dial by name, UID or pattern, or with --global every dial
/// the command applies to.
#[derive(Args, Clone)]
pub struct Dials {
    /// Dial name, UID from `vu1ctl dial list`, or UID pattern with `*`
    #[arg(value_name = "DIAL", required_unless_present = "global", conflicts_with = "global", value_parser = dial_ref, add = UidCompletion::Dial)]
    dial: Option<DialRef>,
    /// Apply to every dial in the configuration (settings: those with the source, or with a source; auto-range: those with the source; preview: those with a face or a bar, arc or number source)
    #[arg(short = 'g', long)]
    global: bool,
}
impl Dials {
    /// The names of the given dial's entry, or with --global of every entry
    /// that `applies`.
    fn select(
        &self,
        config: &Config,
        applies: impl Fn(&DialBinding) -> bool,
        what: &str,
    ) -> Result<Vec<EntryName>, CommandError> {
        if let Some(dial) = &self.dial {
            return Ok(vec![entry(config, dial)?.name.clone()]);
        }
        let names: Vec<_> = config
            .dials
            .iter()
            .filter(|dial| applies(dial))
            .map(|dial| dial.name.clone())
            .collect();
        if names.is_empty() {
            return Err(CommandError::validation(format!(
                "--global found no {what} in the configuration"
            )));
        }
        Ok(names)
    }
}

#[derive(Args)]
pub struct LayoutArgs {
    /// Dial whose own values to set, by name, UID or UID pattern; without it, the default every face inherits
    #[arg(value_name = "DIAL", conflicts_with = "global", value_parser = dial_ref, add = UidCompletion::Dial)]
    dial: Option<DialRef>,
    /// Set the default every face inherits, the same as giving no dial
    #[arg(short = 'g', long)]
    global: bool,
    /// Forget the values set at this level first, so they are inherited again
    #[arg(long)]
    reset: bool,
    #[command(flatten)]
    values: LayoutPatch,
}

/// `FILE-DIAL.ext` beside `path`, for commands writing one file per dial;
/// `dial` is an entry's name or a dial's UID.
pub fn per_dial_path(
    path: &Path,
    dial: &str,
) -> PathBuf {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(match path.extension() {
        Some(extension) => {
            format!("{stem}-{dial}.{}", extension.to_string_lossy())
        }
        None => format!("{stem}-{dial}"),
    })
}

/// The entry `dial` names.
fn entry<'c>(
    config: &'c Config,
    dial: &DialRef,
) -> Result<&'c DialBinding, CommandError> {
    config.find(dial).ok_or_else(|| {
        CommandError::validation(match dial {
            DialRef::Name(name) => format!("no dial is named {name}"),
            DialRef::Match(target) => format!(
                "dial {target} has no entry; create one with `vu1ctl sensors bind`, `sensors source add` or `sensors preset`"
            ),
        })
    })
}

/// The entry `dial` names, or a new one: for a name `[uids]` maps, or for a
/// UID or pattern without an entry, named `name`, else as `[uids]` names it,
/// else after the UID.
fn entry_or_new(
    config: &Config,
    dial: &DialRef,
    name: Option<EntryName>,
) -> Result<DialBinding, CommandError> {
    if let Some(existing) = config.find(dial) {
        return match name {
            Some(_) => Err(CommandError::validation(format!(
                "dial {dial} already has an entry, named {}; rename it with `vu1ctl sensors name {} NEW_NAME`",
                existing.name, existing.name
            ))),
            None => Ok(existing.clone()),
        };
    }
    let target = match dial {
        DialRef::Name(mapped) => match config.uids.get(mapped) {
            Some(target) if name.is_none() => {
                return Ok(DialBinding::new(mapped.clone(), target.clone()));
            }
            Some(_) => {
                return Err(CommandError::validation(format!(
                    "{mapped} is the dial's name already; leave out --name"
                )));
            }
            None => {
                return Err(CommandError::validation(format!(
                    "no dial is named {mapped}; give the dial's UID to create an entry, and --name {mapped} to name it, or map the name to the UID in [uids]"
                )));
            }
        },
        DialRef::Match(target) => target,
    };
    let name = match (name, config.mapped(target), target) {
        (Some(name), _, _) => name,
        (None, Some(mapped), _) => mapped.clone(),
        (None, None, DialMatch::Uid(uid)) => EntryName::of_uid(*uid),
        (None, None, DialMatch::Glob(_)) => {
            return Err(CommandError::validation(format!(
                "{target} has no entry; give --name to name the new one"
            )));
        }
    };
    if let Some(taken) = config.named(&name) {
        return Err(CommandError::validation(format!(
            "the name {name} is taken by the entry for {}; give another with --name",
            taken.uid
        )));
    }
    Ok(DialBinding::new(name, target.clone()))
}

/// `binding` once validated; a source driving the needle replaces the
/// dial's fixed `value`.
fn finish(mut binding: DialBinding) -> Result<DialBinding, CommandError> {
    if binding.has_needle() {
        binding.value = None;
    }
    binding.checked()
}

/// Source `number` (from 1) of `binding`; with `extend`, None for the one
/// after the last, which adds a source.
fn source_at(
    binding: &DialBinding,
    number: usize,
    extend: bool,
) -> Result<Option<&SourceBinding>, CommandError> {
    let count = binding.sources.len();
    if let Some(source) = binding.sources.get(number - 1) {
        return Ok(Some(source));
    }
    if extend && number == count + 1 {
        return Ok(None);
    }
    Err(CommandError::validation(match (count, extend) {
        (0, false) => format!("dial {} has no sources", binding.name),
        (_, false) => format!(
            "dial {} has {count} source(s): give 1 to {count}",
            binding.name
        ),
        (_, true) => format!(
            "dial {} has {count} source(s): give 1 to {count}, or {} to add one",
            binding.name,
            count + 1
        ),
    }))
}

/// Puts `source` at `number` (from 1): replaces that source, or adds it
/// after the last.
fn put(
    binding: &mut DialBinding,
    number: usize,
    source: SourceBinding,
) {
    match binding.sources.get_mut(number - 1) {
        Some(slot) => *slot = source,
        None => binding.sources.push(source),
    }
}

/// Replaces each selected entry by what `change` makes of it, and saves
/// once. With `global`, an error names its dial and nothing is saved.
fn edit_each(
    path: &Path,
    config: &mut Config,
    global: bool,
    names: Vec<EntryName>,
    change: impl Fn(&Config, DialBinding) -> Result<DialBinding, CommandError>,
) -> Result<Value, CommandError> {
    let mut saved = Vec::with_capacity(names.len());
    for name in names {
        let existing = config
            .named(&name)
            .cloned()
            .expect("selected entries exist");
        let binding =
            change(config, existing).and_then(finish).map_err(|error| {
                let prefix = format!("dial {name}: ");
                if global && !error.message.starts_with(&prefix) {
                    CommandError {
                        message: format!("{prefix}{}", error.message),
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

/// Validates `binding`, puts it in place of the entry with its name or
/// appends it, and saves.
fn save_one(
    path: &Path,
    config: &mut Config,
    binding: DialBinding,
) -> Result<Value, CommandError> {
    let binding = finish(binding)?;
    let saved = describe(&binding);
    config.set_binding(binding);
    config_store::save(path, config)?;
    Ok(json!({"config": path, "binding": saved}))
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
fn parse_name(text: &str) -> Result<EntryName, String> {
    text.trim().parse()
}
fn parse_source(text: &str) -> Result<usize, String> {
    text.trim()
        .parse::<usize>()
        .ok()
        .filter(|number| *number >= 1)
        .ok_or_else(|| {
            format!(
                "`{text}` is not a source: give its number, counting from 1"
            )
        })
}
/// `text` as a whole number in `make`'s domain `min`–`max`, named `what`.
fn whole<T, N: std::str::FromStr + fmt::Display, E>(
    text: &str,
    what: &str,
    (min, max): (N, N),
    make: fn(N) -> Result<T, E>,
) -> Result<T, String> {
    text.trim()
        .parse::<N>()
        .ok()
        .and_then(|number| make(number).ok())
        .ok_or_else(|| {
            format!("`{text}` is not {what}: give a whole number {min}–{max}")
        })
}
fn parse_thickness(text: &str) -> Result<Thickness, String> {
    whole(
        text,
        "a thickness",
        (Thickness::MIN.raw(), Thickness::MAX.raw()),
        Thickness::try_make,
    )
}
fn parse_gap(text: &str) -> Result<Gap, String> {
    whole(
        text,
        "a gap",
        (Gap::MIN.raw(), Gap::MAX.raw()),
        Gap::try_make,
    )
}
fn parse_column(text: &str) -> Result<Column, String> {
    whole(
        text,
        "a column",
        (Column::MIN.raw(), Column::MAX.raw()),
        Column::try_make,
    )
}
fn parse_row(text: &str) -> Result<Row, String> {
    whole(
        text,
        "a row",
        (Row::MIN.raw(), Row::MAX.raw()),
        Row::try_make,
    )
}
fn parse_decimals(text: &str) -> Result<Decimals, String> {
    whole(
        text,
        "a number of decimals",
        (Decimals::MIN.raw(), Decimals::MAX.raw()),
        Decimals::try_make,
    )
}
fn parse_suffix(text: &str) -> Result<FaceText, String> {
    FaceText::parse("number suffix", text).map_err(|error| error.message)
}
fn parse_label(text: &str) -> Result<FaceText, String> {
    FaceText::parse("arc label", text).map_err(|error| error.message)
}
fn parse_bool(text: &str) -> Result<Own<bool>, String> {
    inheritable(text, |text| match text.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!("`{text}` is not true, false or inherit")),
    })
}
fn parse_poll_interval(text: &str) -> Result<Own<PollInterval>, String> {
    inheritable(text, |text| {
        PollInterval::try_make(parse_duration(text)?).map_err(|_| {
            format!("`{text}` is not a poll interval from 1s to 24h")
        })
    })
}
fn parse_timeout(text: &str) -> Result<Own<CommandTimeout>, String> {
    inheritable(text, |text| {
        CommandTimeout::try_make(parse_duration(text)?).map_err(|_| {
            format!("`{text}` is not a command timeout from 100ms to 60s")
        })
    })
}
fn parse_redraw_interval(text: &str) -> Result<Own<RedrawInterval>, String> {
    inheritable(text, |text| {
        RedrawInterval::try_make(parse_duration(text)?).map_err(|_| {
            format!("`{text}` is not a redraw interval from 0 to 24h")
        })
    })
}
fn parse_delta(text: &str) -> Result<Own<Delta>, String> {
    inheritable(text, str::parse)
}
fn parse_average(text: &str) -> Result<Own<AverageTime>, String> {
    inheritable(text, |text| {
        AverageTime::try_make(parse_duration(text)?).map_err(|_| {
            format!("`{text}` is not an average time from 0 to 24h")
        })
    })
}
fn parse_backoff_delay(text: &str) -> Result<Own<BackoffDelay>, String> {
    inheritable(text, |text| {
        BackoffDelay::try_make(parse_duration(text)?).map_err(|_| {
            format!("`{text}` is not a backoff wait from 100ms to 24h")
        })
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

/// Interface `name` of a net-in or net-out source, a pattern with `*` whose
/// interfaces are added up with `sum`.
fn interface_input(
    preset: Preset,
    name: &str,
    sum: bool,
) -> Result<Input, CommandError> {
    let direction = preset.direction().ok_or_else(|| {
        CommandError::validation("an interface needs preset net-in or net-out")
    })?;
    let interface = Interface::try_from_str(name).map_err(|_| {
        CommandError::validation(format!(
            "{name:?} is not a network interface name"
        ))
    })?;
    Ok(Input::Network(Network {
        interface,
        direction,
        sum,
    }))
}

/// `binding` with source `number` (from 1, one past the last adding one)
/// reading `input` with `preset`'s range and auto-range, and the preset's
/// stock face, with its icon when asked and the preset has one. The source
/// keeps its sink, settings and own auto-range; the face keeps the dial's own
/// layout values.
fn with_preset(
    config: &Config,
    mut binding: DialBinding,
    number: usize,
    preset: Preset,
    input: Input,
    icons: bool,
) -> Result<DialBinding, CommandError> {
    let old = source_at(&binding, number, true)?.cloned();
    let mut settings = old
        .as_ref()
        .map_or_else(Settings::default, |old| old.settings);
    // A command's timeout means nothing to another kind of input.
    if !input.may_run_command() {
        settings.timeout = None;
    }
    let auto_range = old
        .as_ref()
        .and_then(|old| old.auto_range)
        .or(preset.auto_range());
    let source = SourceBinding {
        preset: Some(preset),
        auto_range,
        settings,
        sink: old.map_or(Sink::Needle, |old| old.sink),
        ..SourceBinding::new(input, ScaleSetting::Fixed(preset.scale()))
    };
    put(&mut binding, number, source);
    let (template, title, unit) = icons
        .then(|| preset.icon_face())
        .flatten()
        .unwrap_or_else(|| preset.face());
    binding.face = Some(
        Face::new(template, title, unit)?.with_layout(
            config.base_layout(),
            binding
                .face
                .as_ref()
                .map_or_else(LayoutPatch::default, Face::overrides),
        )?,
    );
    Ok(binding)
}

/// The name an entry `init` creates for dial `uid` with `preset` takes: the
/// one `[uids]` gives the UID, else the preset's, with `_2`, `_3`, … when
/// taken by an entry or in `[uids]`.
fn preset_entry_name(
    config: &Config,
    uid: DialUid,
    preset: Preset,
) -> EntryName {
    if let Some(mapped) = config.mapped(&DialMatch::Uid(uid)) {
        return mapped.clone();
    }
    let base = preset.name().replace('-', "_");
    (1..)
        .map(|count| match count {
            1 => base.clone(),
            _ => format!("{base}_{count}"),
        })
        .filter_map(|name| name.parse::<EntryName>().ok())
        .find(|name| {
            config.named(name).is_none() && !config.uids.contains_key(name)
        })
        .expect("some numbered name is free")
}

/// The source `face` labels its defaults from: the first driving the needle,
/// else the first.
fn face_source(binding: &DialBinding) -> Option<&SourceBinding> {
    binding
        .sources
        .iter()
        .find(|source| source.sink == Sink::Needle)
        .or(binding.sources.first())
}

/// Executes a sensors command; only `run` and `init` resolve and contact a target.
pub fn execute(
    args: SensorsArgs,
    target: impl FnOnce() -> Result<Target, CommandError>,
    timeout: Duration,
    stop: &AtomicBool,
) -> Result<Value, CommandError> {
    if let Some(kind) = args.source {
        config::offered(kind).map_err(CommandError::validation)?;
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
            dial,
            sensor,
            global,
            source: number,
            name,
            input,
        } => {
            // Two optional positionals: with --global the first one is the sensor.
            let (dial, sensor) = match (global, dial, sensor) {
                (true, Some(_), Some(_)) => {
                    return Err(CommandError::validation(
                        "--global takes no dial",
                    ));
                }
                (true, first, second) => (None, first.or(second)),
                (false, Some(dial), sensor) => (
                    Some(dial_ref(&dial).map_err(CommandError::validation)?),
                    sensor,
                ),
                (false, None, _) => {
                    return Err(CommandError::validation(
                        "give a dial, or --global",
                    ));
                }
            };
            let mut config = Config::load_or_default(&path)?;
            let kind = args.source.unwrap_or(config.source);
            let (input, scale) = input.resolve(sensor, &config, kind)?;
            let rebind = |mut binding: DialBinding| {
                let source = match source_at(&binding, number, true)? {
                    None => SourceBinding::new(
                        input.clone(),
                        scale.unwrap_or(ScaleSetting::Current),
                    ),
                    Some(old) => {
                        let mut settings = old.settings;
                        // A command's timeout means nothing to another kind of input.
                        if !input.may_run_command() {
                            settings.timeout = None;
                        }
                        // A preset source keeps its range unless one is given.
                        let kept = old.preset.map(|_| old.scale);
                        SourceBinding {
                            input: input.clone(),
                            scale: scale
                                .or(kept)
                                .unwrap_or(ScaleSetting::Current),
                            settings,
                            ..old.clone()
                        }
                    }
                };
                put(&mut binding, number, source);
                Ok(binding)
            };
            match dial {
                Some(dial) => {
                    let binding = entry_or_new(&config, &dial, name)?;
                    save_one(&path, &mut config, rebind(binding)?)
                }
                None => {
                    let dials = Dials {
                        dial: None,
                        global: true,
                    };
                    let names = dials.select(&config, |_| true, "dials")?;
                    edit_each(&path, &mut config, true, names, |_, binding| {
                        rebind(binding)
                    })
                }
            }
        }
        SensorsCommand::Unbind { dials, source } => {
            let mut config = Config::load_or_default(&path)?;
            let names = dials.select(
                &config,
                |dial| source.is_none_or(|number| dial.sources.len() >= number),
                "dial with that source",
            )?;
            if let Some(number) = source {
                return edit_each(
                    &path,
                    &mut config,
                    dials.global,
                    names,
                    |_, mut binding| {
                        source_at(&binding, number, false)?;
                        binding.sources.remove(number - 1);
                        Ok(binding)
                    },
                );
            }
            for name in &names {
                config.remove(name);
            }
            config_store::save(&path, &config)?;
            Ok(if dials.global {
                json!({"config": path, "removed": names})
            }
            else {
                json!({"config": path, "removed": names[0]})
            })
        }
        SensorsCommand::Source(SourceCommand::Add {
            dial,
            sensor,
            sink,
            options,
            name,
            input,
        }) => {
            let mut config = Config::load_or_default(&path)?;
            let kind = args.source.unwrap_or(config.source);
            let sink = options.sink(sink)?;
            let (input, scale) = input.resolve(sensor, &config, kind)?;
            let mut binding = entry_or_new(&config, &dial, name)?;
            binding.sources.push(SourceBinding {
                sink,
                ..SourceBinding::new(
                    input,
                    scale.unwrap_or(ScaleSetting::Current),
                )
            });
            save_one(&path, &mut config, binding)
        }
        SensorsCommand::Source(SourceCommand::Remove { dial, source }) => {
            let mut config = Config::load_or_default(&path)?;
            let mut binding = entry(&config, &dial)?.clone();
            source_at(&binding, source, false)?;
            binding.sources.remove(source - 1);
            save_one(&path, &mut config, binding)
        }
        SensorsCommand::Source(SourceCommand::Sink {
            dial,
            source,
            sink,
            options,
        }) => {
            let mut config = Config::load_or_default(&path)?;
            let sink = options.sink(sink)?;
            let mut binding = entry(&config, &dial)?.clone();
            source_at(&binding, source, false)?;
            binding.sources[source - 1].sink = sink;
            save_one(&path, &mut config, binding)
        }
        SensorsCommand::Settings {
            dials,
            source,
            values,
        } => {
            let mut config = Config::load_or_default(&path)?;
            let names = dials.select(
                &config,
                |dial| dial.sources.len() >= source.unwrap_or(1),
                match source {
                    Some(_) => "dial with that source",
                    None => "dial with a source",
                },
            )?;
            edit_each(
                &path,
                &mut config,
                dials.global,
                names,
                |_, mut binding| {
                    match source {
                        None => values.apply(&mut binding.settings),
                        Some(number) => {
                            source_at(&binding, number, false)?;
                            values.apply(
                                &mut binding.sources[number - 1].settings,
                            );
                        }
                    }
                    Ok(binding)
                },
            )
        }
        SensorsCommand::Name { dial, name } => {
            let mut config = Config::load_or_default(&path)?;
            let binding = entry(&config, &dial)?.clone();
            if let Some(taken) =
                config.named(&name).filter(|taken| taken.uid != binding.uid)
            {
                return Err(CommandError::validation(format!(
                    "the name {name} is taken by the entry for {}",
                    taken.uid
                )));
            }
            let old = binding.name.clone();
            let renamed = DialBinding { name, ..binding };
            let saved = describe(&renamed);
            // The name [uids] gives the dial moves with it.
            if let Some(uid) = config.uids.remove(&old) {
                config.uids.insert(renamed.name.clone(), uid);
            }
            config.replace(&old, renamed);
            config_store::save(&path, &config)?;
            Ok(json!({"config": path, "renamed": old, "binding": saved}))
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
            let names = dials.select(&config, |_| true, "dials")?;
            edit_each(&path, &mut config, dials.global, names, |_, binding| {
                Ok(DialBinding {
                    backlight: backlight.clone(),
                    ..binding
                })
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
            let names = dials.select(&config, |_| true, "dials")?;
            // The sensors are consulted only for what was not given, and only
            // when some selected dial defaults from a sensor.
            let reads_sensor = names.iter().any(|name| {
                config
                    .named(name)
                    .and_then(face_source)
                    .is_some_and(|source| source.input.sensor().is_some())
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
            edit_each(
                &path,
                &mut config,
                dials.global,
                names,
                |config, binding| {
                    let face = if off {
                        None
                    }
                    else {
                        // Commands and files have no label or quantity to default from.
                        let sensor = face_source(&binding)
                            .and_then(|source| source.input.sensor());
                        let reading = match (sensor, readings.as_ref()) {
                        (Some(id), Some(readings)) => Some(readings.iter().find(|reading| &reading.id == id)
                            .ok_or_else(|| CommandError::validation(format!("sensor {id} is not reported now; pass --template, or --title and --unit")))?),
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
                        Some(face.with_danger_zone(danger_zone).with_layout(
                            config.base_layout(),
                            binding.face.as_ref().map_or_else(
                                LayoutPatch::default,
                                Face::overrides,
                            ),
                        )?)
                    };
                    Ok(DialBinding { face, ..binding })
                },
            )
        }
        SensorsCommand::Layout(LayoutArgs {
            dial: Some(dial),
            reset,
            values,
            ..
        }) => {
            let mut config = Config::load_or_default(&path)?;
            let mut binding = entry(&config, &dial)?.clone();
            let face = binding.face.clone().ok_or_else(|| CommandError::validation(format!("dial {} has no generated face; enable it with `vu1ctl sensors face {}`", binding.name, binding.name)))?;
            let overrides = if reset {
                LayoutPatch::default()
            }
            else {
                face.overrides()
            }
            .merge(values);
            binding.face =
                Some(face.with_layout(config.base_layout(), overrides)?);
            save_one(&path, &mut config, binding)
        }
        SensorsCommand::Layout(LayoutArgs {
            dial: None,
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
            source: number,
            off,
            window,
            settle,
            min_zoom,
            start_around,
            aim,
            ceiling,
        } => {
            let mut config = Config::load_or_default(&path)?;
            let names = dials.select(
                &config,
                |dial| dial.sources.len() >= number,
                "dial with that source",
            )?;
            let given = |source: &SourceBinding| {
                source.preset.and_then(Preset::auto_range)
            };
            // Without a preset's, the default min_zoom is a tenth of the
            // source's span; a ±10 % range only has one once it has been read.
            let samples = if !off && min_zoom.is_none() {
                let wanted: Vec<_> = names
                    .iter()
                    .filter_map(|name| config.named(name))
                    .filter_map(|dial| {
                        dial.sources
                            .get(number - 1)
                            .filter(|source| {
                                given(source).is_none()
                                    && source.scale == ScaleSetting::Current
                            })
                            .map(|source| (dial, source))
                    })
                    .collect();
                sample_sources(
                    &config,
                    &mut Source::from_config(
                        &config,
                        args.source.unwrap_or(config.source),
                    ),
                    wanted,
                )
            }
            else {
                BTreeMap::new()
            };
            edit_each(
                &path,
                &mut config,
                dials.global,
                names,
                |_, mut binding| {
                    let source = source_at(&binding, number, false)?
                        .expect("an existing source");
                    let given = given(source);
                    let auto_range = if off {
                        None
                    }
                    else {
                        let min_zoom = match min_zoom
                            .or(given.map(|given| given.min_zoom()))
                        {
                            Some(min_zoom) => min_zoom,
                            None => {
                                let scale = current_scale(source, &samples)
                                .map_err(|reason| {
                                    CommandError::validation(format!(
                                        "dial {} source {number}: no range to size min_zoom from ({reason}); pass --min-zoom",
                                        binding.name
                                    ))
                                })?;
                                let span = (scale.max() - scale.min()).abs();
                                Span::try_make(span / 10.0).map_err(|_| {
                                CommandError::validation(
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
                    binding.sources[number - 1].auto_range = auto_range;
                    Ok(binding)
                },
            )
        }
        SensorsCommand::Preview { dials, output } => {
            let config = Config::load(&path)?;
            let kind = args.source.unwrap_or(config.source);
            let draws = |dial: &DialBinding| {
                dial.face.is_some()
                    || dial
                        .sources
                        .iter()
                        .any(|source| source.sink.is_display())
            };
            let names = dials.select(
                &config,
                draws,
                "dial with a face or a bar, arc or number source",
            )?;
            let selected: Vec<&DialBinding> =
                names.iter().filter_map(|name| config.named(name)).collect();
            if let [dial] = selected[..]
                && !draws(dial)
            {
                return Err(CommandError::validation(format!(
                    "dial {} draws nothing: give it a face with `vu1ctl sensors face {}`, or a bar, arc or number source",
                    dial.name, dial.name
                )));
            }
            let samples = sample_sources(
                &config,
                &mut Source::from_config(&config, kind),
                selected.iter().flat_map(|dial| {
                    dial.sources.iter().map(move |source| (*dial, source))
                }),
            );
            let mut written = Vec::with_capacity(selected.len());
            for binding in selected {
                let readings = readings(binding, &samples);
                let shown = binding.shown(&values(binding, &readings));
                let picture = Picture {
                    face: binding.face.clone(),
                    layout: binding
                        .face
                        .as_ref()
                        .map_or_else(|| config.base_layout(), Face::layout),
                    scale: shown.scale,
                    critical: binding.critical.clone(),
                    marks: shown.marks,
                };
                let png = picture.render()?;
                let file = if dials.global {
                    per_dial_path(&output, binding.name.as_str())
                }
                else {
                    output.clone()
                };
                fs::write(&file, &png).map_err(|error| {
                    CommandError::new(
                        "storage",
                        format!("{}: {error}", file.display()),
                    )
                })?;
                let errors: Vec<_> = readings
                    .iter()
                    .enumerate()
                    .filter_map(|(index, reading)| {
                        reading.as_ref().err().map(
                            |error| json!({"source": index + 1, "error": error}),
                        )
                    })
                    .collect();
                written.push(json!({"name": binding.name, "uid": binding.uid, "output": file, "bytes": png.len(),
                    "min": shown.scale.map(|scale| scale.min()), "max": shown.scale.map(|scale| scale.max()), "errors": errors}));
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
            let mut sensors = Source::from_config(&config, kind);
            let samples = sample_sources(
                &config,
                &mut sensors,
                config.dials.iter().flat_map(|dial| {
                    dial.sources.iter().map(move |source| (dial, source))
                }),
            );
            let bindings: Vec<_> = config
                .dials
                .iter()
                .map(|binding| {
                    let readings = readings(binding, &samples);
                    let values = values(binding, &readings);
                    let shown = binding.shown(&values);
                    let (percent, color) =
                        binding.evaluate(shown.needle, config.defaults);
                    let sources: Vec<_> = binding
                        .sources
                        .iter()
                        .zip(readings)
                        .zip(values)
                        .enumerate()
                        .map(|(index, ((source, reading), (value, scale)))| {
                            let mut entry = describe_source(source);
                            entry["index"] = json!(index + 1);
                            entry["input"] =
                                json!(sensors.describe(&source.input));
                            entry["value"] = json!(value);
                            entry["error"] = json!(reading.err());
                            entry["min"] =
                                json!(scale.map(|scale| scale.min()));
                            entry["max"] =
                                json!(scale.map(|scale| scale.max()));
                            entry["percent"] =
                                json!(scale.zip(value).and_then(
                                    |(scale, value)| { scale.percent(value) }
                                ));
                            entry
                        })
                        .collect();
                    let mut entry = describe(binding);
                    entry["percent"] = json!(percent);
                    entry["color"] = json!(color);
                    entry["sources"] = json!(sources);
                    entry
                })
                .collect();
            Ok(
                json!({"source": kind, "config": path, "defaults": {"backlight": config.defaults.backlight, "value": config.defaults.value, "auto_range_aim": config.default_aim}, "backoff": {"enabled": config.backoff, "initial_ms": config.backoff_initial.count(), "max_ms": config.backoff_max.count()}, "unconfigured": config.unconfigured.name(), "bindings": bindings}),
            )
        }
        SensorsCommand::Preset {
            dial,
            preset,
            source: number,
            sensor,
            interface,
            sum_interfaces,
            icons,
            name,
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
                (None, None) => preset.input().ok_or_else(|| {
                    CommandError::validation(preset.missing())
                })?,
                (Some(_), Some(_)) => {
                    return Err(CommandError::validation(
                        "give --sensor or --interface, not both",
                    ));
                }
            };
            let binding = entry_or_new(&config, &dial, name)?;
            let binding = finish(with_preset(
                &config,
                binding,
                number,
                preset,
                input,
                icons,
            )?)?;
            // What the preset finds here, for the record; another machine may differ.
            let mut sensors = Source::from_config(&config, kind);
            let input = &binding.sources[number - 1].input;
            if let Input::Detected(preset) = input {
                sensors.detect([*preset]);
            }
            let mut saved = describe(&binding);
            saved["sources"][number - 1]["input"] =
                json!(sensors.describe(input));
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
            let output = Output::open(target()?, timeout)?;
            let mut listed = output.listed();
            output.close()?;
            // Dials with an entry first, in file order; the rest follow in bus order.
            let resolution =
                config.resolve(&listed.iter().map(|&(_, uid)| uid).collect());
            listed.sort_by_key(|&(index, uid)| {
                let order = resolution.order(uid);
                (order.is_none(), order, index)
            });
            if slots.len() > listed.len() {
                return Err(CommandError::validation(format!(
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
                return Err(CommandError::validation(format!(
                    "nothing saved; {}",
                    failures.join("; ")
                )));
            }
            let mut described: Vec<_> = listed
                .iter()
                .map(|(index, uid)| {
                    json!({"order": null, "index": index, "uid": uid, "name": null, "preset": null, "input": null})
                })
                .collect();
            for (index, uid, preset, input) in assigned {
                // The entry driving the dial, when one does, else a new one.
                let binding = match resolution.entry(uid) {
                    Some(entry) => config.dials[entry].clone(),
                    None => DialBinding::new(
                        preset_entry_name(&config, uid, preset),
                        DialMatch::Uid(uid),
                    ),
                };
                let binding = finish(with_preset(
                    &config,
                    binding,
                    1,
                    preset,
                    input,
                    icons,
                )?)?;
                if let Some(entry) = described
                    .iter_mut()
                    .find(|entry| entry["index"] == index.raw())
                {
                    entry["name"] = json!(binding.name);
                    entry["preset"] = json!(preset.name());
                    entry["input"] =
                        json!(source.describe(&binding.sources[0].input));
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
            no_reload,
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
            let mode = if once {
                stream::Mode::Once
            }
            else {
                stream::Mode::Continuous { reload: !no_reload }
            };
            stream::run(
                &path,
                args.source,
                target()?,
                timeout,
                mode,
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
) -> Result<(), CommandError> {
    check_listed(&Source::from_config(config, kind).list()?, kind, sensor)
}

/// Fails unless `readings` from the `kind` source hold `sensor` exactly once.
fn check_listed(
    readings: &[Reading],
    kind: SourceKind,
    sensor: &SensorId,
) -> Result<(), CommandError> {
    let found = readings
        .iter()
        .filter(|reading| reading.id == *sensor)
        .count();
    match found {
        0 => Err(CommandError::validation(format!(
            "sensor {sensor} is not reported by the {} source; see `vu1ctl sensors list --all`",
            source_name(kind)
        ))),
        1 => Ok(()),
        _ => Err(CommandError::validation(format!(
            "sensor {sensor} is ambiguous: {found} chips share that name"
        ))),
    }
}

type Samples = BTreeMap<Input, Result<SensorValue, String>>;

/// A reading, or why there is none, of each of `sources` (with its dial),
/// each input read once.
fn sample_sources<'a>(
    config: &Config,
    sensors: &mut Source,
    sources: impl IntoIterator<Item = (&'a DialBinding, &'a SourceBinding)>,
) -> Samples {
    super::sample(
        sensors,
        sources.into_iter().map(|(dial, source)| {
            let settings = dial.settings_of(source);
            (&source.input, settings.debug(), config.timeout(settings))
        }),
    )
}

fn reading_of(
    samples: &Samples,
    input: &Input,
) -> Result<SensorValue, String> {
    samples
        .get(input)
        .cloned()
        .unwrap_or_else(|| Err(format!("{input} was not read")))
}

/// Each of `binding`'s sources' reading in `samples`, in order.
fn readings(
    binding: &DialBinding,
    samples: &Samples,
) -> Vec<Result<SensorValue, String>> {
    binding
        .sources
        .iter()
        .map(|source| reading_of(samples, &source.input))
        .collect()
}

/// Each source's value and the scale it gives, for `DialBinding::shown`.
fn values(
    binding: &DialBinding,
    readings: &[Result<SensorValue, String>],
) -> Vec<(Option<SensorValue>, Option<Scale>)> {
    binding
        .sources
        .iter()
        .zip(readings)
        .map(|(source, reading)| {
            let value = reading.as_ref().ok().copied();
            (value, source.scale_for(value))
        })
        .collect()
}

/// The source's scale now: the fixed one, or from its reading in `samples`.
fn current_scale(
    source: &SourceBinding,
    samples: &Samples,
) -> Result<Scale, String> {
    let reading = reading_of(samples, &source.input);
    match (source.scale_for(reading.clone().ok()), reading) {
        (Some(scale), _) => Ok(scale),
        (None, Err(reason)) => Err(reason),
        (None, Ok(value)) => Err(format!(
            "{} reads {value}, which gives no ±10 % range",
            source.input
        )),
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

/// The settings that are set, by their `vu1.toml` keys.
fn describe_settings(settings: Settings) -> Value {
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
    } = settings;
    let mut object = Map::new();
    if let Some(debug) = debug {
        object.insert("debug".into(), json!(debug));
    }
    if let Some(interval) = poll_interval {
        object.insert("poll_interval_ms".into(), json!(interval.count()));
    }
    if let Some(timeout) = timeout {
        object.insert("timeout_ms".into(), json!(timeout.count()));
    }
    if let Some(interval) = redraw_interval {
        object.insert("redraw_interval_ms".into(), json!(interval.count()));
    }
    if let Some(delta) = delta {
        object.insert("delta".into(), json!(delta));
    }
    if let Some(average) = average {
        object.insert("average_ms".into(), json!(average.count()));
    }
    if let Some(backoff) = backoff {
        object.insert("backoff".into(), json!(backoff));
    }
    if let Some(initial) = backoff_initial {
        object.insert("backoff_initial_ms".into(), json!(initial.count()));
    }
    if let Some(max) = backoff_max {
        object.insert("backoff_max_ms".into(), json!(max.count()));
    }
    Value::Object(object)
}

fn describe_sink(sink: &Sink) -> Value {
    match sink {
        Sink::Needle => json!({"kind": sink.kind()}),
        Sink::Bar {
            thickness,
            range,
            curve,
        } => {
            json!({"kind": sink.kind(), "thickness": thickness, "range": range, "curve": curve})
        }
        Sink::Arc {
            thickness,
            gap,
            label,
            range,
            curve,
            ..
        } => {
            json!({"kind": sink.kind(), "thickness": thickness, "gap": gap, "label": label, "range": range, "curve": curve})
        }
        Sink::Number {
            x,
            y,
            size,
            decimals,
            suffix,
        } => {
            json!({"kind": sink.kind(), "x": x, "y": y, "size": size.name(), "decimals": decimals, "suffix": suffix})
        }
    }
}

fn describe_source(source: &SourceBinding) -> Value {
    let (min, max) = match source.scale {
        ScaleSetting::Fixed(scale) => (Some(scale.min()), Some(scale.max())),
        ScaleSetting::Current => (None, None),
    };
    let auto_range = source.auto_range.map(|auto| json!({"window_ms": auto.window().count(), "settle_ms": auto.settle().count(), "min_zoom": auto.min_zoom(), "start_around": auto.start_around(), "aim": auto.aim(), "ceiling": auto.ceiling()}));
    json!({"input": source.input.to_string(), "preset": source.preset.map(Preset::name), "min": min, "max": max,
        "auto_range": auto_range, "settings": describe_settings(source.settings), "sink": describe_sink(&source.sink)})
}

fn describe(binding: &DialBinding) -> Value {
    let face = binding.face.as_ref().map(|face| json!({"template": face.template().name(), "title": face.title(), "unit": face.unit(), "danger_zone": face.danger_zone(),
        "layout": describe_layout(face.layout()), "layout_set": face.overrides()}));
    json!({"name": binding.name, "uid": binding.uid, "settings": describe_settings(binding.settings),
        "backlight": describe_backlight(&binding.backlight), "face": face, "critical": binding.critical, "value": binding.value,
        "sources": binding.sources.iter().map(describe_source).collect::<Vec<_>>()})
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
    let text = text.trim();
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

fn parse_window(text: &str) -> Result<WindowMillis, String> {
    WindowMillis::try_make(parse_duration(text)?).map_err(|_| {
        format!("`{text}` is not an auto-range time from 1s to 24h")
    })
}
