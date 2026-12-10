//! Generated dial backgrounds. Sensor faces keep the icon and, unless a title size
//! is set, the title artwork of the stock VU1 faces from `app/image_pack`
//! (embedded from `assets/faces`); everything else is drawn here: the title of
//! `blank` faces, the unit, a clock-face scale (a bold tick every 25 % and a thin
//! one every 5 %, all rising outward from one inner edge, plus the stock danger
//! zone wedge when kept) and the active range's numbers on the bold 25 %, 50 % and
//! 75 % ticks.
//! A [`Layout`] sets where each text sits, how large it is and the scale's size.
//! A [`Picture`] draws [`Mark`]s over the face, or over a blank display: bars
//! along the scale, progress arcs inside or beyond it, and numbers anywhere.
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use image::codecs::png::PngEncoder;
use image::{
    ExtendedColorType,
    ImageEncoder,
    ImageFormat,
};
use serde::{
    Deserialize,
    Serialize,
};

use super::binding::{
    CriticalRange,
    Scale,
};
use crate::control::error::CommandError;
use crate::serial::image::{
    HEIGHT,
    WIDTH,
};
use crate::serial::needle::Percent;

/// The stock face a generated background starts from.
#[derive(
    clap::ValueEnum,
    Serialize,
    Deserialize,
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    Default,
)]
#[serde(rename_all = "kebab-case")]
pub enum Template {
    #[default]
    Blank,
    CpuTemp,
    CpuLoad,
    GpuTemp,
    GpuLoad,
    FanSpeed,
}
impl Template {
    pub fn name(self) -> &'static str {
        match self {
            Self::Blank => "blank",
            Self::CpuTemp => "cpu-temp",
            Self::CpuLoad => "cpu-load",
            Self::GpuTemp => "gpu-temp",
            Self::GpuLoad => "gpu-load",
            Self::FanSpeed => "fan-speed",
        }
    }
    /// The stock artwork whose icon and title the face keeps; `blank` has none.
    fn png(self) -> Option<&'static [u8]> {
        match self {
            Self::Blank => None,
            Self::CpuTemp => {
                Some(include_bytes!("../../assets/faces/cpu-temp.png"))
            }
            Self::CpuLoad => {
                Some(include_bytes!("../../assets/faces/cpu-load.png"))
            }
            Self::GpuTemp => {
                Some(include_bytes!("../../assets/faces/gpu-temp.png"))
            }
            Self::GpuLoad => {
                Some(include_bytes!("../../assets/faces/gpu-load.png"))
            }
            Self::FanSpeed => {
                Some(include_bytes!("../../assets/faces/fan-speed.png"))
            }
        }
    }
    /// The title the stock face prints, redrawn in the face lettering when a title size is set.
    fn title(self) -> Option<&'static str> {
        match self {
            Self::Blank => None,
            Self::CpuTemp => Some("CPU TEMP"),
            Self::CpuLoad => Some("CPU LOAD"),
            Self::GpuTemp => Some("GPU TEMP"),
            Self::GpuLoad => Some("GPU LOAD"),
            Self::FanSpeed => Some("FAN SPEED"),
        }
    }
    /// The unit the stock face prints, redrawn in the face lettering.
    fn unit(self) -> Option<&'static str> {
        match self {
            Self::Blank => None,
            Self::CpuTemp | Self::GpuTemp => Some("DEGREES C"),
            Self::CpuLoad | Self::GpuLoad => Some("%"),
            Self::FanSpeed => Some("RPM"),
        }
    }
}

/// Characters the face lettering can draw, besides letters (drawn as capitals) and digits.
pub const SYMBOLS: &str = "space % ° . , ' - + / : ( ) _ # *";

/// Text in the face lettering: letters (drawn as capitals), digits and
/// [`SYMBOLS`]; empty text, the default, draws nothing.
#[typekin::text(
    valid = drawable -> Undrawable,
    message = "face text not drawable",
    error = FaceTextError,
    with = [serde, default_or_panic],
)]
pub struct FaceText(String);
impl FaceText {
    /// `text` as face lettering; the error names `field` and the first
    /// character the lettering cannot draw.
    pub fn parse(
        field: &str,
        text: &str,
    ) -> Result<Self, CommandError> {
        Self::try_from_str(text).map_err(|FaceTextError::Rejected(why)| {
            CommandError::validation(format!("face {field} {why}"))
        })
    }
}
/// Why text is not face lettering: the first character it cannot draw.
pub struct Undrawable(char);
impl fmt::Display for Undrawable {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        write!(
            f,
            "contains `{}`, which the face lettering cannot draw: use letters, digits and {SYMBOLS}",
            self.0
        )
    }
}
/// Both fonts draw the same characters, so the small one decides.
fn drawable(text: &str) -> Result<(), Undrawable> {
    match text
        .chars()
        .find(|c| *c != ' ' && TextSize::Small.style().glyph(*c).is_none())
    {
        Some(bad) => Err(Undrawable(bad)),
        None => Ok(()),
    }
}

/// Text sizes: the stock 5×7 lettering or its 6×9 size-up, at one or two pixels per dot.
#[derive(
    clap::ValueEnum, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq,
)]
pub enum TextSize {
    #[value(name = "5x7")]
    #[serde(rename = "5x7")]
    Small,
    #[value(name = "6x9")]
    #[serde(rename = "6x9")]
    Medium,
    #[value(name = "10x14")]
    #[serde(rename = "10x14")]
    Large,
    #[value(name = "12x18")]
    #[serde(rename = "12x18")]
    Huge,
}
impl TextSize {
    /// Smallest to largest.
    pub const ALL: [Self; 4] = [
        Self::Small,
        Self::Medium,
        Self::Large,
        Self::Huge,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Self::Small => "5x7",
            Self::Medium => "6x9",
            Self::Large => "10x14",
            Self::Huge => "12x18",
        }
    }
    /// Spacing measured from the stock numbers, units and titles.
    fn style(self) -> Style {
        match self {
            Self::Small => Style {
                font: FONT,
                scale: 1,
                gap: 2,
                space: 1,
            },
            Self::Medium => Style {
                font: UNIT_FONT,
                scale: 1,
                gap: 2,
                space: 2,
            },
            Self::Large => Style {
                font: FONT,
                scale: 2,
                gap: 3,
                space: 8,
            },
            Self::Huge => Style {
                font: UNIT_FONT,
                scale: 2,
                gap: 4,
                space: 8,
            },
        }
    }
}

/// A value, or `auto` to let the face place or size it; written as the value or `"auto"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OrAuto<T>(pub Option<T>);
impl<T: Serialize> Serialize for OrAuto<T> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match &self.0 {
            Some(value) => value.serialize(serializer),
            None => serializer.serialize_str("auto"),
        }
    }
}

/// A layout value that can be given outright as text.
pub trait Absolute: Sized {
    fn parse(text: &str) -> Result<Self, String>;
}

/// The top pixel row of a part of the face, on the 144-row display.
#[typekin::point(domain = 0..144, error = RowError, with = [serde, display])]
pub struct Row(u32);
/// Diameter in pixels of the scale's inner edge.
#[typekin::int(
    domain = 200..=450,
    error = ArcDiameterError,
    with = [serde, display],
)]
pub struct ArcDiameter(u32);
/// Length in pixels of the scale's ticks.
#[typekin::int(
    domain = 1..=60,
    error = TickLengthError,
    with = [serde, display],
)]
pub struct TickLength(u32);
/// The left pixel column of a part of the display, on its 200 columns.
#[typekin::point(
    domain = 0..200,
    error = ColumnError,
    without = lit_macro,
    with = [serde, display]
)]
pub struct Column(u32);
/// How deep a bar or arc mark is, in pixels.
#[typekin::int(domain = 1..=40, error = ThicknessError, with = [serde, display])]
pub struct Thickness(u32);
/// Pixels between the scale and an arc mark.
#[typekin::int(domain = 0..=40, error = GapError, with = [serde, display])]
pub struct Gap(u32);
/// Digits a number mark shows after the decimal point.
#[typekin::int(domain = 0..=6, error = DecimalsError, with = [serde, display])]
pub struct Decimals(u8);

/// Layout values in pixels: given outright as plain digits, moved by offsets.
trait Pixels: Copy + fmt::Display {
    fn pixels(self) -> u32;
    /// `pixels`, or a message naming the value and its range.
    fn from_pixels(pixels: u32) -> Result<Self, String>;
}
/// `Type "noun"`: messages write the range of the type's domain.
macro_rules! pixels {
    ($($name:ident $noun:literal),*) => {$(
        impl Pixels for $name {
            fn pixels(self) -> u32 {
                self.raw()
            }
            fn from_pixels(pixels: u32) -> Result<Self, String> {
                Self::try_make(pixels).map_err(|_| {
                    format!(
                        concat!($noun, " {} is outside {}–{}"),
                        pixels,
                        Self::MIN.raw(),
                        Self::MAX.raw(),
                    )
                })
            }
        }
        impl Absolute for $name {
            fn parse(text: &str) -> Result<Self, String> {
                let pixels = digits(text).ok_or_else(|| {
                    format!("`{text}` is not N, N+, N-, %N or %N-")
                })?;
                Self::from_pixels(pixels)
            }
        }
    )*};
}
pixels!(
    Row "row",
    ArcDiameter "arc diameter",
    TickLength "tick length"
);
impl Absolute for TextSize {
    fn parse(text: &str) -> Result<Self, String> {
        <Self as clap::ValueEnum>::from_str(text, false).map_err(|_| {
            format!("`{text}` is not 5x7, 6x9, 10x14, 12x18, N+, N-, %N or %N-")
        })
    }
}
impl<T: Absolute> Absolute for OrAuto<T> {
    fn parse(text: &str) -> Result<Self, String> {
        if text == "auto" {
            Ok(Self(None))
        }
        else {
            T::parse(text).map(|value| Self(Some(value)))
        }
    }
}
/// Plain decimal digits only: no sign, no spaces.
fn digits(text: &str) -> Option<u32> {
    if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
        text.parse().ok()
    }
    else {
        None
    }
}

