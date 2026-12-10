//! Automatic needle range: refit to the readings of each window, and widen as
//! soon as a reading has stayed outside the range for the settle time.
#![allow(
    clippy::manual_range_contains,
    reason = "typekin's duration serde modules check their domain bounds by hand"
)]
use std::time::{
    Duration,
    Instant,
};

use super::binding::{
    Scale,
    SensorValue,
};
use crate::control::error::CommandError;
use crate::serial::needle::Percent;

/// A positive, finite width in a reading's unit: the narrowest refit range (min
/// zoom), or the margin around the first reading.
#[typekin::float(
    domain = 0.0..=f64::MAX & !{0.0},
    error = SpanError,
    with = [serde, from_str, display],
)]
pub struct Span(f64);

/// An auto-range window or settle time: whole milliseconds, 1 s to a day.
#[typekin::duration(
    unit = millis,
    domain = 1_000..=86_400_000,
    friend = _(Duration) -> Rel,
    with = serde,
)]
pub struct WindowMillis(Duration);

/// One dial's automatic range settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoRange {
    window: WindowMillis,
    settle: WindowMillis,
    min_zoom: Span,
    start_around: Option<Span>,
    aim: Option<Percent>,
    ceiling: Option<SensorValue>,
}
impl AutoRange {
    /// `window`: how often the range is refit to the readings seen since the last
    /// change; `settle`: how long a reading must stay outside the range before it
    /// widens; `min_zoom`: the narrowest range a refit may produce. The range
    /// starts as the dial's scale.
    pub fn new(
        window: WindowMillis,
        settle: WindowMillis,
        min_zoom: Span,
    ) -> Result<Self, CommandError> {
        if settle > window {
            return Err(CommandError::validation(
                "auto-range settle time must be at most the window",
            ));
        }
        Ok(Self {
            window,
            settle,
            min_zoom,
            start_around: None,
            aim: None,
            ceiling: None,
        })
    }
    /// Starts instead from the first reading ± `margin` (rounded like a refit);
    /// the dial's scale only applies until that reading arrives.
    pub fn with_start_around(
        mut self,
        margin: Option<Span>,
    ) -> Self {
        self.start_around = margin;
        self
    }
    /// `start_around`, or `margin` when it is not set (a preset's default).
    pub fn start_around_or(
        mut self,
        margin: Option<Span>,
    ) -> Self {
        self.start_around = self.start_around.or(margin);
        self
    }
    /// Places each new range so the needle shows the current reading at `aim`
    /// percent; unset, 50 (the middle).
    pub fn with_aim(
        mut self,
        aim: Option<Percent>,
    ) -> Self {
        self.aim = aim;
        self
    }
    /// `aim`, or `default` when it is not set (`default_auto_range_aim`).
    pub fn aim_or(
        mut self,
        default: Option<Percent>,
    ) -> Self {
        self.aim = self.aim.or(default);
        self
    }
    /// The highest the readings go, such as 100 for a percentage: no range
    /// passes it while the readings stay at or below it.
    pub fn with_ceiling(
        mut self,
        ceiling: Option<SensorValue>,
    ) -> Self {
        self.ceiling = ceiling;
        self
    }
    /// `ceiling`, or `default` when it is not set (a preset's).
    pub fn ceiling_or(
        mut self,
        default: Option<SensorValue>,
    ) -> Self {
        self.ceiling = self.ceiling.or(default);
        self
    }
    pub fn window(&self) -> WindowMillis {
        self.window
    }
    pub fn settle(&self) -> WindowMillis {
        self.settle
    }
    pub fn min_zoom(&self) -> Span {
        self.min_zoom
    }
    pub fn start_around(&self) -> Option<Span> {
        self.start_around
    }
    pub fn aim(&self) -> Option<Percent> {
        self.aim
    }
    pub fn ceiling(&self) -> Option<SensorValue> {
        self.ceiling
    }
}

