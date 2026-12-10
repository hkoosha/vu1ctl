//! Shared reading types and libsensors' subfeature table (lib/sysfs.c, lib/sensors.h).
use std::fmt;
use std::str::FromStr;

use serde::{
    Deserialize,
    Deserializer,
    Serialize,
    Serializer,
};

use super::binding::SensorValue;
use crate::control::error::CommandError;

/// A libsensors chip name, e.g. `k10temp-pci-00c3`: 1..=128 printable ASCII
/// characters without '/' or '"'.
#[typekin::text(len = 1..=128, chars = ascii_graphic, forbid = ['/', '"'])]
pub struct ChipName(String);

/// A subfeature name libsensors' table recognizes, e.g. `temp1_input`.
#[typekin::text(valid = known_subfeature)]
pub struct SubfeatureName(String);
impl SubfeatureName {
    /// The name with its libsensors kind, when the table recognizes it.
    pub(crate) fn recognized(
        name: impl AsRef<str> + Into<String>
    ) -> Option<(Self, Kind)> {
        let kind = kind(name.as_ref())?;
        Some((Self::try_make(name.into()).ok()?, kind))
    }
}
fn known_subfeature(name: &str) -> bool {
    kind(name).is_some()
}

/// `CHIP/SUBFEATURE` with a libsensors chip name, e.g. `k10temp-pci-00c3/temp1_input`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SensorId {
    chip: ChipName,
    subfeature: SubfeatureName,
}
impl SensorId {
    pub fn new(
        chip: &str,
        subfeature: &str,
    ) -> Result<Self, CommandError> {
        let chip = ChipName::try_from_str(chip).map_err(|()| {
            CommandError::validation(format!(
                "invalid sensor chip name {chip:?}: expected 1..=128 printable ASCII characters without '/', whitespace or '\"'"
            ))
        })?;
        let subfeature = SubfeatureName::try_from_str(subfeature).map_err(|()| {
            CommandError::validation(format!(
                "unknown sensor subfeature {subfeature:?}: expected a libsensors name such as temp1_input"
            ))
        })?;
        Ok(Self::from_parts(chip, subfeature))
    }
    pub fn from_parts(
        chip: ChipName,
        subfeature: SubfeatureName,
    ) -> Self {
        Self { chip, subfeature }
    }
    pub fn chip(&self) -> &ChipName {
        &self.chip
    }
    pub fn subfeature(&self) -> &SubfeatureName {
        &self.subfeature
    }
}
impl fmt::Display for SensorId {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        write!(f, "{}/{}", self.chip, self.subfeature)
    }
}
impl FromStr for SensorId {
    type Err = CommandError;
    fn from_str(text: &str) -> Result<Self, CommandError> {
        let (chip, subfeature) = text.split_once('/').ok_or_else(|| {
            CommandError::validation(format!(
                "invalid sensor identifier {text:?}: expected CHIP/SUBFEATURE"
            ))
        })?;
        Self::new(chip, subfeature)
    }
}
impl Serialize for SensorId {
    fn serialize<S: Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}
impl<'de> Deserialize<'de> for SensorId {
    fn deserialize<D: Deserializer<'de>>(
        deserializer: D
    ) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(|e: CommandError| serde::de::Error::custom(e.message))
    }
}

