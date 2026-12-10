//! Per-dial binding maths: each source's reading → its sink (the needle's
//! percent or a mark on the display), the needle's percent → backlight colour,
//! with the configuration's defaults for what a dial does not set itself.
#![allow(
    clippy::manual_range_contains,
    reason = "typekin's duration serde modules check their domain bounds by hand"
)]
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use serde::{
    Deserialize,
    Serialize,
};

use super::face::{
    Column,
    Decimals,
    Face,
    FaceText,
    Gap,
    Mark,
    Row,
    Side,
    TextSize,
    Thickness,
    decimals,
    gap,
    thickness,
};
use super::input::Input;
use super::matching::{
    DialMatch,
    EntryName,
};
use super::preset::Preset;
use super::range::AutoRange;
use crate::control::error::CommandError;
use crate::serial::backlight::Rgb;
use crate::serial::needle::{
    Percent,
    percent,
};

/// A finite sensor reading in its quantity's unit. The difference of two
/// readings is a plain `f64`, which may overflow to infinity.
#[typekin::point(
    domain = f64::MIN..=f64::MAX,
    error = SensorValueError,
    produce = f64,
    with = [serde, display, self_friend_rel],
)]
pub struct SensorValue(f64);

/// A closed interval in the sensor's unit, written as `min..max` in the file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CriticalRange {
    min: SensorValue,
    max: SensorValue,
}
impl CriticalRange {
    pub fn contains(
        &self,
        value: f64,
    ) -> bool {
        self.min <= value && value <= self.max
    }
}
impl FromStr for CriticalRange {
    type Err = CommandError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let invalid = || {
            CommandError::validation(format!(
                "critical range {text:?}: expected min..max with finite numbers and min <= max"
            ))
        };
        if text.contains("...") {
            return Err(invalid());
        }
        let (min, max) = text.split_once("..").ok_or_else(invalid)?;
        let number = |text: &str| text.trim().parse::<SensorValue>().ok();
        let (min, max) = (
            number(min).ok_or_else(invalid)?,
            number(max).ok_or_else(invalid)?,
        );
        if min > max {
            return Err(invalid());
        }
        Ok(Self { min, max })
    }
}
impl fmt::Display for CriticalRange {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        write!(f, "{}..{}", self.min, self.max)
    }
}
impl Serialize for CriticalRange {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}
impl<'de> Deserialize<'de> for CriticalRange {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D
    ) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// Least time between two reads of a dial's input: whole milliseconds, 1 s to
/// a day. In between, the dial keeps showing its last reading.
#[typekin::duration(
    unit = millis,
    domain = 1_000..=86_400_000,
    error = PollIntervalError,
    with = [serde, display],
)]
pub struct PollInterval(Duration);

/// How long a dial's input command may run: whole milliseconds, 100 ms to a
/// minute. Unlike `sensors_timeout_ms`, the tick does not shorten it.
#[typekin::duration(
    unit = millis,
    domain = 100..=60_000,
    error = CommandTimeoutError,
    with = [serde, display],
)]
pub struct CommandTimeout(Duration);

/// Least time between two redraws a display sink causes: whole milliseconds,
/// up to a day; 0 redraws as soon as the delta allows.
#[typekin::duration(
    unit = millis,
    domain = 0..=86_400_000,
    error = RedrawIntervalError,
    with = [serde, display],
)]
pub struct RedrawInterval(Duration);

/// Redraw interval of a display sink that sets none, nor its dial.
pub const DEFAULT_REDRAW_INTERVAL: Duration = Duration::from_secs(5);

/// Time constant of the exponential moving average a sink shows instead of
/// the latest reading, as `top`'s load averages: whole milliseconds, up to a
/// day; 0 shows each reading as it comes.
#[typekin::duration(
    unit = millis,
    domain = 0..=86_400_000,
    error = AverageTimeError,
    with = [serde, display],
)]
pub struct AverageTime(Duration);