/// A scale change in percent: `-100` shrinks to nothing; growth is unbounded.
#[typekin::int(domain = -100.., with = display)]
pub struct ScalePercent(i32);

/// A change to an inherited value: `N+`/`N-` add or subtract N, `%N`/`%N-` scale
/// up or down by N %. Sizes step through 5x7, 6x9, 10x14 and 12x18 by N, or take
/// the size nearest to the scaled height.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offset {
    /// In the field's own unit: pixels, or steps through the sizes.
    Add(i32),
    Percent(ScalePercent),
}
impl Offset {
    fn apply(
        self,
        value: i64,
    ) -> i64 {
        match self {
            Self::Add(amount) => value + i64::from(amount),
            Self::Percent(percent) => {
                (value as f64 * (100.0 + percent.into_f64()) / 100.0).round()
                    as i64
            }
        }
    }
}
impl fmt::Display for Offset {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        match *self {
            Self::Add(amount) if amount < 0 => write!(f, "{}-", -amount),
            Self::Add(amount) => write!(f, "{amount}+"),
            Self::Percent(percent) if percent < 0 => {
                write!(f, "%{}-", -percent)
            }
            Self::Percent(percent) => write!(f, "%{percent}"),
        }
    }
}

/// A layout value given at one level: outright, or as an offset from the value it inherits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting<T> {
    Set(T),
    Offset(Offset),
}
impl<T: Absolute> Setting<T> {
    /// `N` (or a size, or `auto`) sets the value; `N+`, `N-`, `%N` and `%N-` offset it.
    pub fn parse(text: &str) -> Result<Self, String> {
        let amount = |text_digits: &str| {
            digits(text_digits)
                .and_then(|value| i32::try_from(value).ok())
                .ok_or_else(|| format!("`{text}` is not N, N+, N-, %N or %N-"))
        };
        if let Some(rest) = text.strip_prefix('%') {
            let (number, down) = rest
                .strip_suffix('-')
                .map_or((rest, false), |number| (number, true));
            let percent = amount(number)?;
            let percent =
                ScalePercent::try_make(if down { -percent } else { percent })
                    .map_err(|_| format!("`{text}` scales below zero"))?;
            return Ok(Self::Offset(Offset::Percent(percent)));
        }
        if let Some(number) = text.strip_suffix('+') {
            return Ok(Self::Offset(Offset::Add(amount(number)?)));
        }
        if let Some(number) = text.strip_suffix('-') {
            return Ok(Self::Offset(Offset::Add(-amount(number)?)));
        }
        T::parse(text).map(Self::Set)
    }
}
impl<T: Serialize> Serialize for Setting<T> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match self {
            Self::Set(value) => value.serialize(serializer),
            Self::Offset(offset) => serializer.collect_str(offset),
        }
    }
}
/// Read as `parse` reads an option, a number as its decimal text, so a value
/// outside its type's range reports the range.
impl<'de, T: Absolute> Deserialize<'de> for Setting<T> {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D
    ) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Written {
            Number(i64),
            Text(String),
        }
        let text = match Written::deserialize(deserializer)? {
            Written::Number(number) => number.to_string(),
            Written::Text(text) => text,
        };
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

/// Where the title or the scale numbers go: a fixed row, or their automatic place
/// moved by the offsets the layout levels give.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumberTop {
    Row(Row),
    Auto([Option<Offset>; 2]),
}
impl NumberTop {
    pub const AUTO: Self = Self::Auto([None; 2]);
    fn top(
        self,
        automatic: i32,
    ) -> i32 {
        match self {
            Self::Row(row) => row.into_i32(),
            Self::Auto(offsets) => offsets
                .iter()
                .flatten()
                .fold(i64::from(automatic), |top, offset| offset.apply(top))
                as i32,
        }
    }
}
impl fmt::Display for NumberTop {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        match self {
            Self::Row(row) => write!(f, "{row}"),
            Self::Auto(offsets) => {
                write!(f, "auto")?;
                offsets
                    .iter()
                    .flatten()
                    .try_for_each(|offset| write!(f, " {offset}"))
            }
        }
    }
}

/// Where a face draws its parts and how large. Tops count pixel rows from the top
/// of the display; the arc is centred on the needle's pivot below the display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// Automatic: `TITLE_TOP` below a stock face's icon, `BLANK_TITLE_TOP` on blank faces.
    pub title_top: NumberTop,
    /// None: the stock title artwork on sensor faces without a title of their own;
    /// otherwise 10x14, or 5x7 when that would not fit.
    pub title_size: Option<TextSize>,
    pub unit_top: Row,
    pub unit_size: TextSize,
    /// Automatic: just outside the arc, over the 50 % tick.
    pub middle_number_top: NumberTop,
    /// Automatic: just outside the arc, on the 25 % and 75 % ticks' lines.
    pub quarter_numbers_top: NumberTop,
    pub number_size: TextSize,
    /// Diameter of the scale's inner edge, where every tick starts; the stock faces
    /// use 274. Ticks stay on the needle's lines at any size, but past about 310
    /// the display edges cut into the 0 % and 100 % ticks.
    pub arc_diameter: ArcDiameter,
    /// Lengths of the bold ticks every 25 % and of the minor ticks between them.
    pub major_tick_length: TickLength,
    pub minor_tick_length: TickLength,
}
impl Layout {
    pub const DEFAULT: Self = Self {
        title_top: NumberTop::AUTO,
        title_size: None,
        unit_top: row!(100),
        unit_size: TextSize::Medium,
        middle_number_top: NumberTop::AUTO,
        quarter_numbers_top: NumberTop::AUTO,
        number_size: TextSize::Small,
        arc_diameter: arc_diameter!(290),
        major_tick_length: tick_length!(15),
        minor_tick_length: tick_length!(8),
    };
    /// Checks what the values' own ranges leave open: that the title, unit and
    /// numbers stay on the display.
    pub fn validate(&self) -> Result<(), CommandError> {
        let invalid = |message: String| Err(CommandError::validation(message));
        // An automatic title is never taller than the stock artwork, and sits
        // highest on blank faces, lowest on stock ones.
        let title = self
            .title_size
            .map_or(STOCK_TITLE.len() as u32, |size| size.style().height());
        let top = self.title_top;
        if top.top(BLANK_TITLE_TOP) < 0 {
            return invalid(format!(
                "title_top {top} puts the title above the display"
            ));
        }
        for (name, top, height) in [
            ("title", top.top(TITLE_TOP), title),
            (
                "unit",
                self.unit_top.into_i32(),
                self.unit_size.style().height(),
            ),
        ] {
            if top + height as i32 > HEIGHT as i32 {
                return invalid(format!(
                    "{name}_top {top} puts the {height}-row {name} past the bottom of the display"
                ));
            }
        }
        // Automatic numbers sit highest over the arc's middle; the quarter ones sit
        // lowest when narrowest.
        let height = self.number_size.style().height() as i32;
        let middle = self.number_top_outside(CENTRE);
        for (name, top, lowest) in [
            ("middle_number_top", self.middle_number_top, middle),
            (
                "quarter_numbers_top",
                self.quarter_numbers_top,
                self.quarter_number_top_outside(0),
            ),
        ] {
            let (highest, lowest) = (top.top(middle), top.top(lowest));
            if highest < 0 {
                return invalid(format!(
                    "{name} {top} puts the numbers above the display; move them down or shrink the arc"
                ));
            }
            if lowest + height > HEIGHT as i32 {
                return invalid(format!(
                    "{name} {top} puts the {height}-row numbers past the bottom of the display"
                ));
            }
        }
        Ok(())
    }
    fn radius(&self) -> f32 {
        self.arc_diameter.into_f32() / 2.0
    }
    /// The top row that keeps a number's bottom pixel in `column` just outside the bold ticks.
    fn number_top_outside(
        &self,
        column: i32,
    ) -> i32 {
        let clear =
            self.radius() + self.major_tick_length.into_f32() + NUMBER_GAP;
        let rise = (clear.powi(2) - (column as f32 - PIVOT.0).powi(2)).sqrt();
        (PIVOT.1 - rise).floor() as i32 + 1
            - self.number_size.style().height() as i32
    }
    /// The top row that keeps a `width`-pixel number centred on the 25 % or 75 %
    /// tick's line just outside the bold ticks.
    fn quarter_number_top_outside(
        &self,
        width: u32,
    ) -> i32 {
        let (sin, cos) = QUARTER_ANGLE.to_radians().sin_cos();
        let height = self.number_size.style().height() as f32;
        // The centre's distance from the pivot along the tick's line, so that every
        // pixel of the number projects beyond the bold ticks' outer ends.
        let reach = self.radius()
            + self.major_tick_length.into_f32()
            + NUMBER_GAP
            + width as f32 / 2.0 * sin
            + height / 2.0 * cos;
        (PIVOT.1 - reach * cos - height / 2.0).floor() as i32
    }
    /// The left column that centres a `width`-pixel number whose top row is `top`
    /// on the 75 % tick's line (`side` 1) or the 25 % one's (`side` -1).
    fn quarter_number_left(
        &self,
        top: i32,
        width: u32,
        side: f32,
    ) -> i32 {
        let (sin, cos) = QUARTER_ANGLE.to_radians().sin_cos();
        let middle_row =
            top as f32 + (self.number_size.style().height() - 1) as f32 / 2.0;
        let centre = PIVOT.0 + side * (PIVOT.1 - middle_row) * sin / cos;
        (centre - width.saturating_sub(1) as f32 / 2.0).round() as i32
    }
}