/// What a range may not pass: zero on the side of it the readings stay on, so
/// rates and speeds never get a scale below 0, and a ceiling the readings
/// stay at or below.
#[derive(Clone, Copy)]
struct Bounds {
    floor: Option<f64>,
    ceiling: Option<f64>,
}
impl Bounds {
    /// The bounds of readings `low..high` under `ceiling`; one they pass does
    /// not hold.
    fn of(
        low: f64,
        high: f64,
        ceiling: Option<f64>,
    ) -> Self {
        let floor = (low >= 0.0).then_some(0.0);
        let ceiling = ceiling
            .filter(|ceiling| {
                high <= *ceiling && floor.is_none_or(|floor| *ceiling > floor)
            })
            .into_iter()
            .chain((low < 0.0 && high <= 0.0).then_some(0.0))
            .reduce(f64::min);
        Self { floor, ceiling }
    }
    fn holds(
        self,
        low: f64,
        high: f64,
    ) -> bool {
        self.floor.is_none_or(|floor| low >= floor)
            && self.ceiling.is_none_or(|ceiling| high <= ceiling)
    }
    fn scaled(
        self,
        unit: f64,
    ) -> Self {
        Self {
            floor: self.floor.map(|floor| floor * unit),
            ceiling: self.ceiling.map(|ceiling| ceiling * unit),
        }
    }
    /// `low..high` stopped at the bounds it passes. The aim cannot be met
    /// against a bound, so the other end moves in as far as covering `seen`,
    /// `min_zoom` and the aim from the bound allow: readings of 1–100 under a
    /// ceiling of 100 ending at 5 give 0–100, not 0–190 to keep 5 centred.
    fn cut(
        self,
        (mut low, mut high): (f64, f64),
        (seen_low, seen_high): (f64, f64),
        value: f64,
        aim: f64,
        min_zoom: f64,
    ) -> (f64, f64) {
        if let Some(floor) = self.floor
            && low < floor
        {
            low = floor;
            let aimed = if aim > 0.0 {
                floor + (value - floor) / aim
            }
            else {
                seen_high
            };
            high = seen_high.max(floor + min_zoom).max(aimed);
        }
        if let Some(ceiling) = self.ceiling
            && high > ceiling
        {
            high = ceiling;
            let aimed = if aim < 1.0 {
                ceiling - (ceiling - value) / (1.0 - aim)
            }
            else {
                seen_low
            };
            low = seen_low.min(ceiling - min_zoom).min(aimed);
            if let Some(floor) = self.floor {
                low = low.max(floor);
            }
        }
        (low, high)
    }
    /// `low..high` with each end that passes a bound moved back to it, still
    /// `min_zoom` wide where the bounds leave room.
    fn clamp(
        self,
        (mut low, mut high): (f64, f64),
        min_zoom: f64,
    ) -> (f64, f64) {
        if let Some(floor) = self.floor
            && low < floor
        {
            low = floor;
            high = high.max(floor + min_zoom);
        }
        if let Some(ceiling) = self.ceiling
            && high > ceiling
        {
            high = ceiling;
            low = low.min(ceiling - min_zoom);
            if let Some(floor) = self.floor {
                low = low.max(floor);
            }
        }
        (low, high)
    }
}

/// A range covering the readings `low..high` and `value`, at least `min_zoom`
/// wide, with `value` at fraction `aim` (0 the low end, 1 the high end) of it:
/// the narrowest such range, extended where the readings need more room. It
/// passes neither zero when the readings do not cross it nor a `ceiling` they
/// stay under; against one, the aim gives way (see `Bounds::cut`), so a rate
/// or speed near 0 rests the needle near the low end. Rounded as `round` does:
/// readings of 30–50 with the current one, 40, aimed at the middle give 30–50.
pub fn fit(
    low: f64,
    high: f64,
    value: f64,
    aim: f64,
    min_zoom: f64,
    ceiling: Option<f64>,
) -> Option<(f64, f64)> {
    let seen = (low.min(high).min(value), low.max(high).max(value));
    let (seen_low, seen_high) = seen;
    let mut span = min_zoom.max(seen_high - seen_low);
    if aim > 0.0 {
        span = span.max((value - seen_low) / aim);
    }
    if aim < 1.0 {
        span = span.max((seen_high - value) / (1.0 - aim));
    }
    let low = (value - aim * span).min(seen_low);
    let high = (low + span).max(seen_high);
    let bounds = Bounds::of(seen_low, seen_high, ceiling);
    let (low, high) = bounds.cut((low, high), seen, value, aim, min_zoom);
    round(low, high, value, aim, bounds)
}