/// `average` moved towards `value` by an exponential moving average with time
/// constant `tau`, `elapsed` after it last moved: `value` counts as held over
/// that time, so how often it is fed does not change the result. After `tau`
/// it has made 63 % of a step, after 3 `tau` 95 %.
pub fn moving_average(
    average: SensorValue,
    value: SensorValue,
    elapsed: Duration,
    tau: Duration,
) -> SensorValue {
    let decay = -elapsed.as_secs_f64() / tau.as_secs_f64();
    // A weighted mean of two finite values; only rounding at the edge of
    // f64's range can leave it, and then the reading wins.
    SensorValue::try_make(
        average.raw() * decay.exp() - value.raw() * decay.exp_m1(),
    )
    .unwrap_or(value)
}

/// A wait of exponential backoff: whole milliseconds, 100 ms to a day.
#[typekin::duration(
    unit = millis,
    domain = 100..=86_400_000,
    error = BackoffDelayError,
    with = [serde, display],
)]
pub struct BackoffDelay(Duration);

/// How a failing source's input is read again: `initial` after its first
/// failed read, each further wait twice the last, at most `max` (never below
/// `initial`). A successful read starts over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Backoff {
    pub initial: BackoffDelay,
    pub max: BackoffDelay,
}
impl Backoff {
    /// What a configuration that sets none of it uses: on, from 1 s to 1 min.
    pub const DEFAULT_INITIAL: BackoffDelay = backoff_delay!(1_000);
    pub const DEFAULT_MAX: BackoffDelay = backoff_delay!(60_000);
    /// The wait after `failures` failed reads in a row, at least 1.
    pub fn delay(
        self,
        failures: u32,
    ) -> Duration {
        let initial = self.initial.get();
        initial
            .saturating_mul(1 << failures.saturating_sub(1).min(31))
            .min(self.max.get())
            .max(initial)
    }
}