/// Layout values set at one level; unset ones are inherited. A dial's face
/// inherits from the configuration's `face_layout`, which inherits the built-in
/// default. Each value is given outright or as an offset from the inherited one:
/// `N+`/`N-` add or subtract, `%N`/`%N-` scale up or down by N %. Doubles as the
/// `sensors layout` options.
#[derive(
    clap::Args,
    Serialize,
    Deserialize,
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    Default,
)]
#[serde(default, deny_unknown_fields)]
pub struct LayoutPatch {
    /// Title's top row, or auto for row 35 below a stock face's icon and row 15 on blank faces; offsets move auto [built-in: auto]
    #[arg(long, value_parser = Setting::<OrAuto<Row>>::parse)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title_top: Option<Setting<OrAuto<Row>>>,
    /// Title size: 5x7, 6x9, 10x14, 12x18, or auto for the stock title artwork (on blank faces 10x14, or 5x7 when that is too wide); offsets start from 10x14 when auto [built-in: auto]
    #[arg(long, value_parser = Setting::<OrAuto<TextSize>>::parse)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title_size: Option<Setting<OrAuto<TextSize>>>,
    /// Unit's top row [built-in: 100]
    #[arg(long, value_parser = Setting::<Row>::parse)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit_top: Option<Setting<Row>>,
    /// Unit size: 5x7, 6x9, 10x14 or 12x18 [built-in: 6x9]
    #[arg(long, value_parser = Setting::<TextSize>::parse)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit_size: Option<Setting<TextSize>>,
    /// Middle number's top row, or auto for just outside the arc; offsets move auto [built-in: auto]
    #[arg(long, value_parser = Setting::<OrAuto<Row>>::parse)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub middle_number_top: Option<Setting<OrAuto<Row>>>,
    /// 25 % and 75 % numbers' top row, or auto for just outside the arc on their ticks; offsets move auto [built-in: auto]
    #[arg(long, value_parser = Setting::<OrAuto<Row>>::parse)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quarter_numbers_top: Option<Setting<OrAuto<Row>>>,
    /// Size of the 25 %, 50 % and 75 % numbers: 5x7, 6x9, 10x14 or 12x18 [built-in: 5x7]
    #[arg(long, value_parser = Setting::<TextSize>::parse)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number_size: Option<Setting<TextSize>>,
    /// Diameter of the arc's inner edge in pixels, 200..=450, around the needle's pivot below the display [built-in: 290]
    #[arg(long, value_parser = Setting::<ArcDiameter>::parse)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arc_diameter: Option<Setting<ArcDiameter>>,
    /// Length of the bold ticks every 25 %, 1..=60 pixels [built-in: 15]
    #[arg(long, value_parser = Setting::<TickLength>::parse)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub major_tick_length: Option<Setting<TickLength>>,
    /// Length of the minor ticks every 5 %, 1..=60 pixels [built-in: 8]
    #[arg(long, value_parser = Setting::<TickLength>::parse)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minor_tick_length: Option<Setting<TickLength>>,
}
impl LayoutPatch {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
    /// The values set here over `base`; fails when an offset leaves a value's domain.
    pub fn apply(
        &self,
        base: Layout,
    ) -> Result<Layout, CommandError> {
        let title_size = match self.title_size {
            None => base.title_size,
            Some(Setting::Set(OrAuto(size))) => size,
            Some(Setting::Offset(offset)) => Some(offset_size(
                "title_size",
                base.title_size.unwrap_or(TextSize::Large),
                offset,
            )?),
        };
        Ok(Layout {
            title_top: number_top("title_top", self.title_top, base.title_top)?,
            title_size,
            unit_top: number("unit_top", self.unit_top, base.unit_top)?,
            unit_size: size("unit_size", self.unit_size, base.unit_size)?,
            middle_number_top: number_top(
                "middle_number_top",
                self.middle_number_top,
                base.middle_number_top,
            )?,
            quarter_numbers_top: number_top(
                "quarter_numbers_top",
                self.quarter_numbers_top,
                base.quarter_numbers_top,
            )?,
            number_size: size(
                "number_size",
                self.number_size,
                base.number_size,
            )?,
            arc_diameter: number(
                "arc_diameter",
                self.arc_diameter,
                base.arc_diameter,
            )?,
            major_tick_length: number(
                "major_tick_length",
                self.major_tick_length,
                base.major_tick_length,
            )?,
            minor_tick_length: number(
                "minor_tick_length",
                self.minor_tick_length,
                base.minor_tick_length,
            )?,
        })
    }
    /// These values, with every one `newer` sets replaced; an offset replaces too,
    /// and stays relative to the inherited value.
    pub fn merge(
        self,
        newer: Self,
    ) -> Self {
        Self {
            title_top: newer.title_top.or(self.title_top),
            title_size: newer.title_size.or(self.title_size),
            unit_top: newer.unit_top.or(self.unit_top),
            unit_size: newer.unit_size.or(self.unit_size),
            middle_number_top: newer
                .middle_number_top
                .or(self.middle_number_top),
            quarter_numbers_top: newer
                .quarter_numbers_top
                .or(self.quarter_numbers_top),
            number_size: newer.number_size.or(self.number_size),
            arc_diameter: newer.arc_diameter.or(self.arc_diameter),
            major_tick_length: newer
                .major_tick_length
                .or(self.major_tick_length),
            minor_tick_length: newer
                .minor_tick_length
                .or(self.minor_tick_length),
        }
    }
}
fn number<T: Pixels>(
    name: &str,
    setting: Option<Setting<T>>,
    base: T,
) -> Result<T, CommandError> {
    match setting {
        None => Ok(base),
        Some(Setting::Set(value)) => Ok(value),
        Some(Setting::Offset(offset)) => {
            let pixels = offset.apply(i64::from(base.pixels()));
            u32::try_from(pixels)
                .map_err(|_| format!("{pixels} is not a pixel count"))
                .and_then(T::from_pixels)
                .map_err(|why| {
                    CommandError::validation(format!(
                        "{name} {offset} takes the inherited {base} out of range: {why}"
                    ))
                })
        }
    }
}
fn size(
    name: &str,
    setting: Option<Setting<TextSize>>,
    base: TextSize,
) -> Result<TextSize, CommandError> {
    match setting {
        None => Ok(base),
        Some(Setting::Set(size)) => Ok(size),
        Some(Setting::Offset(offset)) => offset_size(name, base, offset),
    }
}
/// `N+`/`N-` step through the sizes; `%N`/`%N-` take the size nearest to the scaled height.
fn offset_size(
    name: &str,
    base: TextSize,
    offset: Offset,
) -> Result<TextSize, CommandError> {
    let position = TextSize::ALL
        .iter()
        .position(|size| *size == base)
        .unwrap_or_default() as i64;
    match offset {
        Offset::Add(_) => usize::try_from(offset.apply(position))
            .ok()
            .and_then(|index| TextSize::ALL.get(index).copied())
            .ok_or_else(|| {
                CommandError::validation(format!(
                    "{name} {offset} steps past the sizes from {}",
                    base.name()
                ))
            }),
        Offset::Percent(_) => {
            let height = offset.apply(i64::from(base.style().height()));
            Ok(TextSize::ALL
                .into_iter()
                .min_by_key(|size| {
                    (
                        (i64::from(size.style().height()) - height).abs(),
                        std::cmp::Reverse(size.style().height()),
                    )
                })
                .unwrap_or(base))
        }
    }
}
fn number_top(
    name: &str,
    setting: Option<Setting<OrAuto<Row>>>,
    base: NumberTop,
) -> Result<NumberTop, CommandError> {
    match (setting, base) {
        (None, _) => Ok(base),
        (Some(Setting::Set(OrAuto(Some(row)))), _) => Ok(NumberTop::Row(row)),
        (Some(Setting::Set(OrAuto(None))), _) => Ok(NumberTop::AUTO),
        (Some(Setting::Offset(offset)), NumberTop::Row(row)) => {
            number(name, Some(Setting::Offset(offset)), row).map(NumberTop::Row)
        }
        (Some(Setting::Offset(offset)), NumberTop::Auto(mut offsets)) => {
            // One offset per layout level: the configured default and the dial.
            let slot = offsets
                .iter_mut()
                .find(|slot| slot.is_none())
                .ok_or_else(|| {
                    CommandError::validation(format!(
                        "{name} has too many offsets"
                    ))
                })?;
            *slot = Some(offset);
            Ok(NumberTop::Auto(offsets))
        }
    }
}

const CENTRE: i32 = 99;
/// The stock faces' icon fills rows 3–32 and moves up to `ICON_TOP`; their title
/// artwork fills rows 39–52 and moves up to `TITLE_TOP`. Blank faces have no icon,
/// so their title sits higher.
const STOCK_ICON: Range<usize> = 3..33;
const ICON_TOP: usize = 1;
const STOCK_TITLE: Range<usize> = 39..53;
const TITLE_TOP: i32 = 35;
const BLANK_TITLE_TOP: i32 = 15;
/// The needle pivots below the display and sweeps ±40° from vertical; fitted to
/// the stock faces' quarter ticks, which lie between radii 137 and 152.
const PIVOT: (f32, f32) = (99.5, 225.0);
const SWEEP_DEGREES: f32 = 80.0;
/// Bold and minor tick widths, in pixels on every row.
const MAJOR_WIDTH: i32 = 2;
const MINOR_WIDTH: i32 = 1;
/// The stock danger zone: from 27.5° to just past the end of the scale, as deep
/// as the bold ticks and starting a pixel inside the scale's edge.
const DANGER_DEGREES: Range<f32> = 27.5..41.0;
/// The 75 % tick's angle from vertical in degrees; the 25 % one mirrors it.
const QUARTER_ANGLE: f32 = 0.25 * SWEEP_DEGREES;
/// Numbers placed outside the arc keep this gap beyond the bold ticks.
const NUMBER_GAP: f32 = 6.0;
/// Pixels between an arc mark and its label.
const LABEL_GAP: f32 = 2.0;
/// Samples per pixel side when drawing a label's turned glyphs.
const LABEL_SAMPLES: u32 = 4;