/// The range a dial starts from: `margin` either side of `value` (at least
/// `min_zoom` in all), with `value` at `aim`, cut at zero when `value` is not
/// across it and at `ceiling` when `value` is not above it, then rounded as
/// `round` does: 42.6 ± 10 gives 31–55, and 0.05 ± 5 gives 0–8.
pub fn start(
    value: f64,
    aim: f64,
    margin: f64,
    min_zoom: f64,
    ceiling: Option<f64>,
) -> Option<(f64, f64)> {
    let span = (2.0 * margin).max(min_zoom);
    let bounds = Bounds::of(value, value, ceiling);
    let (low, high) = bounds
        .clamp((value - aim * span, value + (1.0 - aim) * span), min_zoom);
    round(low, high, value, aim, bounds)
}

/// Rounds `low..high` outward to a whole step of 1, 2 or 5 × 10ⁿ near a tenth
/// of its span and grows the span to a multiple of 4, below, above or both,
/// whichever keeps `value` nearest `aim` within `bounds`, so the numbers on
/// the 25 %, 50 % and 75 % ticks are whole. A range narrower than 4 does the
/// same in hundredths, so its tick numbers have at most two decimals (as faces
/// label them): readings of 0.6–1.4 give 0.6–1.4, and none is narrower than
/// 0.04. Where the bounds leave no room to grow, the span stays as rounded.
fn round(
    low: f64,
    high: f64,
    value: f64,
    aim: f64,
    bounds: Bounds,
) -> Option<(f64, f64)> {
    let unit = if high - low < 4.0 { 100.0 } else { 1.0 };
    let (low, high) = round_whole(
        low * unit,
        high * unit,
        value * unit,
        aim,
        bounds.scaled(unit),
    )?;
    // Adding 0.0 turns a -0.0 bound into 0.0.
    Some((low / unit + 0.0, high / unit + 0.0))
}
/// `round` in whole numbers.
fn round_whole(
    low: f64,
    high: f64,
    value: f64,
    aim: f64,
    bounds: Bounds,
) -> Option<(f64, f64)> {
    // Slack for bounds scaled to hundredths: 1.4 × 100 is a hair under 140.
    const SLACK: f64 = 1e-9;
    let step = nice_step((high - low) / 10.0)?;
    // Rounding outward stops at the bounds; adding 0.0 turns a -0.0 bound
    // into 0.0.
    let (low, high) = (
        bounds
            .floor
            .unwrap_or(f64::MIN)
            .max((low / step + SLACK).floor() * step)
            + 0.0,
        bounds
            .ceiling
            .unwrap_or(f64::MAX)
            .min((high / step - SLACK).ceil() * step)
            + 0.0,
    );
    if !(low.is_finite() && high.is_finite() && high > low) {
        return None;
    }
    let short = (4.0 - (high - low) % 4.0) % 4.0;
    let miss =
        |(low, high): (f64, f64)| ((value - low) / (high - low) - aim).abs();
    (0..=short as u32)
        .map(|below| {
            let below = f64::from(below);
            (low - below, high + short - below)
        })
        .filter(|&(low, high)| bounds.holds(low, high))
        .min_by(|a, b| miss(*a).total_cmp(&miss(*b)))
        .or(Some((low, high)))
}
/// The whole step of 1, 2, 5 or 10 × 10ⁿ nearest above `raw`, at least 1.
fn nice_step(raw: f64) -> Option<f64> {
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    if raw <= 1.0 {
        return Some(1.0);
    }
    let power = 10f64.powi(raw.log10().floor() as i32);
    let fraction = raw / power;
    let mantissa = if fraction <= 1.0 {
        1.0
    }
    else if fraction <= 2.0 {
        2.0
    }
    else if fraction <= 5.0 {
        5.0
    }
    else {
        10.0
    };
    Some(mantissa * power)
}