/// How far a reading must move from the one its sink shows before the sink
/// takes it; smaller moves are ignored. Written as a number in the reading's
/// unit, or as `"N%"` of the source's range.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Delta {
    /// In the reading's unit: finite, not negative.
    Absolute(f64),
    /// Percent of the source's range, 0 to 100.
    Percent(f64),
}
impl Delta {
    pub fn absolute(value: f64) -> Result<Self, String> {
        if value.is_finite() && value >= 0.0 {
            Ok(Self::Absolute(value))
        }
        else {
            Err(format!("delta {value} must be a finite number, at least 0"))
        }
    }
    pub fn percent(value: f64) -> Result<Self, String> {
        if (0.0..=100.0).contains(&value) {
            Ok(Self::Percent(value))
        }
        else {
            Err(format!("delta {value}% must be within 0–100 %"))
        }
    }
    /// The least move that counts, in the reading's unit, on `scale`; a
    /// percentage of no scale (a source without a range yet) is 0.
    pub fn threshold(
        self,
        scale: Option<Scale>,
    ) -> f64 {
        match (self, scale) {
            (Self::Absolute(value), _) => value,
            (Self::Percent(percent), Some(scale)) => {
                percent / 100.0 * (scale.max() - scale.min()).abs()
            }
            (Self::Percent(_), None) => 0.0,
        }
    }
}
impl FromStr for Delta {
    type Err = String;
    fn from_str(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let number = |digits: &str| {
            digits.trim().parse::<f64>().map_err(|_| {
                format!(
                    "`{text}` is not a delta: give a number in the reading's unit, e.g. 2.5, or a percentage of the range, e.g. 5%"
                )
            })
        };
        match text.strip_suffix('%') {
            Some(digits) => Self::percent(number(digits)?),
            None => Self::absolute(number(text)?),
        }
    }
}
impl fmt::Display for Delta {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        match self {
            Self::Absolute(value) => write!(f, "{value}"),
            Self::Percent(percent) => write!(f, "{percent}%"),
        }
    }
}
impl Serialize for Delta {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match self {
            Self::Absolute(value) => serializer.serialize_f64(*value),
            Self::Percent(_) => serializer.collect_str(self),
        }
    }
}
impl<'de> Deserialize<'de> for Delta {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D
    ) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = Delta;
            fn expecting(
                &self,
                f: &mut fmt::Formatter<'_>,
            ) -> fmt::Result {
                f.write_str("a number or a percentage such as \"5%\"")
            }
            fn visit_f64<E: serde::de::Error>(
                self,
                value: f64,
            ) -> Result<Delta, E> {
                Delta::absolute(value).map_err(E::custom)
            }
            fn visit_i64<E: serde::de::Error>(
                self,
                value: i64,
            ) -> Result<Delta, E> {
                self.visit_f64(value as f64)
            }
            fn visit_u64<E: serde::de::Error>(
                self,
                value: u64,
            ) -> Result<Delta, E> {
                self.visit_f64(value as f64)
            }
            fn visit_str<E: serde::de::Error>(
                self,
                text: &str,
            ) -> Result<Delta, E> {
                text.parse().map_err(E::custom)
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

/// Settings a dial's sources inherit from it unless they set their own.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Settings {
    /// Log the input's output and the readings and sinks it drives.
    pub debug: Option<bool>,
    /// Read the input at most once per interval instead of every tick.
    pub poll_interval: Option<PollInterval>,
    /// Deadline of the input's command; unset, `Config::command_timeout`.
    pub timeout: Option<CommandTimeout>,
    /// Least time between two redraws a display sink causes; unset,
    /// `DEFAULT_REDRAW_INTERVAL`.
    pub redraw_interval: Option<RedrawInterval>,
    /// Least move of the reading its sink takes; unset, any change.
    pub delta: Option<Delta>,
    /// Time constant of the moving average its sink shows; unset or 0, the
    /// latest reading.
    pub average: Option<AverageTime>,
    /// Whether a failing input is read again with backoff; unset, the
    /// configuration's `backoff`.
    pub backoff: Option<bool>,
    /// First and longest backoff wait; unset, the configuration's.
    pub backoff_initial: Option<BackoffDelay>,
    pub backoff_max: Option<BackoffDelay>,
}
impl Settings {
    /// These settings, with `inherited` filling in what they leave unset.
    pub fn or(
        self,
        inherited: Self,
    ) -> Self {
        Self {
            debug: self.debug.or(inherited.debug),
            poll_interval: self.poll_interval.or(inherited.poll_interval),
            timeout: self.timeout.or(inherited.timeout),
            redraw_interval: self.redraw_interval.or(inherited.redraw_interval),
            delta: self.delta.or(inherited.delta),
            average: self.average.or(inherited.average),
            backoff: self.backoff.or(inherited.backoff),
            backoff_initial: self.backoff_initial.or(inherited.backoff_initial),
            backoff_max: self.backoff_max.or(inherited.backoff_max),
        }
    }
    pub fn debug(&self) -> bool {
        self.debug.unwrap_or(false)
    }
    pub fn redraw_interval(&self) -> Duration {
        self.redraw_interval
            .map_or(DEFAULT_REDRAW_INTERVAL, RedrawInterval::get)
    }
    /// The least move that counts on `scale`; 0 lets any change through.
    pub fn threshold(
        &self,
        scale: Option<Scale>,
    ) -> f64 {
        self.delta.map_or(0.0, |delta| delta.threshold(scale))
    }
    /// Time constant of the moving average the sink shows, `None` when it
    /// shows the latest reading.
    pub fn average(&self) -> Option<Duration> {
        self.average
            .map(AverageTime::get)
            .filter(|tau| !tau.is_zero())
    }
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Depth of a bar that sets none.
pub const BAR_THICKNESS: Thickness = thickness!(8);
/// Depth of an arc that sets none, and its distance from the scale.
pub const ARC_THICKNESS: Thickness = thickness!(4);
pub const ARC_GAP: Gap = gap!(3);
/// Lettering of a number that sets none.
pub const NUMBER_SIZE: TextSize = TextSize::Large;
pub const NUMBER_DECIMALS: Decimals = decimals!(0);

/// The range a bar or an arc spans.
#[derive(
    clap::ValueEnum,
    Serialize,
    Deserialize,
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
)]
#[serde(rename_all = "snake_case")]
pub enum MarkRange {
    /// Its source's own range.
    #[default]
    Own,
    /// The needle's current range, as the face labels it: full at its end or
    /// beyond, following it as it rescales.
    Needle,
}

