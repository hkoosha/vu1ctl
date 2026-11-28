//! The `smc` source's portable half: AppleSMC key values, as the macOS host
//! reads them through IOKit, mapped to `CHIP/SUBFEATURE` readings.
//!
//! Temperature keys (`T…`) become `smc/temp<n>_input` and fan actual-speed
//! keys (`F<n>Ac`) `smc/fan<n>_input`, numbered from 1 per kind in sorted key
//! order. Every key of a kind with a numeric data type takes a number, so a key
//! whose value is implausible or unreadable leaves a gap instead of renumbering
//! the others; such a key gives no reading.
use std::collections::{
    BTreeMap,
    BTreeSet,
};
use std::ops::RangeInclusive;

use super::binding::SensorValue;
use super::reading::{
    ChipName,
    Reading,
    SensorId,
    Subfeature,
    SubfeatureName,
    describe,
};

/// One SMC key as read from AppleSMC: its four-character code, its
/// four-character data type (e.g. `sp78`, `flt `, `fpe2`) and its raw bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SmcValue {
    pub key: [u8; 4],
    pub data_type: [u8; 4],
    pub bytes: Vec<u8>,
}

/// The chip of every SMC reading.
pub const CHIP: &str = "smc";
/// Temperatures the SMC reports for sensors it drives, in °C; anything else,
/// and exactly 0 °C, is an unused channel or a sentinel.
const TEMPERATURES: RangeInclusive<f64> = -40.0..=150.0;
/// Fan speeds in RPM; a stopped fan reads 0.
const FAN_SPEEDS: RangeInclusive<f64> = 0.0..=20_000.0;

/// What well-known keys measure: Intel Macs, then Apple Silicon.
const DESCRIPTIONS: &[(&[u8; 4], &str)] = &[
    (b"TA0P", "ambient"),
    (b"TB0T", "battery"),
    (b"TB1T", "battery 1"),
    (b"TB2T", "battery 2"),
    (b"TC0D", "CPU die"),
    (b"TC0E", "CPU die (PECI)"),
    (b"TC0F", "CPU die (PECI)"),
    (b"TC0H", "CPU heatsink"),
    (b"TC0P", "CPU proximity"),
    (b"TC1C", "CPU core 1"),
    (b"TC2C", "CPU core 2"),
    (b"TC3C", "CPU core 3"),
    (b"TC4C", "CPU core 4"),
    (b"TCGC", "integrated GPU (PECI)"),
    (b"TG0D", "GPU die"),
    (b"TG0H", "GPU heatsink"),
    (b"TG0P", "GPU proximity"),
    (b"TH0P", "drive"),
    (b"TH0a", "drive"),
    (b"TH0b", "drive"),
    (b"TM0P", "memory proximity"),
    (b"TPCD", "platform controller hub die"),
    (b"TW0P", "wireless proximity"),
    (b"Ts0P", "palm rest"),
    (b"Ts1P", "palm rest"),
    (b"Tp01", "CPU core die"),
    (b"Tp05", "CPU core die"),
    (b"Tp09", "CPU core die"),
    (b"Tp0D", "CPU core die"),
    (b"Tp0H", "CPU core die"),
    (b"Tp0L", "CPU core die"),
    (b"Tp0P", "CPU core die"),
    (b"Tp0T", "CPU core die"),
    (b"Tp0X", "CPU core die"),
    (b"Tp0b", "CPU core die"),
    (b"Tp0f", "CPU core die"),
    (b"Tp0j", "CPU core die"),
    (b"Tg05", "GPU die"),
    (b"Tg0D", "GPU die"),
    (b"Tg0L", "GPU die"),
    (b"Tg0T", "GPU die"),
    (b"Tg0f", "GPU die"),
    (b"Tg0j", "GPU die"),
];

/// Whether `key` is one `readings` maps: a temperature or a fan's actual
/// speed. The host reads only these.
pub fn wanted(key: &[u8; 4]) -> bool {
    Kind::of(key).is_some()
}

/// The readings in `values`: temperatures, then fans, each in key order.
/// Keys `wanted` rejects, non-numeric data types and implausible or
/// undecodable values give none.
pub fn readings(values: &[SmcValue]) -> Vec<Reading> {
    channels(values)
        .into_iter()
        .filter_map(|channel| {
            Some(Reading::new(
                channel.id,
                channel.label,
                Some(channel.value?),
                &channel.subfeature,
            ))
        })
        .collect()
}