/// libsensors' `sensors_quantity`, without UNKNOWN (every recognized subfeature has one).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Quantity {
    Voltage,
    Rpm,
    Temperature,
    Power,
    Interval,
    Energy,
    Current,
    Humidity,
    Pwm,
    Frequency,
    Boolean,
    None,
}
impl Quantity {
    /// `sensors_get_quantity_unit`.
    pub fn unit(self) -> &'static str {
        match self {
            Self::Voltage => "V",
            Self::Rpm => "RPM",
            Self::Temperature => "°C",
            Self::Power => "W",
            Self::Interval => "s",
            Self::Energy => "J",
            Self::Current => "A",
            Self::Humidity => "%RH",
            Self::Pwm => "%",
            Self::Frequency => "Hz",
            Self::Boolean | Self::None => "",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Subfeature {
    /// libsensors feature name (`get_feature_name`): the label fallback and `<feature>_label` stem.
    pub feature: String,
    pub quantity: Quantity,
    /// An input reading rather than a limit, alarm or setting.
    pub measurement: bool,
    /// Divisor from raw sysfs integers to the unit (`get_type_scaling`).
    pub scale: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Reading {
    pub id: SensorId,
    pub label: String,
    pub value: Option<SensorValue>,
    pub unit: &'static str,
    pub quantity: Quantity,
    pub measurement: bool,
}
impl Reading {
    pub(crate) fn new(
        id: SensorId,
        label: String,
        value: Option<SensorValue>,
        subfeature: &Subfeature,
    ) -> Self {
        Self {
            id,
            label,
            value,
            unit: subfeature.quantity.unit(),
            quantity: subfeature.quantity,
            measurement: subfeature.measurement,
        }
    }
}

// sensors_feature_type values used here (in = 0x00, intrusion = 0x11 and freq = 0x19 need no special case); the other numbered ones are in `hwmon`.
pub(crate) const PWM: u16 = 0x07;
pub(crate) const VID: u16 = 0x10;
pub(crate) const BEEP_ENABLE: u16 = 0x18;

// sensors_subfeature_type values: (feature type << 8) | index, bit 7 set for second-class subfeatures.
const TEMP_MATCHES: &[(&str, u16)] = &[
    ("input", 0x200),
    ("max", 0x201),
    ("max_hyst", 0x202),
    ("min", 0x203),
    ("min_hyst", 0x20b),
    ("crit", 0x204),
    ("crit_hyst", 0x205),
    ("lcrit", 0x206),
    ("lcrit_hyst", 0x20c),
    ("emergency", 0x207),
    ("emergency_hyst", 0x208),
    ("lowest", 0x209),
    ("highest", 0x20a),
    ("alarm", 0x280),
    ("min_alarm", 0x282),
    ("max_alarm", 0x281),
    ("crit_alarm", 0x283),
    ("emergency_alarm", 0x288),
    ("lcrit_alarm", 0x289),
    ("fault", 0x284),
    ("type", 0x285),
    ("offset", 0x286),
    ("beep", 0x287),
];
const IN_MATCHES: &[(&str, u16)] = &[
    ("input", 0x000),
    ("min", 0x001),
    ("max", 0x002),
    ("lcrit", 0x003),
    ("crit", 0x004),
    ("average", 0x005),
    ("lowest", 0x006),
    ("highest", 0x007),
    ("alarm", 0x080),
    ("min_alarm", 0x081),
    ("max_alarm", 0x082),
    ("lcrit_alarm", 0x084),
    ("crit_alarm", 0x085),
    ("beep", 0x083),
    ("rated_min", 0x008),
    ("rated_max", 0x009),
];
const FAN_MATCHES: &[(&str, u16)] = &[
    ("input", 0x100),
    ("min", 0x101),
    ("max", 0x102),
    ("div", 0x182),
    ("pulses", 0x184),
    ("alarm", 0x180),
    ("min_alarm", 0x185),
    ("max_alarm", 0x186),
    ("fault", 0x181),
    ("beep", 0x183),
];
const POWER_MATCHES: &[(&str, u16)] = &[
    ("average", 0x300),
    ("average_highest", 0x301),
    ("average_lowest", 0x302),
    ("input", 0x303),
    ("input_highest", 0x304),
    ("input_lowest", 0x305),
    ("cap", 0x306),
    ("cap_hyst", 0x307),
    ("cap_alarm", 0x382),
    ("alarm", 0x381),
    ("max", 0x308),
    ("min", 0x30a),
    ("min_alarm", 0x385),
    ("max_alarm", 0x383),
    ("crit", 0x309),
    ("lcrit", 0x30b),
    ("crit_alarm", 0x384),
    ("lcrit_alarm", 0x386),
    ("average_interval", 0x380),
    ("rated_min", 0x30c),
    ("rated_max", 0x30d),
];
const ENERGY_MATCHES: &[(&str, u16)] = &[("input", 0x400)];
const CURR_MATCHES: &[(&str, u16)] = &[
    ("input", 0x500),
    ("min", 0x501),
    ("max", 0x502),
    ("lcrit", 0x503),
    ("crit", 0x504),
    ("average", 0x505),
    ("lowest", 0x506),
    ("highest", 0x507),
    ("alarm", 0x580),
    ("min_alarm", 0x581),
    ("max_alarm", 0x582),
    ("lcrit_alarm", 0x584),
    ("crit_alarm", 0x585),
    ("beep", 0x583),
    ("rated_min", 0x508),
    ("rated_max", 0x509),
];
const HUMIDITY_MATCHES: &[(&str, u16)] = &[("input", 0x600)];
const PWM_MATCHES: &[(&str, u16)] = &[
    ("enable", 0x780),
    ("mode", 0x781),
    ("freq", 0x701),
];
const CPU_MATCHES: &[(&str, u16)] = &[("vid", 0x1000)];
const INTRUSION_MATCHES: &[(&str, u16)] = &[
    ("alarm", 0x1100),
    ("beep", 0x1101),
];
const FREQ_MATCHES: &[(&str, u16)] = &[("input", 0x1900)];
/// `matches[]` in the order libsensors tries them.
const MATCHES: &[(&str, &[(&str, u16)])] = &[
    ("temp", TEMP_MATCHES),
    ("in", IN_MATCHES),
    ("fan", FAN_MATCHES),
    ("cpu", CPU_MATCHES),
    ("power", POWER_MATCHES),
    ("curr", CURR_MATCHES),
    ("energy", ENERGY_MATCHES),
    ("intrusion", INTRUSION_MATCHES),
    ("humidity", HUMIDITY_MATCHES),
    ("freq", FREQ_MATCHES),
    ("pwm", PWM_MATCHES),
];
const PWM_IO: u16 = 0x700;

/// A recognized subfeature name: libsensors type code and channel number as written in the name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Kind {
    pub(crate) code: u16,
    pub(crate) number: u32,
}
impl Kind {
    pub(crate) fn feature_type(self) -> u16 {
        self.code >> 8
    }
}

/// `sensors_subfeature_get_type`, accepting only plain decimal channel numbers (sysfs never writes a sign or blanks).
pub(crate) fn kind(name: &str) -> Option<Kind> {
    if name == "beep_enable" {
        return Some(Kind {
            code: BEEP_ENABLE << 8,
            number: 0,
        });
    }
    for (prefix, table) in MATCHES {
        let Some(rest) = name.strip_prefix(prefix)
        else {
            continue;
        };
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            continue;
        }
        let number = rest[..digits].parse().ok()?;
        let tail = &rest[digits..];
        if tail.is_empty() {
            return (*prefix == "pwm").then_some(Kind {
                code: PWM_IO,
                number,
            });
        }
        let suffix = tail.strip_prefix('_')?;
        return table
            .iter()
            .find(|(s, _)| *s == suffix)
            .map(|&(_, code)| Kind { code, number });
    }
    None
}

/// `get_type_scaling`.
fn scaling(code: u16) -> f64 {
    match code {
        0x380 | 0x1000 | 0x286 => return 1000.0,
        PWM_IO => return 2.55,
        _ => {}
    }
    match code & 0xFF80 {
        0x000 | 0x200 | 0x500 | 0x600 => 1000.0,
        0x300 | 0x400 => 1_000_000.0,
        _ => 1.0,
    }
}

/// `sensors_get_subfeature_quantity`, except humidity: libsensors reports HUMIDITY_INPUT as
/// voltage although its own unit table has `%RH`; we use the humidity quantity.
fn quantity(code: u16) -> Quantity {
    match code {
        0x182 | 0x184 | 0x285 | 0x286 | 0x781 => return Quantity::None,
        0x380 => return Quantity::Interval,
        0x701 => return Quantity::Frequency,
        _ => {}
    }
    match code & 0xFF80 {
        0x080 | 0x180 | 0x280 | 0x380 | 0x580 | 0x780 | 0x1100 | 0x1800 => {
            Quantity::Boolean
        }
        0x1000 | 0x000 => Quantity::Voltage,
        0x100 => Quantity::Rpm,
        0x200 => Quantity::Temperature,
        0x300 => Quantity::Power,
        0x400 => Quantity::Energy,
        0x500 => Quantity::Current,
        0x600 => Quantity::Humidity,
        0x700 => Quantity::Pwm,
        _ => Quantity::Frequency, // 0x1900, the only remaining recognized group
    }
}

/// `get_feature_name`: up to the first '_' for most types; the first four bytes for pwm
/// (so libsensors names pwm10's feature "pwm1"); the whole name for cpuN_vid and beep_enable.
fn feature_name(
    name: &str,
    kind: Kind,
) -> String {
    match kind.feature_type() {
        PWM => name[..4].into(),
        VID | BEEP_ENABLE => name.into(),
        _ => name.split('_').next().unwrap_or(name).into(),
    }
}

/// Classify a subfeature name with libsensors' table.
pub fn classify(subfeature: &str) -> Option<Subfeature> {
    let kind = kind(subfeature)?;
    Some(describe(subfeature, kind))
}
pub(crate) fn describe(
    subfeature: &str,
    kind: Kind,
) -> Subfeature {
    let measurement = matches!(
        kind.code,
        0x000
            | 0x100
            | 0x200
            | 0x300
            | 0x303
            | 0x400
            | 0x500
            | 0x600
            | PWM_IO
            | 0x1900
            | 0x1000
    );
    Subfeature {
        feature: feature_name(subfeature, kind),
        quantity: quantity(kind.code),
        measurement,
        scale: scaling(kind.code),
    }
}