/// How a bar or an arc maps its reading's place in its range to its length.
/// `sqrt` and `log` stretch the low end, so small readings stay visible on a
/// wide range while its end still fills it.
#[derive(
    clap::ValueEnum,
    Serialize,
    Deserialize,
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
)]
#[serde(rename_all = "snake_case")]
pub enum Curve {
    /// In proportion: 25 % of the range draws 25 %.
    #[default]
    Linear,
    /// The square root: 4 % of the range draws 20 %, 25 % draws 50 %.
    Sqrt,
    /// Logarithmic over two decades: 1 % of the range draws 15 %, 10 % draws
    /// 52 %, 100 % draws 100 %.
    Log,
}
impl Curve {
    /// The percentage `value` draws on `scale`, clamped to its ends; `None`
    /// for NaN.
    pub fn percent(
        self,
        scale: Scale,
        value: SensorValue,
    ) -> Option<Percent> {
        let fraction = || {
            ((value - scale.min()) / (scale.max() - scale.min()))
                .clamp(0.0, 1.0)
        };
        match self {
            Self::Linear => scale.percent(value),
            Self::Sqrt => Percent::from_f64_clamped(fraction().sqrt() * 100.0),
            Self::Log => Percent::from_f64_clamped(
                (99.0 * fraction()).ln_1p() / 100f64.ln() * 100.0,
            ),
        }
    }
}

/// Where a source's reading shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Sink {
    /// The dial's needle, at the reading's percentage of the source's range.
    #[default]
    Needle,
    /// A black bar along the face's scale (see `Mark::Bar`).
    Bar {
        thickness: Thickness,
        range: MarkRange,
        curve: Curve,
    },
    /// A progress arc inside or outside the face's scale, with a `label`
    /// following it when not empty (see `Mark::Arc`).
    Arc {
        side: Side,
        thickness: Thickness,
        gap: Gap,
        label: FaceText,
        range: MarkRange,
        curve: Curve,
    },
    /// The reading as text at a place on the display, rounded to `decimals`
    /// decimals and followed by `suffix`.
    Number {
        x: Column,
        y: Row,
        size: TextSize,
        decimals: Decimals,
        suffix: FaceText,
    },
}
impl Sink {
    /// Whether it draws on the display, so a change redraws the picture.
    pub fn is_display(&self) -> bool {
        !matches!(self, Self::Needle)
    }
    /// The range a bar or an arc spans; a number has none.
    pub fn range(&self) -> MarkRange {
        match self {
            Self::Bar { range, .. } | Self::Arc { range, .. } => *range,
            Self::Needle | Self::Number { .. } => MarkRange::Own,
        }
    }
    /// How a bar or an arc draws its reading along its range; a number has
    /// no length.
    pub fn curve(&self) -> Curve {
        match self {
            Self::Bar { curve, .. } | Self::Arc { curve, .. } => *curve,
            Self::Needle | Self::Number { .. } => Curve::Linear,
        }
    }
    /// The `sink` table's `kind`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Needle => "needle",
            Self::Bar { .. } => "bar",
            Self::Arc {
                side: Side::Inside, ..
            } => "arc_below",
            Self::Arc {
                side: Side::Outside,
                ..
            } => "arc_above",
            Self::Number { .. } => "number",
        }
    }
    /// What a display sink draws for `value` on `scale`: None for the needle,
    /// and for a bar or an arc without a range.
    pub fn mark(
        &self,
        value: SensorValue,
        scale: Option<Scale>,
    ) -> Option<Mark> {
        match self {
            Self::Needle => None,
            Self::Bar {
                thickness, curve, ..
            } => Some(Mark::Bar {
                thickness: *thickness,
                percent: curve.percent(scale?, value)?,
            }),
            Self::Arc {
                side,
                thickness,
                gap,
                label,
                curve,
                ..
            } => Some(Mark::Arc {
                side: *side,
                thickness: *thickness,
                gap: *gap,
                percent: curve.percent(scale?, value)?,
                label: label.clone(),
            }),
            Self::Number {
                x,
                y,
                size,
                decimals,
                suffix,
            } => Some(Mark::Number {
                x: *x,
                y: *y,
                size: *size,
                text: format!("{}{suffix}", number(value.raw(), *decimals)),
            }),
        }
    }
    /// What a display sink draws without a usable reading: an arc stays,
    /// empty; a bar is empty anyway and a number has nothing to show.
    pub fn unread_mark(&self) -> Option<Mark> {
        match self {
            Self::Arc {
                side,
                thickness,
                gap,
                label,
                ..
            } => Some(Mark::Arc {
                side: *side,
                thickness: *thickness,
                gap: *gap,
                percent: percent!(0),
                label: label.clone(),
            }),
            Self::Needle | Self::Bar { .. } | Self::Number { .. } => None,
        }
    }
}