/// The values of the requested ids among `values`. Absent key = id not found;
/// None = the key exists but its value is implausible or undecodable.
pub fn sample(
    values: &[SmcValue],
    ids: &BTreeSet<SensorId>,
) -> BTreeMap<SensorId, Option<SensorValue>> {
    channels(values)
        .into_iter()
        .filter(|channel| ids.contains(&channel.id))
        .map(|channel| (channel.id, channel.value))
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Temperature,
    Fan,
}
impl Kind {
    fn of(key: &[u8; 4]) -> Option<Self> {
        if key[0] == b'T' {
            Some(Self::Temperature)
        }
        else if key[0] == b'F'
            && key[1].is_ascii_digit()
            && key[2..] == *b"Ac"
        {
            Some(Self::Fan)
        }
        else {
            None
        }
    }
    fn subfeature(
        self,
        number: u32,
    ) -> String {
        match self {
            Self::Temperature => format!("temp{number}_input"),
            Self::Fan => format!("fan{number}_input"),
        }
    }
    fn plausible(
        self,
        value: f64,
    ) -> bool {
        match self {
            Self::Temperature => TEMPERATURES.contains(&value) && value != 0.0,
            Self::Fan => FAN_SPEEDS.contains(&value),
        }
    }
}

/// How a data type encodes a number.
#[derive(Clone, Copy, Debug)]
enum Format {
    /// `sp<i><f>`: big-endian signed 16-bit fixed point with `f` fraction bits.
    Signed(u32),
    /// `fp<i><f>`: big-endian unsigned 16-bit fixed point with `f` fraction
    /// bits.
    Unsigned(u32),
    /// `flt `: a native (little-endian) `f32`.
    Float,
    /// `ui8 `, `ui16`, `ui32`: a big-endian unsigned integer of this many
    /// bytes.
    Integer(usize),
}
impl Format {
    fn of(data_type: &[u8; 4]) -> Option<Self> {
        let hex = |digit: u8| char::from(digit).to_digit(16);
        match data_type {
            b"flt " => Some(Self::Float),
            b"ui8 " => Some(Self::Integer(1)),
            b"ui16" => Some(Self::Integer(2)),
            b"ui32" => Some(Self::Integer(4)),
            _ => {
                let integer = hex(data_type[2])?;
                let fraction = hex(data_type[3])?;
                match (&data_type[..2], integer + fraction) {
                    (b"sp", 15) => Some(Self::Signed(fraction)),
                    (b"fp", 16) => Some(Self::Unsigned(fraction)),
                    _ => None,
                }
            }
        }
    }
    fn decode(
        self,
        bytes: &[u8],
    ) -> Option<f64> {
        match self {
            Self::Signed(fraction) => {
                let raw = i16::from_be_bytes(bytes.try_into().ok()?);
                Some(f64::from(raw) / f64::from(1u32 << fraction))
            }
            Self::Unsigned(fraction) => {
                let raw = u16::from_be_bytes(bytes.try_into().ok()?);
                Some(f64::from(raw) / f64::from(1u32 << fraction))
            }
            Self::Float => {
                Some(f64::from(f32::from_le_bytes(bytes.try_into().ok()?)))
            }
            Self::Integer(size) => (bytes.len() == size).then(|| {
                bytes
                    .iter()
                    .fold(0u32, |raw, byte| raw << 8 | u32::from(*byte))
                    .into()
            }),
        }
    }
}

/// A numbered key with its value, if plausible.
struct Channel {
    id: SensorId,
    label: String,
    value: Option<SensorValue>,
    subfeature: Subfeature,
}

fn channels(values: &[SmcValue]) -> Vec<Channel> {
    let mut keys: Vec<(Kind, &SmcValue, Format)> = values
        .iter()
        .filter_map(|value| {
            Some((Kind::of(&value.key)?, value, Format::of(&value.data_type)?))
        })
        .collect();
    keys.sort_by_key(|(kind, value, _)| (*kind, value.key));
    keys.dedup_by_key(|(_, value, _)| value.key);
    let chip = ChipName::try_from_str(CHIP).expect("smc is a valid chip name");
    let mut numbers = BTreeMap::new();
    keys.into_iter()
        .map(|(kind, value, format)| {
            let number = numbers.entry(kind).or_insert(0);
            *number += 1;
            let (name, recognized) =
                SubfeatureName::recognized(kind.subfeature(*number))
                    .expect("tempN_input and fanN_input are libsensors names");
            let subfeature = describe(&name, recognized);
            let reading = format
                .decode(&value.bytes)
                .filter(|reading| kind.plausible(*reading))
                .and_then(|reading| SensorValue::try_make(reading).ok());
            Channel {
                id: SensorId::from_parts(chip.clone(), name),
                label: label(&value.key),
                value: reading,
                subfeature,
            }
        })
        .collect()
}

/// `"<KEY> <description>"`, or the key alone when it is not well known.
fn label(key: &[u8; 4]) -> String {
    let code = String::from_utf8_lossy(key);
    match DESCRIPTIONS.iter().find(|(known, _)| *known == key) {
        Some((_, description)) => format!("{code} {description}"),
        None => code.into_owned(),
    }
}
