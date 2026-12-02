//! Per-dial binding maths: reading → needle percent, percent → backlight colour,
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

use super::face::Face;
use super::input::Input;
use super::matching::DialMatch;
use super::preset::Preset;
use super::range::AutoRange;
use crate::serial::backlight::Rgb;
use crate::serial::needle::Percent;
use crate::server::rpc::RpcError;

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
        self.min.raw() <= value && value <= self.max.raw()
    }
}
impl FromStr for CriticalRange {
    type Err = RpcError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let invalid = || {
            RpcError::validation(format!(
                "critical range {text:?}: expected min..max with finite numbers and min <= max"
            ))
        };
        if text.contains("...") {
            return Err(invalid());
        }
        let (min, max) = text.split_once("..").ok_or_else(invalid)?;
        let number = |text: &str| {
            text.trim()
                .parse::<f64>()
                .ok()
                .and_then(|value| SensorValue::try_make(value).ok())
        };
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
    ) -> Result<Self, RpcError> {
        if min == max {
            return Err(RpcError::validation(format!(
                "scale min and max must differ (both are {min})"
            )));
        }
        if !(max - min).is_finite() {
            return Err(RpcError::validation(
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
    ) -> Result<Self, RpcError> {
        if rules.is_empty() {
            return Err(RpcError::validation(
                "backlight rules need at least one rule",
            ));
        }
        if let Some(pair) =
            rules.windows(2).find(|pair| pair[0].up_to >= pair[1].up_to)
        {
            return Err(RpcError::validation(format!(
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
    /// The `[[dial]]` entry's `uid`: a dial's UID, a UID pattern or an alias.
    pub uid: DialMatch,
    /// Prints input diagnostics and the computed needle percentage.
    pub debug: bool,
    /// What the needle shows, and on which scale.
    pub input: Option<(Input, ScaleSetting)>,
    pub backlight: Backlight,
    /// Generated background labelled with the active scale.
    pub face: Option<Face>,
    /// Sensor-value intervals whose arc sections use white ticks on black.
    pub critical: Arc<[CriticalRange]>,
    /// Rescales the needle (and face) to recent readings; it starts from the dial's scale.
    pub auto_range: Option<AutoRange>,
    /// Reads the input at most once per interval instead of every tick.
    pub poll_interval: Option<PollInterval>,
    /// Deadline of the input's command; `None` takes `Config::command_timeout`.
    pub timeout: Option<CommandTimeout>,
    /// Needle percentage of a dial without an input; `None` takes the default.
    pub value: Option<Percent>,
    /// The preset the dial's settings start from; what equals the preset's is
    /// left out of `vu1.toml`.
    pub preset: Option<Preset>,
}
impl DialBinding {
    pub fn new(
        uid: impl Into<DialMatch>,
        input: Option<(Input, ScaleSetting)>,
        backlight: Backlight,
    ) -> Result<Self, RpcError> {
        let uid = uid.into();
        if input.is_none() && matches!(backlight, Backlight::Rules { .. }) {
            return Err(RpcError::validation(format!(
                "dial {uid}: backlight rules need a bound input"
            )));
        }
        Ok(Self {
            uid,
            debug: false,
            input,
            backlight,
            face: None,
            critical: Arc::from([]),
            auto_range: None,
            poll_interval: None,
            timeout: None,
            value: None,
            preset: None,
        })
    }
    pub fn with_debug(
        mut self,
        debug: bool,
    ) -> Self {
        self.debug = debug;
        self
    }
    pub fn with_critical(
        mut self,
        critical: Arc<[CriticalRange]>,
    ) -> Self {
        self.critical = critical;
        self
    }
    /// A preset dial always reads an input: the preset's or its own.
    pub fn with_preset(
        mut self,
        preset: Option<Preset>,
    ) -> Result<Self, RpcError> {
        if let (Some(preset), None) = (preset, &self.input) {
            return Err(RpcError::validation(format!(
                "dial {}: preset {} needs an input",
                self.uid,
                preset.name()
            )));
        }
        self.preset = preset;
        Ok(self)
    }
    /// A face's labels come from the scale, so it needs a bound input.
    pub fn with_face(
        mut self,
        face: Option<Face>,
    ) -> Result<Self, RpcError> {
        if face.is_some() && self.input.is_none() {
            return Err(RpcError::validation(format!(
                "dial {}: a generated face needs a bound input",
                self.uid
            )));
        }
        self.face = face;
        Ok(self)
    }
    pub fn with_auto_range(
        mut self,
        auto_range: Option<AutoRange>,
    ) -> Result<Self, RpcError> {
        if auto_range.is_some() && self.input.is_none() {
            return Err(RpcError::validation(format!(
                "dial {}: auto-range needs a bound input",
                self.uid
            )));
        }
        self.auto_range = auto_range;
        Ok(self)
    }
    pub fn with_poll_interval(
        mut self,
        poll_interval: Option<PollInterval>,
    ) -> Result<Self, RpcError> {
        if poll_interval.is_some() && self.input.is_none() {
            return Err(RpcError::validation(format!(
                "dial {}: a poll interval needs a bound input",
                self.uid
            )));
        }
        self.poll_interval = poll_interval;
        Ok(self)
    }
    /// A timeout bounds a command, so it needs an input that may run one.
    pub fn with_timeout(
        mut self,
        timeout: Option<CommandTimeout>,
    ) -> Result<Self, RpcError> {
        if timeout.is_some()
            && !self
                .input
                .as_ref()
                .is_some_and(|(input, _)| input.may_run_command())
        {
            return Err(RpcError::validation(format!(
                "dial {}: a timeout needs an input that runs a command",
                self.uid
            )));
        }
        self.timeout = timeout;
        Ok(self)
    }
    /// A fixed needle percentage stands in for a reading, so it excludes an input.
    pub fn with_value(
        mut self,
        value: Option<Percent>,
    ) -> Result<Self, RpcError> {
        if let (Some(_), Some((input, _))) = (value, &self.input) {
            return Err(RpcError::validation(format!(
                "dial {} is bound to {input}; unbind it first",
                self.uid
            )));
        }
        self.value = value;
        Ok(self)
    }
    /// The scale for `value`: the fixed one, or for a dial without fixed bounds
    /// ±10 % of `value` (`None` without a reading).
    pub fn scale_for(
        &self,
        value: Option<SensorValue>,
    ) -> Option<Scale> {
        let (_, setting) = self.input.as_ref()?;
        match setting {
            ScaleSetting::Fixed(scale) => Some(*scale),
            ScaleSetting::Current => value.and_then(Scale::around),
        }
    }
    /// Needle percent and backlight colour: from `value` on `scale` for a dial with
    /// an input (the automatic range passes its active scale here, otherwise
    /// `scale_for`), else the dial's own value or the default one.
    pub fn evaluate_with(
        &self,
        scale: Option<Scale>,
        value: Option<SensorValue>,
        defaults: Defaults,
    ) -> (Option<Percent>, Option<Rgb>) {
        let percent = match self.input {
            Some(_) => scale
                .zip(value)
                .and_then(|(scale, value)| scale.percent(value)),
            None => self.value.or(defaults.value),
        };
        (percent, self.backlight.color(percent, defaults.backlight))
    }
}