/// `value` with `decimals` decimals, rounded half away from zero; no `-` on a
/// value that rounds to zero.
fn number(
    value: f64,
    decimals: Decimals,
) -> String {
    let decimals = usize::from(decimals.raw());
    let factor = 10f64.powi(decimals as i32);
    let rounded = (value * factor).round() / factor;
    // `+ 0.0` turns -0.0 into 0.0.
    format!("{:.decimals$}", rounded + 0.0)
}

/// One of a dial's sources: an input on a scale, and where its reading shows.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceBinding {
    pub input: Input,
    pub scale: ScaleSetting,
    /// The preset the source's settings start from; what equals the preset's is
    /// left out of `vu1.toml`.
    pub preset: Option<Preset>,
    /// Rescales the source to recent readings; it starts from `scale`.
    pub auto_range: Option<AutoRange>,
    /// Its own settings; what it leaves unset comes from its dial.
    pub settings: Settings,
    pub sink: Sink,
}
impl SourceBinding {
    /// `input` on `scale` driving the needle, with no settings of its own.
    pub fn new(
        input: Input,
        scale: ScaleSetting,
    ) -> Self {
        Self {
            input,
            scale,
            preset: None,
            auto_range: None,
            settings: Settings::default(),
            sink: Sink::Needle,
        }
    }
    /// The scale for `value`: the fixed one, or ±10 % of `value` (`None`
    /// without a reading).
    pub fn scale_for(
        &self,
        value: Option<SensorValue>,
    ) -> Option<Scale> {
        match self.scale {
            ScaleSetting::Fixed(scale) => Some(scale),
            ScaleSetting::Current => value.and_then(Scale::around),
        }
    }
    /// The auto-range settings with the preset's start margin and ceiling and
    /// `default_aim` filled in where they set none.
    pub fn auto_range_with(
        &self,
        default_aim: Option<Percent>,
    ) -> Option<AutoRange> {
        self.auto_range.map(|settings| {
            settings
                .start_around_or(self.preset.map(Preset::start_around))
                .ceiling_or(self.preset.and_then(Preset::ceiling))
                .aim_or(default_aim)
        })
    }
    fn check(&self) -> Result<(), String> {
        if self.settings.timeout.is_some() && !self.input.may_run_command() {
            return Err(format!(
                "{}: a timeout needs an input that runs a command",
                self.input
            ));
        }
        Ok(())
    }
}

/// Linear map of a reading onto 0–100 %. `min > max` is an inverted scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scale {
    min: SensorValue,
    max: SensorValue,
}
impl Scale {
    pub fn new(
        min: SensorValue,
        max: SensorValue,
    ) -> Result<Self, CommandError> {
        if min == max {
            return Err(CommandError::validation(format!(
                "scale min and max must differ (both are {min})"
            )));
        }
        if !(max - min).is_finite() {
            return Err(CommandError::validation(
                "scale span max - min must be a finite number",
            ));
        }
        Ok(Self { min, max })
    }
    pub fn min(&self) -> SensorValue {
        self.min
    }
    pub fn max(&self) -> SensorValue {
        self.max
    }
    /// `round((value - min) / (max - min) * 100)` clamped to 0..=100 (half away from zero);
    /// out-of-scale readings pin the needle at an end. `None` for NaN.
    pub fn percent(
        &self,
        value: SensorValue,
    ) -> Option<Percent> {
        Percent::from_f64_clamped(
            (value - self.min) / (self.max - self.min) * 100.0,
        )
    }