/// A generated background: a stock face whose scale numbers follow the active range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Face {
    template: Template,
    title: FaceText,
    unit: FaceText,
    danger_zone: bool,
    layout: Layout,
    overrides: LayoutPatch,
}
impl Face {
    /// `title` and `unit` replace a stock face's own when not empty. Text is drawn
    /// in capitals and must fit the display.
    pub fn new(
        template: Template,
        title: FaceText,
        unit: FaceText,
    ) -> Result<Self, CommandError> {
        Self {
            template,
            title,
            unit,
            danger_zone: false,
            layout: Layout::DEFAULT,
            overrides: LayoutPatch::default(),
        }
        .checked()
    }
    /// Keeps the stock faces' heavy wedge at the top of the scale.
    pub fn with_danger_zone(
        mut self,
        danger_zone: bool,
    ) -> Self {
        self.danger_zone = danger_zone;
        self
    }
    /// Lays the face out with `overrides` over `base`; fails when a value is out of
    /// range or a text would not fit the display.
    pub fn with_layout(
        mut self,
        base: Layout,
        overrides: LayoutPatch,
    ) -> Result<Self, CommandError> {
        self.layout = overrides.apply(base)?;
        self.overrides = overrides;
        self.checked()
    }
    pub fn template(&self) -> Template {
        self.template
    }
    pub fn title(&self) -> &FaceText {
        &self.title
    }
    pub fn unit(&self) -> &FaceText {
        &self.unit
    }
    pub fn danger_zone(&self) -> bool {
        self.danger_zone
    }
    /// The layout in effect.
    pub fn layout(&self) -> Layout {
        self.layout
    }
    /// The layout values this face sets itself.
    pub fn overrides(&self) -> LayoutPatch {
        self.overrides
    }
    /// The face's own title, else the stock one.
    fn title_text(&self) -> &str {
        match self.template.title() {
            Some(stock) if self.title.is_empty() => stock,
            _ => &self.title,
        }
    }
    /// The face's own unit, else the stock one.
    fn unit_text(&self) -> &str {
        match self.template.unit() {
            Some(stock) if self.unit.is_empty() => stock,
            _ => &self.unit,
        }
    }
    /// The title's lettering, or None for the stock title artwork.
    fn title_style(&self) -> Option<Style> {
        match (self.layout.title_size, self.template.png()) {
            (Some(size), _) => Some(size.style()),
            (None, Some(_)) if self.title.is_empty() => None,
            (None, _) => Some(
                if TextSize::Large.style().width(self.title_text()) <= WIDTH {
                    TextSize::Large
                }
                else {
                    TextSize::Small
                }
                .style(),
            ),
        }
    }
    fn checked(self) -> Result<Self, CommandError> {
        let invalid = |message: String| {
            Err(CommandError::validation(format!("face {message}")))
        };
        if let Err(error) = self.layout.validate() {
            return invalid(error.message);
        }
        for (name, text, style) in [
            ("title", self.title_text(), self.title_style()),
            (
                "unit",
                self.unit_text(),
                Some(self.layout.unit_size.style()),
            ),
        ] {
            if style.is_some_and(|style| style.width(text) > WIDTH) {
                return invalid(format!(
                    "{name} {text:?} is wider than the display at this size"
                ));
            }
        }
        Ok(self)
    }
    /// Everything but the numbers.
    fn draw(&self) -> Result<Canvas, CommandError> {
        let layout = &self.layout;
        // Validated to lie on the display.
        let title_top =
            layout.title_top.top(if self.template.png().is_some() {
                TITLE_TOP
            }
            else {
                BLANK_TITLE_TOP
            });
        let mut canvas = Canvas::blank();
        if let Some(png) = self.template.png() {
            let stock =
                image::load_from_memory_with_format(png, ImageFormat::Png)
                    .map_err(|error| {
                        CommandError::new(
                            "internal",
                            format!("face {}: {error}", self.template.name()),
                        )
                    })?
                    .to_luma8();
            if stock.dimensions() != (WIDTH, HEIGHT) {
                return Err(CommandError::new(
                    "internal",
                    format!(
                        "face {} is not {WIDTH}x{HEIGHT}",
                        self.template.name()
                    ),
                ));
            }
            canvas.copy_rows(stock.as_raw(), STOCK_ICON, ICON_TOP);
            if self.title_style().is_none() {
                canvas.copy_rows(
                    stock.as_raw(),
                    STOCK_TITLE,
                    title_top as usize,
                );
            }
        }
        if let Some(style) = self.title_style() {
            canvas.centred(self.title_text(), title_top, style);
        }
        canvas.centred(
            self.unit_text(),
            layout.unit_top.into_i32(),
            layout.unit_size.style(),
        );
        Ok(canvas)
    }
}

/// Which side of the scale an arc mark runs along.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// Inside the scale's inner edge: below it on the display.
    Inside,
    /// Beyond the ticks' outer ends: above them on the display.
    Outside,
}

/// What a display sink draws over the face from its source's reading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mark {
    /// Black along the scale from 0 % to `percent`, `thickness` deep from the
    /// scale's inner edge; the ticks it covers stay visible in white.
    Bar {
        thickness: Thickness,
        percent: Percent,
    },
    /// A progress arc `gap` pixels from the scale on `side`: outlined over the
    /// whole sweep, filled from 0 % to `percent`. A `label` follows the arc
    /// in the 5x7 lettering from its 0 % end, on the side of the arc away
    /// from the scale: below an inside arc, above an outside one.
    Arc {
        side: Side,
        thickness: Thickness,
        gap: Gap,
        percent: Percent,
        label: FaceText,
    },
    /// `text` in the face lettering with its top-left pixel at (`x`, `y`);
    /// what passes the display's edges is cut off.
    Number {
        x: Column,
        y: Row,
        size: TextSize,
        text: String,
    },
}

/// Everything vu1ctl draws on a dial's display.
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    /// The generated face, or None for a blank display.
    pub face: Option<Face>,
    /// Where the scale lies: the face's layout, else the configured base layout.
    pub layout: Layout,
    /// The range the face's numbers label; None draws the face without numbers.
    pub scale: Option<Scale>,
    /// Sensor-value intervals the face's arc marks on `scale`.
    pub critical: Arc<[CriticalRange]>,
    /// Drawn in order over the face, later ones on top.
    pub marks: Vec<Mark>,
}
impl Picture {
    /// PNG source bytes of the display.
    pub fn render(&self) -> Result<Vec<u8>, CommandError> {
        self.canvas()?.png()
    }
    /// PNG source bytes of the display marked ERROR: a source it shows has no
    /// usable reading.
    pub fn render_error(&self) -> Result<Vec<u8>, CommandError> {
        let mut canvas = self.canvas()?;
        canvas.stall(&self.layout);
        canvas.png()
    }
    fn canvas(&self) -> Result<Canvas, CommandError> {
        let mut canvas = match &self.face {
            Some(face) => {
                let mut canvas = face.draw()?;
                canvas.arc(
                    face.danger_zone,
                    &self.layout,
                    self.scale,
                    &self.critical,
                );
                if let Some(scale) = self.scale {
                    canvas.numbers(scale, &self.layout);
                }
                canvas
            }
            None => Canvas::blank(),
        };
        for mark in &self.marks {
            canvas.mark(mark, &self.layout, self.face.is_some());
        }
        Ok(canvas)
    }
}

/// Where the pixel at (`x`, `y`) lies along the scale, 0 at 0 % and 1 at 100 %,
/// when it lies within the sweep at a distance from the pivot within `depth`.
fn along(
    x: i32,
    y: i32,
    depth: &Range<f32>,
) -> Option<f64> {
    let (dx, dy) = (x as f32 - PIVOT.0, PIVOT.1 - y as f32);
    if !depth.contains(&dx.hypot(dy)) {
        return None;
    }
    let degrees = f64::from(dx).atan2(f64::from(dy)).to_degrees();
    let fraction = degrees / f64::from(SWEEP_DEGREES) + 0.5;
    (0.0..=1.0).contains(&fraction).then_some(fraction)
}

/// The pixel rows of the tick `step` twentieths along the scale, each with the
/// columns its stroke covers: bold every fifth step, minor between.
fn tick_rows(
    layout: &Layout,
    step: u32,
) -> impl Iterator<Item = (i32, Range<i32>)> {
    let radius = layout.radius();
    let (length, width) = if step.is_multiple_of(5) {
        (layout.major_tick_length.into_f32(), MAJOR_WIDTH)
    }
    else {
        (layout.minor_tick_length.into_f32(), MINOR_WIDTH)
    };
    let (sin, cos) = ((step as f32 / 20.0 - 0.5) * SWEEP_DEGREES)
        .to_radians()
        .sin_cos();
    ((PIVOT.1 - (radius + length) * cos).round() as i32
        ..=(PIVOT.1 - radius * cos).round() as i32)
        .map(move |y| {
            // `width` pixels centred where the tick's line crosses this row.
            let centre = PIVOT.0 + (PIVOT.1 - y as f32) * sin / cos;
            let left = (centre - (width - 1) as f32 / 2.0).round() as i32;
            (y, left..left + width)
        })
}

/// What a dial whose input has no usable reading shows.
const ERROR: &str = "ERROR";
/// The 10x14 lettering, spaced wider than the large face lettering.
const ERROR_STYLE: Style = Style {
    font: FONT,
    scale: 2,
    gap: 6,
    space: 8,
};
/// Black around the ERROR lettering, in pixels.
const ERROR_PADDING: i32 = 7;
/// How far the ERROR box rises back up after moving towards the bottom of the
/// display, so it covers the unit while staying clear of the arcs above it.
const ERROR_RAISE: i32 = 5;

/// Rounded to a whole number: 30, 63, 0. Automatic and preset ranges put whole
/// numbers on the ticks; other ranges get the nearest one. A range narrower
/// than 4 gets hundredths instead: 0.25, 0.5, 0.75 for 0–1.
fn label(
    value: f64,
    span: f64,
) -> String {
    let rounded = if span.abs() < 4.0 {
        (value * 100.0).round() / 100.0
    }
    else {
        value.round()
    };
    // Adding 0.0 turns -0 into 0.
    format!("{}", rounded + 0.0)
}