/// Tracks one dial's active range from its readings.
#[derive(Clone, Debug)]
pub struct Tracker {
    settings: AutoRange,
    scale: Scale,
    inverted: bool,
    window_start: Instant,
    seen: Option<(f64, f64)>,
    /// Since when readings have stayed outside the range.
    excursion: Option<Instant>,
    /// False until the first reading has set a `start_around` range.
    anchored: bool,
}
impl Tracker {
    /// Starts at `initial` (the dial's scale); the first refit happens one window
    /// later. With `start_around`, the first reading replaces it and starts the window.
    pub fn new(
        settings: AutoRange,
        initial: Scale,
        now: Instant,
    ) -> Self {
        Self {
            settings,
            scale: initial,
            inverted: initial.min() > initial.max(),
            window_start: now,
            seen: None,
            excursion: None,
            anchored: settings.start_around.is_none(),
        }
    }
    pub fn scale(&self) -> Scale {
        self.scale
    }
    /// Feeds one reading; returns the new scale when the range changed.
    pub fn observe(
        &mut self,
        value: SensorValue,
        now: Instant,
    ) -> Option<Scale> {
        let value = value.raw();
        if !self.anchored {
            self.anchored = true;
            let margin = self.settings.start_around.map_or(0.0, Span::raw);
            let range = start(
                value,
                self.aim(),
                margin,
                self.settings.min_zoom.raw(),
                self.ceiling(),
            );
            let changed = self.apply(range);
            self.restart(value, now);
            return changed;
        }
        self.seen = Some(self.seen.map_or((value, value), |(low, high)| {
            (low.min(value), high.max(value))
        }));
        let (min, max) = (self.scale.min().raw(), self.scale.max().raw());
        let (low, high) = (min.min(max), min.max(max));
        if value < low || value > high {
            self.excursion.get_or_insert(now);
        }
        else {
            self.excursion = None;
        }
        // A sustained excursion refits at once, like the end of the window.
        let settled = self.excursion.is_some_and(|since| {
            now.duration_since(since) >= self.settings.settle
        });
        if settled
            || now.duration_since(self.window_start) >= self.settings.window
        {
            let (seen_low, seen_high) = self.seen.unwrap_or((value, value));
            let range = fit(
                seen_low,
                seen_high,
                value,
                self.aim(),
                self.settings.min_zoom.raw(),
                self.ceiling(),
            );
            let changed = self.apply(range);
            self.restart(value, now);
            return changed;
        }
        None
    }
    /// Where on the readings' axis the needle's aim falls, from 0 (low) to 1.
    fn aim(&self) -> f64 {
        let aim = f64::from(self.settings.aim.map_or(50, Percent::raw)) / 100.0;
        // On an inverted scale the needle's 0 % is the high end.
        if self.inverted { 1.0 - aim } else { aim }
    }
    fn ceiling(&self) -> Option<f64> {
        self.settings.ceiling.map(SensorValue::raw)
    }
    /// Makes `range` (low, high) the active range; the new scale when it changed.
    fn apply(
        &mut self,
        range: Option<(f64, f64)>,
    ) -> Option<Scale> {
        let (low, high) = range?;
        let (low, high) = (
            SensorValue::try_make(low).ok()?,
            SensorValue::try_make(high).ok()?,
        );
        let scale = if self.inverted {
            Scale::new(high, low)
        }
        else {
            Scale::new(low, high)
        }
        .ok()?;
        if scale == self.scale {
            return None;
        }
        self.scale = scale;
        Some(scale)
    }
    fn restart(
        &mut self,
        value: f64,
        now: Instant,
    ) {
        self.window_start = now;
        self.seen = Some((value, value));
        self.excursion = None;
    }
}