    /// ±10 % of `value` around it, for a dial without fixed bounds, widened to whole
    /// numbers whose span is a multiple of 4, so the numbers on the 25 %, 50 % and
    /// 75 % ticks are whole too: 42.6 gives 37–49 (40, 43, 46). `None` when the span
    /// is empty (a reading of 0) or not finite.
    pub fn around(value: SensorValue) -> Option<Self> {
        let value = value.raw();
        let margin = value.abs() * 0.1;
        let (low, high) = ((value - margin).floor(), (value + margin).ceil());
        let span = ((high - low) / 4.0).ceil() * 4.0;
        // The start that keeps the reading nearest the middle while still covering
        // `low..high`.
        let low = (value - span / 2.0).round().max(high - span).min(low);
        Self::new(
            SensorValue::try_make(low).ok()?,
            SensorValue::try_make(low + span).ok()?,
        )
        .ok()
    }
}

/// Where a dial's scale comes from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScaleSetting {
    /// The `min` and `max` given in the configuration.
    Fixed(Scale),
    /// ±10 % of the input's first reading (see `Scale::around`).
    Current,
}

/// "When the dial shows at most `up_to` %, use `color`."
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rule {
    pub up_to: Percent,
    pub color: Rgb,
}

/// Settings a dial uses when it has none of its own: `default_backlight` and
/// `default_value` in `vu1.toml`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Defaults {
    /// Colour of every dial whose backlight inherits.
    pub backlight: Option<Rgb>,
    /// Needle of every dial with neither an input nor a value of its own.
    pub value: Option<Percent>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum Backlight {
    /// The default backlight, if one is set.
    #[default]
    Inherit,
    /// Never send a colour, even when a default is set.
    None,
    /// Always send this colour.
    Fixed(Rgb),
    /// First rule (ascending) whose `up_to` ≥ the percent, else `fallback`, else nothing.
    Rules {
        rules: Vec<Rule>,
        fallback: Option<Rgb>,
    },
}
impl Backlight {
    pub fn rules(
        rules: Vec<Rule>,
        fallback: Option<Rgb>,
    ) -> Result<Self, CommandError> {
        if rules.is_empty() {
            return Err(CommandError::validation(
                "backlight rules need at least one rule",
            ));
        }
        if let Some(pair) =
            rules.windows(2).find(|pair| pair[0].up_to >= pair[1].up_to)
        {
            return Err(CommandError::validation(format!(
                "backlight rule limits must be strictly ascending ({} is followed by {})",
                pair[0].up_to, pair[1].up_to
            )));
        }
        Ok(Self::Rules { rules, fallback })
    }
    /// `DesiredBacklight`/`FindThreshold` from `app/`; with rules and no reading,
    /// nothing is sent. An inheriting backlight takes `default`.
    pub fn color(
        &self,
        percent: Option<Percent>,
        default: Option<Rgb>,
    ) -> Option<Rgb> {
        match self {
            Self::Inherit => default,
            Self::None => None,
            Self::Fixed(color) => Some(*color),
            Self::Rules { rules, fallback } => {
                let percent = percent?;
                rules
                    .iter()
                    .find(|rule| rule.up_to >= percent)
                    .map(|rule| rule.color)
                    .or(*fallback)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DialBinding {
    /// The `[[dial]]` entry's `name`, which logs and the command line use.
    pub name: EntryName,
    /// The `[[dial]]` entry's `uid`: a dial's UID or a UID pattern.
    pub uid: DialMatch,
    /// What the sources inherit; `debug` also logs the dial's own evaluation.
    pub settings: Settings,
    /// In file order: the last needle source with a reading drives the needle,
    /// and later marks draw over earlier ones.
    pub sources: Vec<SourceBinding>,
    /// Rules follow the needle's percentage.
    pub backlight: Backlight,
    /// Generated background labelled with the needle's scale.
    pub face: Option<Face>,
    /// Sensor-value intervals whose arc sections use white ticks on black.
    pub critical: Arc<[CriticalRange]>,
    /// Needle percentage of a dial without a needle source; `None` takes the
    /// default.
    pub value: Option<Percent>,
}
impl DialBinding {
    /// Dial `uid` named `name`, with no sources and the inherited backlight.
    pub fn new(
        name: EntryName,
        uid: DialMatch,
    ) -> Self {
        Self {
            name,
            uid,
            settings: Settings::default(),
            sources: Vec::new(),
            backlight: Backlight::Inherit,
            face: None,
            critical: Arc::from([]),
            value: None,
        }
    }
    /// Fails when settings contradict each other; messages start with the
    /// dial's name.
    pub fn checked(self) -> Result<Self, CommandError> {
        let invalid = |message: String| {
            Err(CommandError::validation(format!(
                "dial {}: {message}",
                self.name
            )))
        };
        for (index, source) in self.sources.iter().enumerate() {
            if let Err(message) = source.check() {
                return invalid(format!("source {}: {message}", index + 1));
            }
        }
        let needle = self.has_needle();
        if !needle && matches!(self.backlight, Backlight::Rules { .. }) {
            return invalid("backlight rules need a needle source".into());
        }
        if needle && self.value.is_some() {
            return invalid(
                "value is for a dial without a needle source".into(),
            );
        }
        if !needle
            && self
                .sources
                .iter()
                .any(|source| source.sink.range() == MarkRange::Needle)
        {
            return invalid(
                "a bar or arc on the needle's range needs a needle source"
                    .into(),
            );
        }
        if self.sources.is_empty() {
            let inherited = Settings {
                debug: None,
                ..self.settings
            };
            if !inherited.is_empty() {
                return invalid(
                    "poll_interval_ms, timeout_ms, redraw_interval_ms, delta, average_ms and the backoff keys need a source"
                        .into(),
                );
            }
        }
        if self.settings.timeout.is_some()
            && !self
                .sources
                .iter()
                .any(|source| source.input.may_run_command())
        {
            return invalid(
                "a timeout needs a source whose input runs a command".into(),
            );
        }
        Ok(self)
    }
    /// Whether some source drives the needle.
    pub fn has_needle(&self) -> bool {
        self.sources
            .iter()
            .any(|source| source.sink == Sink::Needle)
    }
    /// What `source` uses: its own settings over the dial's.
    pub fn settings_of(
        &self,
        source: &SourceBinding,
    ) -> Settings {
        source.settings.or(self.settings)
    }
    /// Whether the dial logs its own evaluation.
    pub fn debug(&self) -> bool {
        self.settings.debug()
    }
    /// What the dial shows from each source's value and scale, in the order
    /// of `sources`: the needle's percent and the scale labelling the face
    /// from the last needle source with a value, and the marks of the display
    /// sources in order, drawn empty without a value or range. A mark on the
    /// needle's range uses that scale instead of its source's.
    pub fn shown(
        &self,
        values: &[(Option<SensorValue>, Option<Scale>)],
    ) -> Shown {
        let mut shown = Shown::default();
        for (source, &(value, scale)) in self.sources.iter().zip(values) {
            if source.sink == Sink::Needle
                && let Some(value) = value
            {
                shown.needle = scale.and_then(|scale| scale.percent(value));
                shown.scale = scale;
            }
        }
        for (source, &(value, scale)) in self.sources.iter().zip(values) {
            let sink = &source.sink;
            if !sink.is_display() {
                continue;
            }
            let scale = match sink.range() {
                MarkRange::Own => scale,
                MarkRange::Needle => shown.scale,
            };
            shown.marks.extend(
                value
                    .and_then(|value| sink.mark(value, scale))
                    .or_else(|| sink.unread_mark()),
            );
        }
        shown
    }
    /// Needle percent and backlight colour: `needle` (from the needle source
    /// driving it) on a dial with a needle source, else the dial's own value or
    /// the default one.
    pub fn evaluate(
        &self,
        needle: Option<Percent>,
        defaults: Defaults,
    ) -> (Option<Percent>, Option<Rgb>) {
        let percent = if self.has_needle() {
            needle
        }
        else {
            self.value.or(defaults.value)
        };
        (percent, self.backlight.color(percent, defaults.backlight))
    }
}

/// What a dial shows (see `DialBinding::shown`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shown {
    /// The needle source's percent; None without one with a value.
    pub needle: Option<Percent>,
    /// The needle source's scale, which labels the face.
    pub scale: Option<Scale>,
    pub marks: Vec<Mark>,
}