/// Per character, rows of `#` (ink) and `.`.
type Font = &'static [(char, &'static [&'static str])];
/// Glyph pixels are `scale`×`scale` blocks, `gap` pixels apart; a space is `space` pixels wide.
#[derive(Clone, Copy)]
struct Style {
    font: Font,
    scale: u32,
    gap: u32,
    space: u32,
}
impl Style {
    /// Letters are drawn as capitals.
    fn glyph(
        self,
        c: char,
    ) -> Option<&'static [&'static str]> {
        let c = c.to_ascii_uppercase();
        self.font
            .iter()
            .find(|(character, _)| *character == c)
            .map(|(_, rows)| *rows)
    }
    fn advance(
        self,
        c: char,
    ) -> u32 {
        if c == ' ' {
            self.space
        }
        else {
            self.glyph(c)
                .map_or(0, |rows| rows[0].len() as u32 * self.scale)
        }
    }
    fn width(
        self,
        text: &str,
    ) -> u32 {
        text.chars().map(|c| self.advance(c)).sum::<u32>()
            + (text.chars().count() as u32).saturating_sub(1) * self.gap
    }
    fn height(self) -> u32 {
        self.font[0].1.len() as u32 * self.scale
    }
}

/// 8-bit grayscale pixels of the display.
struct Canvas(Vec<u8>);
impl Canvas {
    /// All white.
    fn blank() -> Self {
        Self(vec![255; (WIDTH * HEIGHT) as usize])
    }
    fn png(&self) -> Result<Vec<u8>, CommandError> {
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(&self.0, WIDTH, HEIGHT, ExtendedColorType::L8)
            .map_err(|error| {
                CommandError::new("internal", format!("face encoding: {error}"))
            })?;
        Ok(png)
    }
    fn text(
        &mut self,
        text: &str,
        x: i32,
        y: i32,
        style: Style,
    ) {
        self.lettering(text, x, y, style, 0);
    }
    /// `text` from column `x` and row `y` in pixels of value `ink`.
    fn lettering(
        &mut self,
        text: &str,
        mut x: i32,
        y: i32,
        style: Style,
        ink: u8,
    ) {
        let scale = style.scale as i32;
        for c in text.chars() {
            for (row, line) in style.glyph(c).into_iter().flatten().enumerate()
            {
                for (column, _) in
                    line.bytes().enumerate().filter(|(_, pixel)| *pixel == b'#')
                {
                    let (left, top) =
                        (x + column as i32 * scale, y + row as i32 * scale);
                    self.fill((left..left + scale, top..top + scale), ink);
                }
            }
            x += (style.advance(c) + style.gap) as i32;
        }
    }
    /// White 10x14 ERROR on a black box centred where `layout` puts the unit,
    /// moved down by half its distance to the bottom of the display, then up
    /// by `ERROR_RAISE`.
    fn stall(
        &mut self,
        layout: &Layout,
    ) {
        let style = ERROR_STYLE;
        let (width, height) =
            (style.width(ERROR) as i32, style.height() as i32);
        let unit_height = layout.unit_size.style().height() as i32;
        let unit_centred =
            layout.unit_top.into_i32() + (unit_height - height) / 2;
        let below = HEIGHT as i32 - (unit_centred + height + ERROR_PADDING);
        let (left, top) = (
            CENTRE - width / 2,
            unit_centred + below - below / 2 - ERROR_RAISE,
        );
        self.fill(
            (
                left - ERROR_PADDING..left + width + ERROR_PADDING,
                top - ERROR_PADDING..top + height + ERROR_PADDING,
            ),
            0,
        );
        self.lettering(ERROR, left, top, style, 255);
    }
    fn centred(
        &mut self,
        text: &str,
        y: i32,
        style: Style,
    ) {
        self.text(text, CENTRE - (style.width(text) / 2) as i32, y, style)
    }
    /// Draws whole pixel rows of a display-sized image from row `to` over what is
    /// already there, darker pixels winning, so a title moved onto the icon keeps both.
    fn copy_rows(
        &mut self,
        from: &[u8],
        rows: Range<usize>,
        to: usize,
    ) {
        let width = WIDTH as usize;
        for (pixel, source) in self.0[to * width..(to + rows.len()) * width]
            .iter_mut()
            .zip(&from[rows.start * width..rows.end * width])
        {
            *pixel = (*pixel).min(*source);
        }
    }
    /// A bold tick every 25 % and a minor tick every 5 %, with critical
    /// sensor-value intervals drawn as white ticks on a black band.
    fn arc(
        &mut self,
        danger_zone: bool,
        layout: &Layout,
        scale: Option<Scale>,
        critical: &[CriticalRange],
    ) {
        let radius = layout.radius();
        let active = scale.filter(|_| !critical.is_empty());
        let critical_at = |fraction: f64| {
            active.is_some_and(|scale| {
                let value =
                    scale.min().raw() + (scale.max() - scale.min()) * fraction;
                critical.iter().any(|range| range.contains(value))
            })
        };
        if danger_zone || active.is_some() {
            let danger_depth =
                radius - 1.0..radius + layout.major_tick_length.into_f32();
            // Padding leaves black visible on both ends of every white tick.
            let critical_depth = radius - 2.0
                ..=radius
                    + layout
                        .major_tick_length
                        .into_f32()
                        .max(layout.minor_tick_length.into_f32())
                    + 2.0;
            for y in 0..HEIGHT as i32 {
                for x in 0..WIDTH as i32 {
                    let (dx, dy) = (x as f32 - PIVOT.0, PIVOT.1 - y as f32);
                    let distance = dx.hypot(dy);
                    let in_danger =
                        danger_zone && danger_depth.contains(&distance);
                    let in_critical =
                        active.is_some() && critical_depth.contains(&distance);
                    if !in_danger && !in_critical {
                        continue;
                    }
                    let degrees =
                        f64::from(dx).atan2(f64::from(dy)).to_degrees();
                    let fraction = degrees / f64::from(SWEEP_DEGREES) + 0.5;
                    if (in_danger && DANGER_DEGREES.contains(&(degrees as f32)))
                        || (in_critical
                            && (0.0..=1.0).contains(&fraction)
                            && critical_at(fraction))
                    {
                        self.set(x, y, 0);
                    }
                }
            }
        }
        for step in 0..=20 {
            let white = critical_at(f64::from(step) / 20.0);
            for (y, columns) in tick_rows(layout, step) {
                if white {
                    // Closed endpoints and single-value intervals still need
                    // a black surround on both sides of their white stroke.
                    for x in columns.start - 2..columns.end + 2 {
                        self.set(x, y, 0);
                    }
                }
                for x in columns {
                    self.set(x, y, if white { 255 } else { 0 });
                }
            }
        }
    }
    /// Draws `mark` over what is there. A bar draws the face's ticks it covers
    /// in white when the display has a `face`.
    fn mark(
        &mut self,
        mark: &Mark,
        layout: &Layout,
        face: bool,
    ) {
        match mark {
            Mark::Bar { thickness, percent } => {
                let radius = layout.radius();
                let depth = radius..radius + thickness.into_f32();
                let filled = percent.into_f64() / 100.0;
                let ticks = face.then(|| {
                    let mut ticks = Canvas::blank();
                    for step in 0..=20 {
                        for (y, columns) in tick_rows(layout, step) {
                            for x in columns {
                                ticks.set(x, y, 0);
                            }
                        }
                    }
                    ticks
                });
                for y in 0..HEIGHT as i32 {
                    for x in 0..WIDTH as i32 {
                        if along(x, y, &depth)
                            .is_some_and(|fraction| fraction < filled)
                        {
                            let tick = ticks
                                .as_ref()
                                .is_some_and(|ticks| ticks.get(x, y) == 0);
                            self.set(x, y, if tick { 255 } else { 0 });
                        }
                    }
                }
            }
            Mark::Arc {
                side,
                thickness,
                gap,
                percent,
                label,
            } => {
                let (thickness, gap) = (thickness.into_f32(), gap.into_f32());
                let start = match side {
                    Side::Inside => layout.radius() - gap - thickness,
                    Side::Outside => {
                        layout.radius()
                            + layout
                                .major_tick_length
                                .into_f32()
                                .max(layout.minor_tick_length.into_f32())
                            + gap
                    }
                };
                let depth = start..start + thickness;
                let filled = percent.into_f64() / 100.0;
                for y in 0..HEIGHT as i32 {
                    for x in 0..WIDTH as i32 {
                        let Some(fraction) = along(x, y, &depth)
                        else {
                            continue;
                        };
                        // A pixel next to one outside the band outlines it.
                        let edge = [
                            (x - 1, y),
                            (x + 1, y),
                            (x, y - 1),
                            (x, y + 1),
                        ]
                        .into_iter()
                        .any(|(x, y)| along(x, y, &depth).is_none());
                        if edge || fraction < filled {
                            self.set(x, y, 0);
                        }
                    }
                }
                if !label.is_empty() {
                    let style = TextSize::Small.style();
                    let half = style.height() as f32 / 2.0;
                    let radius = match side {
                        Side::Inside => start - LABEL_GAP - half,
                        Side::Outside => start + thickness + LABEL_GAP + half,
                    };
                    self.curved(label, radius, style);
                }
            }
            Mark::Number { x, y, size, text } => {
                self.text(text, x.into_i32(), y.into_i32(), size.style())
            }
        }
    }
    /// `text` along the circle of `radius` around the needle's pivot, from
    /// the 0 % end of the sweep and read from left to right: each glyph turned
    /// to stand on the circle, its middle on it.
    fn curved(
        &mut self,
        text: &str,
        radius: f32,
        style: Style,
    ) {
        let scale = style.scale as f32;
        // Distance along the circle from the middle of the sweep.
        let mut along = -(SWEEP_DEGREES / 2.0).to_radians() * radius;
        for c in text.chars() {
            let advance = style.advance(c) as f32;
            if let Some(rows) = style.glyph(c) {
                let width = rows[0].len() as f32 * scale;
                let height = rows.len() as f32 * scale;
                let (sin, cos) = ((along + advance / 2.0) / radius).sin_cos();
                let (centre_x, centre_y) =
                    (PIVOT.0 + radius * sin, PIVOT.1 - radius * cos);
                let reach = width.hypot(height) / 2.0 + 1.0;
                for y in (centre_y - reach).floor() as i32
                    ..=(centre_y + reach).ceil() as i32
                {
                    for x in (centre_x - reach).floor() as i32
                        ..=(centre_x + reach).ceil() as i32
                    {
                        // How much of the pixel the turned glyph inks: its
                        // strokes, a pixel wide, cross pixels at a slant,
                        // so a pixel is inked once a quarter of it is.
                        let inked = (0..LABEL_SAMPLES * LABEL_SAMPLES)
                            .filter(|sample| {
                                let offset = |index: u32| {
                                    (index as f32 + 0.5) / LABEL_SAMPLES as f32
                                        - 0.5
                                };
                                let dx = x as f32
                                    + offset(sample % LABEL_SAMPLES)
                                    - centre_x;
                                let dy = y as f32
                                    + offset(sample / LABEL_SAMPLES)
                                    - centre_y;
                                // Back into the glyph: across it along the
                                // circle, down it toward the pivot.
                                let across = dx * cos + dy * sin + width / 2.0;
                                let down = dy * cos - dx * sin + height / 2.0;
                                across >= 0.0
                                    && down >= 0.0
                                    && rows
                                        .get((down / scale) as usize)
                                        .and_then(|line| {
                                            line.as_bytes()
                                                .get((across / scale) as usize)
                                        })
                                        == Some(&b'#')
                            })
                            .count();
                        if inked * 4 >= (LABEL_SAMPLES * LABEL_SAMPLES) as usize
                        {
                            self.set(x, y, 0);
                        }
                    }
                }
            }
            along += advance + style.gap as f32;
        }
    }
    /// The active range's numbers on the bold 25 %, 50 % and 75 % ticks, each at its
    /// layout top or just outside the arc; the 0 % and 100 % ticks run off the
    /// display and carry none.
    fn numbers(
        &mut self,
        scale: Scale,
        layout: &Layout,
    ) {
        let style = layout.number_size.style();
        let low = scale.min();
        let span = scale.max() - low;
        let at = |fraction: f64| low.raw() + span * fraction;
        self.centred(
            &label(at(0.5), span),
            layout
                .middle_number_top
                .top(layout.number_top_outside(CENTRE)),
            style,
        );
        for (fraction, side) in [
            (0.25, -1.0),
            (0.75, 1.0),
        ] {
            let text = label(at(fraction), span);
            let width = style.width(&text);
            let top = layout
                .quarter_numbers_top
                .top(layout.quarter_number_top_outside(width));
            self.text(
                &text,
                layout.quarter_number_left(top, width, side),
                top,
                style,
            );
        }
    }
    fn fill(
        &mut self,
        (columns, rows): (Range<i32>, Range<i32>),
        value: u8,
    ) {
        for y in rows {
            for x in columns.clone() {
                self.set(x, y, value);
            }
        }
    }
    /// The pixel at (`x`, `y`), which lies on the display.
    fn get(
        &self,
        x: i32,
        y: i32,
    ) -> u8 {
        self.0[(y as u32 * WIDTH + x as u32) as usize]
    }
    fn set(
        &mut self,
        x: i32,
        y: i32,
        value: u8,
    ) {
        if (0..WIDTH as i32).contains(&x) && (0..HEIGHT as i32).contains(&y) {
            self.0[(y as u32 * WIDTH + x as u32) as usize] = value;
        }
    }
}

