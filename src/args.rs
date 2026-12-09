//! clap value parsers whose errors name what the value should be and write
//! ranges the way `--help` does (0–100), instead of a type's own message.
use std::ffi::OsStr;
use std::fmt;
use std::ops::RangeInclusive;
use std::str::FromStr;
use std::time::Duration;

use clap::builder::{
    PossibleValue,
    TypedValueParser,
};

use crate::sensors::matching::{
    DialMatch,
    DialRef,
};
use crate::serial::backlight::{
    ColorChannel,
    Rgb,
};
use crate::serial::device::DialUid;
use crate::serial::easing::PeriodMillis;
use crate::serial::needle::Percent;
use crate::server::config::ConfigMillis;

/// A parser for a whole number in `range`, wrapped by `make`. The error names
/// `what` (e.g. "a percentage") and the range, as `--help` writes it.
pub fn whole<R, T, E>(
    what: &'static str,
    range: RangeInclusive<R>,
    make: fn(R) -> Result<T, E>,
) -> impl Fn(&str) -> Result<T, String> + Clone + Send + Sync + 'static
where
    R: FromStr + PartialOrd + fmt::Display + Copy + Send + Sync + 'static,
    T: 'static,
    E: 'static,
{
    move |text| {
        text.trim()
            .parse()
            .ok()
            .filter(|value| range.contains(value))
            .and_then(|value| make(value).ok())
            .ok_or_else(|| {
                format!(
                    "`{text}` is not {what}: give a whole number {}–{}",
                    range.start(),
                    range.end()
                )
            })
    }
}

/// `text` as a needle percentage, 0–100.
pub fn percent(text: &str) -> Result<Percent, String> {
    whole(
        "a percentage",
        Percent::MIN.raw()..=Percent::MAX.raw(),
        Percent::try_make,
    )(text)
}

/// `text` as a backlight channel, 0–255.
pub fn color_channel(text: &str) -> Result<ColorChannel, String> {
    whole("a colour channel", 0..=255, ColorChannel::try_make)(text)
}

/// `text` as a daemon or hub timeout: whole milliseconds, 1–300000.
pub fn timeout_millis(text: &str) -> Result<Duration, String> {
    whole(
        "a timeout in milliseconds",
        1..=300_000,
        ConfigMillis::try_from_count,
    )(text)
    .map(Duration::from)
}

/// `text` as an easing period: whole milliseconds, 0–4294967295.
pub fn period_millis(text: &str) -> Result<Duration, String> {
    whole(
        "an easing period in milliseconds",
        0..=u64::from(u32::MAX),
        PeriodMillis::try_from_count,
    )(text)
    .map(Duration::from)
}

/// `text` as a dial UID.
pub fn dial_uid(text: &str) -> Result<DialUid, String> {
    text.trim().parse().map_err(|_| {
        format!(
            "`{text}` is not a dial UID: give its 24 hexadecimal characters, as `vu1ctl dial list` shows them"
        )
    })
}

/// `text` as the dial of a `[[dial]]` entry's `uid`: a UID or a UID pattern
/// with `*`.
pub fn dial_match(text: &str) -> Result<DialMatch, String> {
    text.trim().parse().map_err(|_| {
        format!(
            "`{text}` is not a dial: give its 24 hexadecimal characters as `vu1ctl dial list` shows them, or a pattern of them with `*`"
        )
    })
}

/// `text` as a configured dial: its name, UID or UID pattern.
pub fn dial_ref(text: &str) -> Result<DialRef, String> {
    text.parse()
}

/// The colour names `parse_color` accepts, with their red, green and blue.
pub const COLORS: [(&str, [u8; 3]); 11] = [
    (
        "off",
        [
            0,
            0,
            0,
        ],
    ),
    (
        "black",
        [
            0,
            0,
            0,
        ],
    ),
    (
        "white",
        [
            255,
            255,
            255,
        ],
    ),
    (
        "red",
        [
            255,
            0,
            0,
        ],
    ),
    (
        "green",
        [
            0,
            255,
            0,
        ],
    ),
    (
        "blue",
        [
            0,
            0,
            255,
        ],
    ),
    (
        "yellow",
        [
            255,
            255,
            0,
        ],
    ),
    (
        "cyan",
        [
            0,
            255,
            255,
        ],
    ),
    (
        "magenta",
        [
            255,
            0,
            255,
        ],
    ),
    (
        "orange",
        [
            255,
            128,
            0,
        ],
    ),
    (
        "purple",
        [
            128,
            0,
            255,
        ],
    ),
];

/// A colour name from `COLORS` in any case, or exactly three `R,G,B` channels
/// 0–255; surrounding spaces are ignored.
pub fn parse_color(text: &str) -> Result<Rgb, String> {
    let text = text.trim();
    let channels: Option<Vec<u8>> = match COLORS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(text))
    {
        Some((_, channels)) => Some(channels.to_vec()),
        None => text
            .split(',')
            .map(|part| part.trim().parse().ok())
            .collect(),
    };
    match channels.as_deref() {
        Some(
            &[
                red,
                green,
                blue,
            ],
        ) => Ok(Rgb {
            red: ColorChannel::make(red),
            green: ColorChannel::make(green),
            blue: ColorChannel::make(blue),
        }),
        _ => Err(format!(
            "`{text}` is not a colour: give a name ({}) or R,G,B with each channel 0–255",
            COLORS.map(|(name, _)| name).join(", ")
        )),
    }
}

/// `parse` that offers the colour names to shell completion and help, while
/// accepting everything `parse` accepts.
#[derive(Clone)]
pub struct ColorNames<F>(pub F);
impl<F, T> TypedValueParser for ColorNames<F>
where
    F: Fn(&str) -> Result<T, String> + Clone + Send + Sync + 'static,
    T: Clone + Send + Sync + 'static,
{
    type Value = T;
    fn parse_ref(
        &self,
        command: &clap::Command,
        arg: Option<&clap::Arg>,
        value: &OsStr,
    ) -> Result<T, clap::Error> {
        self.0.parse_ref(command, arg, value)
    }
    fn possible_values(
        &self
    ) -> Option<Box<dyn Iterator<Item = PossibleValue> + '_>> {
        Some(Box::new(
            COLORS.iter().map(|(name, _)| PossibleValue::new(*name)),
        ))
    }
}