/// The stock faces' 5×7 lettering: digits, D E G R S C P M and % are copied from
/// them, except a slashed 0, told apart from O, and a 1 that is a plain stroke;
/// the rest follows the same style.
const FONT: Font = &[
    (
        '0',
        &[
            ".###.",
            "#...#",
            "#..##",
            "#.#.#",
            "##..#",
            "#...#",
            ".###.",
        ],
    ),
    (
        '1',
        &[
            "#",
            "#",
            "#",
            "#",
            "#",
            "#",
            "#",
        ],
    ),
    (
        '2',
        &[
            ".###.",
            "#...#",
            "....#",
            "..##.",
            ".#...",
            "#....",
            "#####",
        ],
    ),
    (
        '3',
        &[
            ".###.",
            "#...#",
            "....#",
            "..##.",
            "....#",
            "#...#",
            ".###.",
        ],
    ),
    (
        '4',
        &[
            "...#.",
            "..##.",
            ".#.#.",
            "#..#.",
            "#####",
            "...#.",
            "...#.",
        ],
    ),
    (
        '5',
        &[
            "#####",
            "#....",
            "#....",
            "####.",
            "....#",
            "#...#",
            ".###.",
        ],
    ),
    (
        '6',
        &[
            ".###.",
            "#...#",
            "#....",
            "####.",
            "#...#",
            "#...#",
            ".###.",
        ],
    ),
    (
        '7',
        &[
            "#####",
            "....#",
            "...#.",
            "..#..",
            ".#...",
            ".#...",
            ".#...",
        ],
    ),
    (
        '8',
        &[
            ".###.",
            "#...#",
            "#...#",
            ".###.",
            "#...#",
            "#...#",
            ".###.",
        ],
    ),
    (
        '9',
        &[
            ".###.",
            "#...#",
            "#...#",
            ".####",
            "....#",
            "#...#",
            ".###.",
        ],
    ),
    (
        'A',
        &[
            ".###.",
            "#...#",
            "#...#",
            "#####",
            "#...#",
            "#...#",
            "#...#",
        ],
    ),
    (
        'B',
        &[
            "####.",
            "#...#",
            "#...#",
            "####.",
            "#...#",
            "#...#",
            "####.",
        ],
    ),
    (
        'C',
        &[
            ".###.",
            "#...#",
            "#....",
            "#....",
            "#....",
            "#...#",
            ".###.",
        ],
    ),
    (
        'D',
        &[
            "####.",
            "#...#",
            "#...#",
            "#...#",
            "#...#",
            "#...#",
            "####.",
        ],
    ),
    (
        'E',
        &[
            "####",
            "#...",
            "#...",
            "###.",
            "#...",
            "#...",
            "####",
        ],
    ),
    (
        'F',
        &[
            "####",
            "#...",
            "#...",
            "###.",
            "#...",
            "#...",
            "#...",
        ],
    ),
    (
        'G',
        &[
            ".###.",
            "#...#",
            "#....",
            "#..##",
            "#...#",
            "#...#",
            ".###.",
        ],
    ),
    (
        'H',
        &[
            "#...#",
            "#...#",
            "#...#",
            "#####",
            "#...#",
            "#...#",
            "#...#",
        ],
    ),
    (
        'I',
        &[
            "###",
            ".#.",
            ".#.",
            ".#.",
            ".#.",
            ".#.",
            "###",
        ],
    ),
    (
        'J',
        &[
            "....#",
            "....#",
            "....#",
            "....#",
            "....#",
            "#...#",
            ".###.",
        ],
    ),
    (
        'K',
        &[
            "#...#",
            "#..#.",
            "#.#..",
            "##...",
            "#.#..",
            "#..#.",
            "#...#",
        ],
    ),
    (
        'L',
        &[
            "#...",
            "#...",
            "#...",
            "#...",
            "#...",
            "#...",
            "####",
        ],
    ),
    (
        'M',
        &[
            "#.....#",
            "##...##",
            "#.#.#.#",
            "#..#..#",
            "#.....#",
            "#.....#",
            "#.....#",
        ],
    ),
    (
        'N',
        &[
            "#...#",
            "##..#",
            "#.#.#",
            "#..##",
            "#...#",
            "#...#",
            "#...#",
        ],
    ),
    (
        'O',
        &[
            ".###.",
            "#...#",
            "#...#",
            "#...#",
            "#...#",
            "#...#",
            ".###.",
        ],
    ),
    (
        'P',
        &[
            "####.",
            "#...#",
            "#...#",
            "####.",
            "#....",
            "#....",
            "#....",
        ],
    ),
    (
        'Q',
        &[
            ".###.",
            "#...#",
            "#...#",
            "#...#",
            "#.#.#",
            "#..#.",
            ".##.#",
        ],
    ),
    (
        'R',
        &[
            "####.",
            "#...#",
            "#...#",
            "####.",
            "#...#",
            "#...#",
            "#...#",
        ],
    ),
    (
        'S',
        &[
            ".###.",
            "#...#",
            "#....",
            ".###.",
            "....#",
            "#...#",
            ".###.",
        ],
    ),
    (
        'T',
        &[
            "#####",
            "..#..",
            "..#..",
            "..#..",
            "..#..",
            "..#..",
            "..#..",
        ],
    ),
    (
        'U',
        &[
            "#...#",
            "#...#",
            "#...#",
            "#...#",
            "#...#",
            "#...#",
            ".###.",
        ],
    ),
    (
        'V',
        &[
            "#...#",
            "#...#",
            "#...#",
            "#...#",
            "#...#",
            ".#.#.",
            "..#..",
        ],
    ),
    (
        'W',
        &[
            "#.....#",
            "#.....#",
            "#.....#",
            "#..#..#",
            "#.#.#.#",
            "##...##",
            "#.....#",
        ],
    ),
    (
        'X',
        &[
            "#...#",
            "#...#",
            ".#.#.",
            "..#..",
            ".#.#.",
            "#...#",
            "#...#",
        ],
    ),
    (
        'Y',
        &[
            "#...#",
            "#...#",
            ".#.#.",
            "..#..",
            "..#..",
            "..#..",
            "..#..",
        ],
    ),
    (
        'Z',
        &[
            "#####",
            "....#",
            "...#.",
            "..#..",
            ".#...",
            "#....",
            "#####",
        ],
    ),
    (
        '%',
        &[
            ".#....#",
            "#.#..#.",
            ".#..#..",
            "...#...",
            "..#..#.",
            ".#..#.#",
            "#....#.",
        ],
    ),
    (
        '°',
        &[
            ".##.",
            "#..#",
            "#..#",
            ".##.",
            "....",
            "....",
            "....",
        ],
    ),
    (
        '.',
        &[
            ".",
            ".",
            ".",
            ".",
            ".",
            ".",
            "#",
        ],
    ),
    (
        ',',
        &[
            "..",
            "..",
            "..",
            "..",
            "..",
            ".#",
            "#.",
        ],
    ),
    (
        '-',
        &[
            "...",
            "...",
            "...",
            "###",
            "...",
            "...",
            "...",
        ],
    ),
    (
        '+',
        &[
            ".....",
            "..#..",
            "..#..",
            "#####",
            "..#..",
            "..#..",
            ".....",
        ],
    ),
    (
        '/',
        &[
            "....#",
            "....#",
            "...#.",
            "..#..",
            ".#...",
            "#....",
            "#....",
        ],
    ),
    (
        ':',
        &[
            ".",
            "#",
            ".",
            ".",
            ".",
            "#",
            ".",
        ],
    ),
    (
        '(',
        &[
            "..#",
            ".#.",
            "#..",
            "#..",
            "#..",
            ".#.",
            "..#",
        ],
    ),
    (
        ')',
        &[
            "#..",
            ".#.",
            "..#",
            "..#",
            "..#",
            ".#.",
            "#..",
        ],
    ),
    (
        '_',
        &[
            ".....",
            ".....",
            ".....",
            ".....",
            ".....",
            ".....",
            "#####",
        ],
    ),
    (
        '#',
        &[
            ".#.#.",
            ".#.#.",
            "#####",
            ".#.#.",
            "#####",
            ".#.#.",
            ".#.#.",
        ],
    ),
    (
        '\'',
        &[
            "#",
            "#",
            ".",
            ".",
            ".",
            ".",
            ".",
        ],
    ),
    (
        '*',
        &[
            ".....",
            "#.#.#",
            ".###.",
            "#####",
            ".###.",
            "#.#.#",
            ".....",
        ],
    ),
];

/// The same lettering a size up, 9 rows tall and mostly 6 columns wide.
const UNIT_FONT: Font = &[
    (
        '0',
        &[
            ".####.",
            "#....#",
            "#....#",
            "#...##",
            "#..#.#",
            "#.#..#",
            "##...#",
            "#....#",
            ".####.",
        ],
    ),
    (
        '1',
        &[
            "#",
            "#",
            "#",
            "#",
            "#",
            "#",
            "#",
            "#",
            "#",
        ],
    ),
    (
        '2',
        &[
            ".####.",
            "#....#",
            ".....#",
            ".....#",
            "...##.",
            "..#...",
            ".#....",
            "#.....",
            "######",
        ],
    ),
    (
        '3',
        &[
            ".####.",
            "#....#",
            ".....#",
            ".....#",
            "..###.",
            ".....#",
            ".....#",
            "#....#",
            ".####.",
        ],
    ),
    (
        '4',
        &[
            "....#.",
            "...##.",
            "..#.#.",
            ".#..#.",
            "#...#.",
            "######",
            "....#.",
            "....#.",
            "....#.",
        ],
    ),
    (
        '5',
        &[
            "######",
            "#.....",
            "#.....",
            "#####.",
            ".....#",
            ".....#",
            ".....#",
            "#....#",
            ".####.",
        ],
    ),
    (
        '6',
        &[
            ".####.",
            "#....#",
            "#.....",
            "#.....",
            "#####.",
            "#....#",
            "#....#",
            "#....#",
            ".####.",
        ],
    ),
    (
        '7',
        &[
            "######",
            ".....#",
            ".....#",
            "....#.",
            "...#..",
            "..#...",
            "..#...",
            "..#...",
            "..#...",
        ],
    ),
    (
        '8',
        &[
            ".####.",
            "#....#",
            "#....#",
            "#....#",
            ".####.",
            "#....#",
            "#....#",
            "#....#",
            ".####.",
        ],
    ),
    (
        '9',
        &[
            ".####.",
            "#....#",
            "#....#",
            "#....#",
            ".#####",
            ".....#",
            ".....#",
            "#....#",
            ".####.",
        ],
    ),
    (
        'A',
        &[
            ".####.",
            "#....#",
            "#....#",
            "#....#",
            "######",
            "#....#",
            "#....#",
            "#....#",
            "#....#",
        ],
    ),
    (
        'B',
        &[
            "#####.",
            "#....#",
            "#....#",
            "#....#",
            "#####.",
            "#....#",
            "#....#",
            "#....#",
            "#####.",
        ],
    ),
    (
        'C',
        &[
            ".####.",
            "#....#",
            "#.....",
            "#.....",
            "#.....",
            "#.....",
            "#.....",
            "#....#",
            ".####.",
        ],
    ),
    (
        'D',
        &[
            "#####.",
            "#....#",
            "#....#",
            "#....#",
            "#....#",
            "#....#",
            "#....#",
            "#....#",
            "#####.",
        ],
    ),
    (
        'E',
        &[
            "#####",
            "#....",
            "#....",
            "#....",
            "####.",
            "#....",
            "#....",
            "#....",
            "#####",
        ],
    ),
    (
        'F',
        &[
            "#####",
            "#....",
            "#....",
            "#....",
            "####.",
            "#....",
            "#....",
            "#....",
            "#....",
        ],
    ),
    (
        'G',
        &[
            ".####.",
            "#....#",
            "#.....",
            "#.....",
            "#..###",
            "#....#",
            "#....#",
            "#....#",
            ".####.",
        ],
    ),
    (
        'H',
        &[
            "#....#",
            "#....#",
            "#....#",
            "#....#",
            "######",
            "#....#",
            "#....#",
            "#....#",
            "#....#",
        ],
    ),
    (
        'I',
        &[
            "###",
            ".#.",
            ".#.",
            ".#.",
            ".#.",
            ".#.",
            ".#.",
            ".#.",
            "###",
        ],
    ),
    (
        'J',
        &[
            ".....#",
            ".....#",
            ".....#",
            ".....#",
            ".....#",
            ".....#",
            ".....#",
            "#....#",
            ".####.",
        ],
    ),
    (
        'K',
        &[
            "#....#",
            "#...#.",
            "#..#..",
            "#.#...",
            "##....",
            "#.#...",
            "#..#..",
            "#...#.",
            "#....#",
        ],
    ),
    (
        'L',
        &[
            "#....",
            "#....",
            "#....",
            "#....",
            "#....",
            "#....",
            "#....",
            "#....",
            "#####",
        ],
    ),
    (
        'M',
        &[
            "#.....#",
            "##...##",
            "#.#.#.#",
            "#..#..#",
            "#.....#",
            "#.....#",
            "#.....#",
            "#.....#",
            "#.....#",
        ],
    ),
    (
        'N',
        &[
            "#....#",
            "#....#",
            "##...#",
            "#.#..#",
            "#..#.#",
            "#...##",
            "#....#",
            "#....#",
            "#....#",
        ],
    ),
    (
        'O',
        &[
            ".####.",
            "#....#",
            "#....#",
            "#....#",
            "#....#",
            "#....#",
            "#....#",
            "#....#",
            ".####.",
        ],
    ),
    (
        'P',
        &[
            "#####.",
            "#....#",
            "#....#",
            "#....#",
            "#####.",
            "#.....",
            "#.....",
            "#.....",
            "#.....",
        ],
    ),
    (
        'Q',
        &[
            ".####.",
            "#....#",
            "#....#",
            "#....#",
            "#....#",
            "#....#",
            "#..#.#",
            "#...#.",
            ".###.#",
        ],
    ),
    (
        'R',
        &[
            "#####.",
            "#....#",
            "#....#",
            "#....#",
            "#####.",
            "#....#",
            "#....#",
            "#....#",
            "#....#",
        ],
    ),
    (
        'S',
        &[
            ".####.",
            "#....#",
            "#.....",
            "#.....",
            ".####.",
            ".....#",
            ".....#",
            "#....#",
            ".####.",
        ],
    ),
    (
        'T',
        &[
            "#####",
            "..#..",
            "..#..",
            "..#..",
            "..#..",
            "..#..",
            "..#..",
            "..#..",
            "..#..",
        ],
    ),
    (
        'U',
        &[
            "#....#",
            "#....#",
            "#....#",
            "#....#",
            "#....#",
            "#....#",
            "#....#",
            "#....#",
            ".####.",
        ],
    ),
    (
        'V',
        &[
            "#...#",
            "#...#",
            "#...#",
            "#...#",
            "#...#",
            "#...#",
            ".#.#.",
            ".#.#.",
            "..#..",
        ],
    ),
    (
        'W',
        &[
            "#.....#",
            "#.....#",
            "#.....#",
            "#.....#",
            "#..#..#",
            "#..#..#",
            "#.#.#.#",
            "##...##",
            "#.....#",
        ],
    ),
    (
        'X',
        &[
            "#...#",
            "#...#",
            ".#.#.",
            ".#.#.",
            "..#..",
            ".#.#.",
            ".#.#.",
            "#...#",
            "#...#",
        ],
    ),
    (
        'Y',
        &[
            "#...#",
            "#...#",
            "#...#",
            ".#.#.",
            "..#..",
            "..#..",
            "..#..",
            "..#..",
            "..#..",
        ],
    ),
    (
        'Z',
        &[
            "######",
            ".....#",
            "....#.",
            "...#..",
            "..##..",
            "..#...",
            ".#....",
            "#.....",
            "######",
        ],
    ),
    (
        '%',
        &[
            ".#....#",
            "#.#...#",
            ".#...#.",
            "....#..",
            "...#...",
            "..#....",
            ".#...#.",
            "#...#.#",
            "#....#.",
        ],
    ),
    (
        '°',
        &[
            ".##.",
            "#..#",
            "#..#",
            ".##.",
            "....",
            "....",
            "....",
            "....",
            "....",
        ],
    ),
    (
        '.',
        &[
            ".",
            ".",
            ".",
            ".",
            ".",
            ".",
            ".",
            ".",
            "#",
        ],
    ),
    (
        ',',
        &[
            "..",
            "..",
            "..",
            "..",
            "..",
            "..",
            "..",
            ".#",
            "#.",
        ],
    ),
    (
        '-',
        &[
            "....",
            "....",
            "....",
            "....",
            "####",
            "....",
            "....",
            "....",
            "....",
        ],
    ),
    (
        '+',
        &[
            ".....",
            ".....",
            "..#..",
            "..#..",
            "#####",
            "..#..",
            "..#..",
            ".....",
            ".....",
        ],
    ),
    (
        '/',
        &[
            ".....#",
            ".....#",
            "....#.",
            "...#..",
            "..##..",
            "..#...",
            ".#....",
            "#.....",
            "#.....",
        ],
    ),
    (
        ':',
        &[
            ".",
            ".",
            "#",
            ".",
            ".",
            ".",
            "#",
            ".",
            ".",
        ],
    ),
    (
        '(',
        &[
            "..#",
            ".#.",
            "#..",
            "#..",
            "#..",
            "#..",
            "#..",
            ".#.",
            "..#",
        ],
    ),
    (
        ')',
        &[
            "#..",
            ".#.",
            "..#",
            "..#",
            "..#",
            "..#",
            "..#",
            ".#.",
            "#..",
        ],
    ),
    (
        '_',
        &[
            "......",
            "......",
            "......",
            "......",
            "......",
            "......",
            "......",
            "......",
            "######",
        ],
    ),
    (
        '#',
        &[
            ".#..#.",
            ".#..#.",
            "######",
            ".#..#.",
            ".#..#.",
            ".#..#.",
            "######",
            ".#..#.",
            ".#..#.",
        ],
    ),
    (
        '\'',
        &[
            "#",
            "#",
            "#",
            ".",
            ".",
            ".",
            ".",
            ".",
            ".",
        ],
    ),
    (
        '*',
        &[
            ".....",
            ".....",
            "#.#.#",
            ".###.",
            "#####",
            ".###.",
            "#.#.#",
            ".....",
            ".....",
        ],
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serial::needle::{
        Percent,
        percent,
    };

    fn blank_face() -> Face {
        Face::new(Template::Blank, FaceText::default(), FaceText::default())
            .unwrap()
    }
    fn draw(
        face: Option<Face>,
        marks: Vec<Mark>,
    ) -> Canvas {
        Picture {
            face,
            layout: Layout::DEFAULT,
            scale: None,
            critical: Arc::from([]),
            marks,
        }
        .canvas()
        .unwrap()
    }
    fn bar(percent: Percent) -> Mark {
        Mark::Bar {
            thickness: thickness!(8),
            percent,
        }
    }
    fn outside_arc(percent: Percent) -> Mark {
        Mark::Arc {
            side: Side::Outside,
            thickness: thickness!(4),
            gap: gap!(3),
            percent,
            label: FaceText::default(),
        }
    }
    /// "7" in the small lettering with its top-left pixel at (`x`, `y`).
    fn seven(
        x: u32,
        y: u32,
    ) -> Mark {
        Mark::Number {
            x: Column::try_make(x).unwrap(),
            y: Row::try_make(y).unwrap(),
            size: TextSize::Small,
            text: "7".into(),
        }
    }
    /// The pixel `fraction` along the scale and `distance` from the pivot.
    fn point(
        fraction: f32,
        distance: f32,
    ) -> (i32, i32) {
        let (sin, cos) =
            ((fraction - 0.5) * SWEEP_DEGREES).to_radians().sin_cos();
        (
            (PIVOT.0 + distance * sin).round() as i32,
            (PIVOT.1 - distance * cos).round() as i32,
        )
    }
    fn pixels() -> impl Iterator<Item = (i32, i32)> {
        (0..HEIGHT as i32).flat_map(|y| (0..WIDTH as i32).map(move |x| (x, y)))
    }

    #[test]
    fn a_bar_fills_the_scale_from_zero_to_its_percent() {
        let canvas = draw(None, vec![bar(percent!(50))]);
        let middle = Layout::DEFAULT.radius() + 4.0;
        let (x, y) = point(0.25, middle);
        assert_eq!(canvas.get(x, y), 0, "25 % at ({x}, {y})");
        let (x, y) = point(0.75, middle);
        assert_eq!(canvas.get(x, y), 255, "75 % at ({x}, {y})");
    }

    #[test]
    fn a_bar_draws_the_ticks_it_covers_in_white() {
        let face = draw(Some(blank_face()), Vec::new());
        let barred = draw(Some(blank_face()), vec![bar(percent!(100))]);
        let radius = Layout::DEFAULT.radius();
        let depth = radius..radius + 8.0;
        let mut ticks = 0;
        for (x, y) in pixels() {
            if along(x, y, &depth).is_some_and(|fraction| fraction < 1.0) {
                let tick = face.get(x, y) == 0;
                ticks += usize::from(tick);
                assert_eq!(
                    barred.get(x, y),
                    if tick { 255 } else { 0 },
                    "({x}, {y})"
                );
            }
        }
        assert!(ticks > 0);
    }

    #[test]
    fn an_empty_outside_arc_is_outlined_and_a_full_one_filled() {
        let inked = |canvas: Canvas| {
            (0..HEIGHT as i32)
                .filter(|&y| canvas.get(CENTRE, y) == 0)
                .collect::<Vec<_>>()
        };
        let full = inked(draw(None, vec![outside_arc(percent!(100))]));
        assert_eq!(full.len(), 4);
        assert_eq!(full[3] - full[0], 3, "contiguous: {full:?}");
        assert_eq!(
            inked(draw(None, vec![outside_arc(percent!(0))])),
            [
                full[0],
                full[3]
            ]
        );
    }

    #[test]
    fn a_number_draws_its_glyphs_from_its_top_left_pixel() {
        let canvas = draw(None, vec![seven(10, 100)]);
        let glyph = TextSize::Small.style().glyph('7').unwrap();
        assert_eq!(canvas.get(10, 100), 0);
        for (x, y) in pixels() {
            let ink = usize::try_from(y - 100)
                .ok()
                .zip(usize::try_from(x - 10).ok())
                .and_then(|(row, column)| {
                    glyph.get(row)?.as_bytes().get(column)
                })
                .is_some_and(|&pixel| pixel == b'#');
            assert_eq!(canvas.get(x, y) == 0, ink, "({x}, {y})");
        }
    }

    #[test]
    fn a_number_past_the_display_edge_is_cut_off() {
        let canvas = draw(None, vec![seven(198, 0)]);
        assert_eq!(canvas.get(199, 0), 0);
        assert!(
            pixels()
                .filter(|&(x, _)| x < 198)
                .all(|(x, y)| canvas.get(x, y) == 255)
        );
    }

    #[test]
    fn later_marks_draw_over_earlier_ones() {
        // A pixel of the 50 % tick, inside the bar.
        let (x, y) = (99, 78);
        assert_eq!(draw(Some(blank_face()), Vec::new()).get(x, y), 0);
        let number = seven(99, 78);
        let bar = bar(percent!(100));
        let over = draw(
            Some(blank_face()),
            vec![
                number.clone(),
                bar.clone(),
            ],
        );
        assert_eq!(over.get(x, y), 255);
        let under = draw(
            Some(blank_face()),
            vec![
                bar,
                number,
            ],
        );
        assert_eq!(under.get(x, y), 0);
    }

    #[test]
    fn an_arc_label_follows_the_arc_on_its_far_side_from_the_scale() {
        let labelled = |side: Side, label: &str| Mark::Arc {
            side,
            thickness: thickness!(4),
            gap: gap!(3),
            percent: percent!(50),
            label: FaceText::try_from_str(label).unwrap(),
        };
        // Long enough that straight text would end over 15 pixels off the arc.
        let long = "QUOTA USED THIS MONTH";
        let half = TextSize::Small.style().height() as f32 / 2.0;
        let radius = Layout::DEFAULT.radius();
        let outside = radius + 15.0 + 3.0 + 4.0 + LABEL_GAP + half;
        for (side, centre) in [
            (Side::Inside, radius - 3.0 - 4.0 - LABEL_GAP - half),
            (Side::Outside, outside),
        ] {
            let bare = draw(None, vec![labelled(side, "")]);
            let canvas = draw(None, vec![labelled(side, long)]);
            let ink: Vec<_> = pixels()
                .filter(|&(x, y)| canvas.get(x, y) != bare.get(x, y))
                .collect();
            assert!(ink.len() > 100, "{side:?}: {} pixels", ink.len());
            let reach = half * 2.0_f32.sqrt() + 1.0;
            for (x, y) in &ink {
                let distance = (*x as f32 - PIVOT.0).hypot(PIVOT.1 - *y as f32);
                assert!(
                    (distance - centre).abs() <= reach,
                    "{side:?}: ({x}, {y}) is {distance} from the pivot, not about {centre}"
                );
            }
            // From the 0 % end of the sweep, which only an inside arc's
            // label reaches on the display.
            if side == Side::Inside {
                let start = point(0.0, centre);
                let first = ink.iter().map(|&(x, _)| x).min().unwrap();
                assert!(first.abs_diff(start.0) <= 3, "{first} {start:?}");
            }
        }
    }

    #[test]
    fn glyphs_line_up_and_both_fonts_cover_the_same_characters() {
        for (font, height) in [
            (super::FONT, 7),
            (super::UNIT_FONT, 9),
        ] {
            for (character, rows) in font {
                assert!(
                    rows.len() == height
                        && rows.iter().all(|row| row.len() == rows[0].len()
                            && row.bytes().all(|b| b == b'.' || b == b'#')),
                    "glyph {character:?}"
                );
            }
        }
        let characters = |font: super::Font| {
            font.iter()
                .map(|(character, _)| *character)
                .collect::<Vec<_>>()
        };
        assert_eq!(characters(super::FONT), characters(super::UNIT_FONT));
    }
}
