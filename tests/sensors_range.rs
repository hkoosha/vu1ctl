use std::ops::Range;
use std::time::{
    Duration,
    Instant,
};

use vu1ctl::control::error::CommandError;
use vu1ctl::sensors::binding::{
    CriticalRange,
    Scale,
    SensorValue,
};
use vu1ctl::sensors::config::Config;
use vu1ctl::sensors::face::{
    ArcDiameter,
    Face,
    FaceText,
    Layout,
    LayoutPatch,
    NumberTop,
    Offset,
    OrAuto,
    Picture,
    Row,
    ScalePercent,
    Setting,
    Template,
    TextSize,
    TickLength,
};
use vu1ctl::sensors::preset::Preset;
use vu1ctl::sensors::range::{
    AutoRange,
    Span,
    Tracker,
    WindowMillis,
    fit,
    start,
};
use vu1ctl::serial::needle::Percent;

/// A face drawn alone, labelled with `scale`.
trait Render {
    fn render(
        &self,
        scale: Scale,
        critical: &[CriticalRange],
    ) -> Result<Vec<u8>, CommandError>;
}
impl Render for Face {
    fn render(
        &self,
        scale: Scale,
        critical: &[CriticalRange],
    ) -> Result<Vec<u8>, CommandError> {
        Picture {
            face: Some(self.clone()),
            layout: self.layout(),
            scale: Some(scale),
            critical: critical.into(),
            marks: Vec::new(),
        }
        .render()
    }
}

fn reading(raw: f64) -> SensorValue {
    SensorValue::try_make(raw).unwrap()
}
fn span(raw: f64) -> Span {
    Span::try_make(raw).unwrap()
}
fn text(raw: &str) -> FaceText {
    FaceText::try_from_str(raw).unwrap()
}
fn row(raw: u32) -> Row {
    Row::try_make(raw).unwrap()
}
fn arc(raw: u32) -> ArcDiameter {
    ArcDiameter::try_make(raw).unwrap()
}
fn tick(raw: u32) -> TickLength {
    TickLength::try_make(raw).unwrap()
}
fn percent(raw: i32) -> ScalePercent {
    ScalePercent::try_make(raw).unwrap()
}
fn scale(
    min: f64,
    max: f64,
) -> Scale {
    Scale::new(reading(min), reading(max)).unwrap()
}
fn bounds(scale: Scale) -> (f64, f64) {
    (scale.min().raw(), scale.max().raw())
}
fn seconds(seconds: u64) -> WindowMillis {
    WindowMillis::try_from_count(seconds * 1000).unwrap()
}
fn settings(
    window: u64,
    settle: u64,
    min_zoom: f64,
) -> AutoRange {
    AutoRange::new(seconds(window), seconds(settle), span(min_zoom)).unwrap()
}
fn at(
    start: Instant,
    seconds: f64,
) -> Instant {
    start + Duration::from_secs_f64(seconds)
}

fn aim(raw: u8) -> Option<Percent> {
    Some(Percent::try_make(raw).unwrap())
}

#[test]
fn fit_puts_the_current_reading_at_the_aim_with_whole_quarters() {
    assert_eq!(
        fit(30.0, 50.0, 40.0, 0.5, 5.0, None),
        Some((30.0, 50.0)),
        "40 in the middle of 30..50"
    );
    assert_eq!(fit(31.2, 48.7, 40.0, 0.5, 5.0, None), Some((30.0, 50.0)));
    assert_eq!(
        fit(30.0, 72.0, 51.0, 0.5, 5.0, None),
        Some((27.0, 75.0)),
        "30..75 grows by 3 below to keep 51 in the middle: 39, 51 and 63 on the ticks"
    );
    assert_eq!(
        fit(40.0, 60.0, 60.0, 0.5, 5.0, None),
        Some((40.0, 80.0)),
        "room above the current reading to put it in the middle"
    );
    assert_eq!(
        fit(40.0, 40.0, 40.0, 0.5, 10.0, None),
        Some((34.0, 46.0)),
        "a flat reading gets min_zoom around it"
    );
    assert_eq!(
        fit(0.6, 1.4, 1.0, 0.5, 0.1, None),
        Some((0.6, 1.4)),
        "a range narrower than 4 rounds to hundredths: 0.8, 1 and 1.2 on the ticks"
    );
    assert_eq!(
        fit(0.012, 0.012, 0.012, 0.5, 0.01, None),
        Some((0.0, 0.04)),
        "no range is narrower than 0.04, so its quarters stay in hundredths"
    );
    assert_eq!(
        fit(1965.0, 2450.0, 2200.0, 0.5, 480.0, None),
        Some((1950.0, 2450.0)),
        "pump speeds: 2075, 2200 and 2325 on the ticks"
    );
    assert_eq!(
        fit(60.0, 60.0, 60.0, 0.8, 8.0, None),
        Some((50.0, 62.0)),
        "aimed near the end: the needle at 83 %"
    );
    assert_eq!(
        fit(60.0, 60.0, 60.0, 0.2, 8.0, None),
        Some((58.0, 70.0)),
        "aimed near the beginning: the needle at 17 %"
    );
}

#[test]
fn ranges_never_cross_zero_when_the_readings_do_not() {
    assert_eq!(
        fit(0.02, 0.4, 0.4, 0.5, 10.0, None),
        Some((0.0, 12.0)),
        "an idle link rests near the beginning"
    );
    assert_eq!(
        fit(0.05, 0.05, 0.05, 0.8, 4.0, None),
        Some((0.0, 4.0)),
        "whatever the aim"
    );
    assert_eq!(fit(0.1, 0.1, 0.1, 0.5, 1.0, None), Some((0.0, 1.0)));
    assert_eq!(fit(0.0, 0.0, 0.0, 0.5, 1.0, None), Some((0.0, 1.0)));
    assert_eq!(fit(-0.3, -0.1, -0.1, 0.5, 2.0, None), Some((-2.0, 0.0)));
    assert_eq!(
        fit(-0.5, 0.5, 0.0, 0.5, 4.0, None),
        Some((-2.0, 2.0)),
        "readings on both sides keep the aim"
    );
    assert_eq!(
        start(0.05, 0.5, 5.0, 1.0, None),
        Some((0.0, 8.0)),
        "0.05 ± 5 cut at 0"
    );
    assert_eq!(start(-0.05, 0.5, 5.0, 1.0, None), Some((-8.0, 0.0)));

    let start = Instant::now();
    let around = settings(300, 5, 1.0).with_start_around(Some(span(5.0)));
    let mut tracker = Tracker::new(around, scale(0.0, 100.0), start);
    assert_eq!(
        tracker.observe(reading(0.05), start).map(bounds),
        Some((0.0, 8.0))
    );
    assert_eq!(
        tracker.observe(reading(0.3), at(start, 300.0)).map(bounds),
        Some((0.0, 1.0)),
        "and zooms in to min_zoom, below 4"
    );
}

#[test]
fn bounds_stop_the_range_instead_of_sliding_it() {
    assert_eq!(
        fit(1.0, 100.0, 5.0, 0.5, 10.0, None),
        Some((0.0, 100.0)),
        "idle after a burst: cut at 0 rather than 0..190 to centre 5"
    );
    assert_eq!(fit(2.0, 40.0, 5.0, 0.5, 10.0, None), Some((0.0, 40.0)));
    assert_eq!(
        fit(90.0, 100.0, 100.0, 0.5, 10.0, Some(100.0)),
        Some((88.0, 100.0)),
        "full load stays at the ceiling, not centred on 90..110"
    );
    assert_eq!(
        fit(90.0, 100.0, 100.0, 0.5, 10.0, None),
        Some((90.0, 110.0)),
        "without one, the reading is centred"
    );
    assert_eq!(
        fit(1.0, 100.0, 5.0, 0.5, 200.0, Some(100.0)),
        Some((0.0, 100.0)),
        "min_zoom wider than the bounds allow"
    );
    assert_eq!(
        fit(90.0, 120.0, 110.0, 0.5, 10.0, Some(100.0)),
        Some((90.0, 130.0)),
        "readings past the ceiling lift it: as without one"
    );
    assert_eq!(
        start(98.0, 0.5, 10.0, 8.0, Some(100.0)),
        Some((88.0, 100.0)),
        "the start range stops at the ceiling too"
    );

    let start = Instant::now();
    let load = settings(60, 3, 8.0).with_ceiling(Some(reading(100.0)));
    let mut tracker = Tracker::new(load, scale(0.0, 50.0), start);
    for (second, value) in [
        (1.0, 4.0),
        (2.0, 100.0),
        (3.0, 6.0),
    ] {
        tracker.observe(reading(value), at(start, second));
    }
    assert_eq!(
        tracker.observe(reading(5.0), at(start, 60.0)).map(bounds),
        Some((0.0, 100.0)),
        "a burst in the window keeps 0..100, not 0..200"
    );
    assert_eq!(
        tracker.observe(reading(5.0), at(start, 120.0)).map(bounds),
        Some((1.0, 9.0)),
        "a quiet window zooms in on the light load"
    );
}

#[test]
fn window_refits_to_the_readings_seen_and_restarts() {
    let start = Instant::now();
    let mut tracker =
        Tracker::new(settings(1800, 5, 5.0), scale(20.0, 100.0), start);
    for (second, value) in [
        (0.0, 40.0),
        (600.0, 31.0),
        (1200.0, 49.0),
        (1799.0, 45.0),
    ] {
        assert_eq!(
            tracker.observe(reading(value), at(start, second)),
            None,
            "no refit before the window ends"
        );
    }
    assert_eq!(
        tracker
            .observe(reading(42.0), at(start, 1800.0))
            .map(bounds),
        Some((28.0, 56.0)),
        "31..49 with 42 in the middle"
    );
    assert_eq!(
        tracker.observe(reading(42.5), at(start, 3599.0)),
        None,
        "the next refit waits a whole new window"
    );
    assert_eq!(
        tracker
            .observe(reading(43.0), at(start, 3600.0))
            .map(bounds),
        Some((39.0, 47.0)),
        "only readings since the last refit count, widened to min_zoom"
    );
}

#[test]
fn aim_places_the_needle_after_each_zoom() {
    let start = Instant::now();
    let mut end = Tracker::new(
        settings(60, 5, 8.0).with_aim(aim(80)),
        scale(0.0, 100.0),
        start,
    );
    end.observe(reading(60.0), start);
    assert_eq!(
        end.observe(reading(60.0), at(start, 60.0)).map(bounds),
        Some((50.0, 62.0))
    );

    // On an inverted scale the aim still counts from the needle's 0 %.
    let mut inverted = Tracker::new(
        settings(60, 5, 10.0).with_aim(aim(20)),
        scale(2000.0, 0.0),
        start,
    );
    inverted.observe(reading(900.0), start);
    assert_eq!(
        inverted
            .observe(reading(1000.0), at(start, 60.0))
            .map(bounds),
        Some((1040.0, 900.0)),
        "1000 at 29 % of 1040..900"
    );
    assert_eq!(
        settings(60, 5, 8.0)
            .aim_or(aim(20))
            .with_aim(None)
            .aim_or(aim(30))
            .aim(),
        aim(30),
        "a dial's own aim, else the default"
    );
}

#[test]
fn excursions_refit_only_after_the_settle_time_and_restart_the_window() {
    let start = Instant::now();
    let mut tracker =
        Tracker::new(settings(1800, 5, 5.0), scale(30.0, 50.0), start);
    assert_eq!(tracker.observe(reading(80.0), at(start, 10.0)), None);
    assert_eq!(
        tracker.observe(reading(85.0), at(start, 14.0)),
        None,
        "a four-second spike pins the needle without rescaling"
    );
    assert_eq!(
        tracker.observe(reading(45.0), at(start, 15.0)),
        None,
        "returning inside ends the excursion"
    );
    assert_eq!(tracker.observe(reading(70.0), at(start, 20.0)), None);
    assert_eq!(
        tracker.observe(reading(72.0), at(start, 25.0)).map(bounds),
        Some((40.0, 100.0)),
        "five seconds outside refits at once: 45..85 seen, 72 near the middle"
    );
    assert_eq!(
        tracker.observe(reading(60.0), at(start, 1824.0)),
        None,
        "the refit restarted the window"
    );
    assert_eq!(
        tracker
            .observe(reading(60.0), at(start, 1825.0))
            .map(bounds),
        Some((44.0, 76.0)),
        "the next refit covers the readings since, 60 in the middle"
    );

    let mut low =
        Tracker::new(settings(1800, 5, 5.0), scale(30.0, 50.0), start);
    low.observe(reading(10.0), at(start, 1.0));
    assert_eq!(
        low.observe(reading(12.0), at(start, 6.0)).map(bounds),
        Some((8.0, 16.0)),
        "readings below the range refit downward"
    );
}

#[test]
fn inverted_ranges_stay_inverted() {
    let start = Instant::now();
    let mut tracker =
        Tracker::new(settings(60, 5, 10.0), scale(2000.0, 0.0), start);
    tracker.observe(reading(900.0), start);
    assert_eq!(
        tracker
            .observe(reading(1750.0), at(start, 60.0))
            .map(bounds),
        Some((2600.0, 800.0))
    );
}

#[test]
fn start_around_replaces_the_configured_range_with_the_first_reading_and_starts_the_window()
 {
    let start = Instant::now();
    let around = settings(1800, 5, 5.0).with_start_around(Some(span(10.0)));
    let mut tracker = Tracker::new(around, scale(30.0, 95.0), start);
    assert_eq!(
        bounds(tracker.scale()),
        (30.0, 95.0),
        "the configured range applies until a reading arrives"
    );
    assert_eq!(
        tracker.observe(reading(42.6), at(start, 100.0)).map(bounds),
        Some((31.0, 55.0)),
        "42.6 ± 10, rounded outward to whole quarters"
    );
    assert_eq!(
        tracker.observe(reading(43.0), at(start, 1899.0)),
        None,
        "the window started at the first reading"
    );
    assert_eq!(
        tracker
            .observe(reading(43.0), at(start, 1900.0))
            .map(bounds),
        Some((39.0, 47.0)),
        "then refits as usual: 42.6..43 widened to min_zoom"
    );

    let mut plain =
        Tracker::new(settings(1800, 5, 5.0), scale(30.0, 95.0), start);
    assert_eq!(
        plain.observe(reading(42.6), at(start, 1.0)),
        None,
        "without start_around the configured range stays"
    );
}

#[test]
fn auto_range_settings_are_validated() {
    for (duration, why) in [
        (Duration::ZERO, "a window or settle time is at least 1 s"),
        (
            Duration::from_millis(999),
            "a window or settle time is at least 1 s",
        ),
        (
            Duration::from_secs(86_401),
            "a window or settle time is at most 24 h",
        ),
        (Duration::from_micros(1_500_500), "whole milliseconds only"),
    ] {
        assert!(
            WindowMillis::try_make(duration).is_err(),
            "{why}: {duration:?}"
        );
    }
    assert!(
        AutoRange::new(seconds(10), seconds(11), span(1.0)).is_err(),
        "settle cannot exceed the window"
    );
    for raw in [
        0.0,
        -1.0,
        f64::NAN,
        f64::INFINITY,
    ] {
        assert!(
            Span::try_make(raw).is_err(),
            "min_zoom and start margins are positive and finite: {raw}"
        );
    }
}

/// What the device shows: it keeps pixels brighter than 127 white.
fn black(png: &[u8]) -> Vec<bool> {
    image::load_from_memory(png)
        .unwrap()
        .to_luma8()
        .pixels()
        .map(|pixel| pixel.0[0] <= 127)
        .collect()
}
fn stock(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/assets/faces/{name}.png",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}
fn differing(
    a: &[bool],
    b: &[bool],
) -> Vec<(usize, usize)> {
    a.iter()
        .zip(b)
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(at, _)| (at % 200, at / 200))
        .collect()
}
fn rows(
    pixels: &[bool],
    rows: std::ops::Range<usize>,
) -> &[bool] {
    &pixels[rows.start * 200..rows.end * 200]
}
fn radius((x, y): (usize, usize)) -> f32 {
    (x as f32 - 99.5).hypot(225.0 - y as f32)
}
/// The pixel at `fraction` of the scale, `radius` from the needle's pivot below the display.
fn on_scale(
    fraction: f32,
    radius: f32,
) -> (usize, usize) {
    let (sin, cos) = ((fraction - 0.5) * 80.0).to_radians().sin_cos();
    (
        (99.5 + radius * sin).round() as usize,
        (225.0 - radius * cos).round() as usize,
    )
}
fn inked_near(
    pixels: &[bool],
    (x, y): (usize, usize),
) -> bool {
    (y - 1..=y + 1).any(|y| {
        (x.saturating_sub(1)..=(x + 1).min(199)).any(|x| pixels[y * 200 + x])
    })
}

#[test]
fn stock_faces_keep_their_icon_and_title_moved_up() {
    for (template, name) in [
        (Template::CpuTemp, "cpu-temp"),
        (Template::CpuLoad, "cpu-load"),
        (Template::GpuTemp, "gpu-temp"),
        (Template::GpuLoad, "gpu-load"),
        (Template::FanSpeed, "fan-speed"),
    ] {
        let rendered = black(
            &Face::new(template, text(""), text(""))
                .unwrap()
                .render(scale(0.0, 100.0), &[])
                .unwrap(),
        );
        let stock = black(&stock(name));
        assert_eq!(
            rows(&rendered, 1..31),
            rows(&stock, 3..33),
            "{name}: the icon moves up 2 rows"
        );
        assert_eq!(
            rows(&rendered, 35..49),
            rows(&stock, 39..53),
            "{name}: the title moves up 4 rows"
        );
        assert!(
            !rows(&rendered, 0..1).contains(&true)
                && !rows(&rendered, 31..35).contains(&true)
                && !rows(&rendered, 49..53).contains(&true),
            "{name}: space around icon and title"
        );
    }
}

#[test]
fn the_scale_ticks_outward_every_5_percent_and_keeps_the_danger_zone_only_on_request()
 {
    let face = Face::new(Template::CpuTemp, text(""), text("")).unwrap();
    let plain = black(&face.render(scale(20.0, 100.0), &[]).unwrap());
    let danger = black(
        &face
            .clone()
            .with_danger_zone(true)
            .render(scale(20.0, 100.0), &[])
            .unwrap(),
    );
    // The scale's inner edge sits at radius 145, outside the stock faces' 137.
    for step in 0..=20u8 {
        let (fraction, bold, percent) =
            (f32::from(step) / 20.0, step % 5 == 0, step * 5);
        assert!(
            inked_near(&plain, on_scale(fraction, 147.0)),
            "every tick rises from the inner edge, at {percent} %"
        );
        assert!(
            !inked_near(&plain, on_scale(fraction, 141.0)),
            "the ticks rise outward from their inner edge, at {percent} %"
        );
        if (1..20).contains(&step) {
            assert_eq!(
                inked_near(&plain, on_scale(fraction, 157.0)),
                bold,
                "only bold ticks reach the outer edge, at {percent} %"
            );
        }
        let (x, y) = on_scale(fraction, if bold { 150.0 } else { 149.0 });
        let width = (x.saturating_sub(3)..=(x + 3).min(199))
            .filter(|x| plain[y * 200 + x])
            .count();
        assert_eq!(
            width,
            if bold { 2 } else { 1 },
            "tick width at {percent} %"
        );
    }
    assert!(
        (0..144).any(|y| plain[y * 200])
            && (0..144).any(|y| plain[y * 200 + 199]),
        "the 0 % and 100 % ticks run to the display edges"
    );
    let at = |degrees: f32, pixels: &[bool]| {
        let (x, y) = on_scale(0.5 + degrees / 80.0, 152.0);
        pixels[y * 200 + x]
    };
    for degrees in [
        30.0,
        34.0,
        38.0,
    ] {
        assert!(
            !at(degrees, &plain) && at(degrees, &danger),
            "the danger zone is drawn only when kept, at {degrees}°"
        );
    }
    assert!(
        !at(26.0, &danger),
        "the danger zone starts past the 80 % tick"
    );
}

#[test]
fn faces_relabel_only_their_numbers_and_validate_their_text() {
    let face = Face::new(Template::CpuTemp, text(""), text("")).unwrap();
    let first = face.render(scale(30.0, 95.0), &[]).unwrap();
    assert_eq!(
        first,
        face.render(scale(30.0, 95.0), &[]).unwrap(),
        "identical faces are byte-identical, so the daemon can skip resending them"
    );
    let changed = differing(
        &black(&first),
        &black(&face.render(scale(32.0, 54.5), &[]).unwrap()),
    );
    assert!(
        !changed.is_empty() && changed.iter().all(|&at| radius(at) >= 163.0),
        "only the numbers outside the arc change: {changed:?}"
    );
    let pixels = black(&first);
    let outside = |columns: std::ops::Range<usize>| {
        (50..144).any(|y| {
            columns
                .clone()
                .any(|x| pixels[y * 200 + x] && radius((x, y)) >= 163.0)
        })
    };
    assert!(
        outside(30..55) && outside(90..110) && outside(145..170),
        "the 25 %, 50 % and 75 % numbers sit outside the arc"
    );
    assert!(
        !outside(0..25) && !outside(175..200),
        "the 0 % and 100 % ticks run off the display and carry no number"
    );
    assert!(
        !rows(&pixels, 115..144).contains(&true),
        "nothing is left below the arc's ends, where the stock numbers and unit were"
    );
    vu1ctl::serial::image::prepare(&first).unwrap();

    let custom = Face::new(Template::Blank, text("Nvme"), text("degrees c"))
        .unwrap()
        .render(scale(20.0, 80.0), &[])
        .unwrap();
    assert_eq!(
        custom,
        Face::new(Template::Blank, text("NVME"), text("DEGREES C"))
            .unwrap()
            .render(scale(20.0, 80.0), &[])
            .unwrap(),
        "text is drawn in capitals"
    );
    let custom = black(&custom);
    let inked = |range: std::ops::Range<usize>,
                 columns: std::ops::Range<usize>| {
        range
            .flat_map(|y| columns.clone().map(move |x| y * 200 + x))
            .any(|at| custom[at])
    };
    assert!(
        inked(15..29, 0..200) && !inked(0..15, 0..200),
        "the title sits at the top, higher than on faces with an icon"
    );
    assert!(
        inked(100..109, 60..140) && !inked(115..144, 0..200),
        "the unit sits inside the arc, nothing below it"
    );

    let labelled = |title: &str, unit: &str| {
        black(
            &Face::new(Template::CpuTemp, text(title), text(unit))
                .unwrap()
                .render(scale(20.0, 80.0), &[])
                .unwrap(),
        )
    };
    let stock_text = labelled("", "");
    let changed = differing(&stock_text, &labelled("", "F"));
    assert!(
        !changed.is_empty()
            && changed.iter().all(|&(_, y)| (100..109).contains(&y)),
        "an own unit replaces only the stock one: {changed:?}"
    );
    let changed = differing(&stock_text, &labelled("CPU", ""));
    assert!(
        !changed.is_empty()
            && changed.iter().all(|&(_, y)| (35..49).contains(&y)),
        "an own title replaces only the stock title artwork: {changed:?}"
    );
    assert!(
        FaceText::try_from_str("CPU → GPU").is_err(),
        "characters outside the lettering are rejected"
    );
    assert!(
        Face::new(Template::Blank, text(&"X".repeat(25)), text("")).is_ok(),
        "long titles drop to the label size"
    );
    assert!(
        Face::new(Template::Blank, text(&"X".repeat(40)), text("")).is_err(),
        "text wider than the display is rejected"
    );
    assert!(
        Face::new(Template::Blank, text(""), text(&"W".repeat(25))).is_err(),
        "so is a unit too wide for its larger lettering"
    );
}

#[test]
fn stalled_dials_show_white_error_on_black_without_numbers() {
    // The box: 10x14 ERROR (72 px wide) padded by 7 px, centred on the 6x9
    // unit from row 100 (rows 91..119), moved down by half of the 25 rows left
    // below it, then up by 5: rows 99..127, the lettering from row 106,
    // covering the unit's rows 100..109.
    let boxed = |(x, y): (usize, usize)| {
        (99..127).contains(&y) && (56..142).contains(&x)
    };
    let screen = black(
        &Picture {
            face: None,
            layout: Layout::DEFAULT,
            scale: None,
            critical: [].into(),
            marks: Vec::new(),
        }
        .render_error()
        .unwrap(),
    );
    let inked: Vec<_> = differing(&screen, &[false; 200 * 144]);
    assert!(
        !inked.is_empty() && inked.iter().copied().all(boxed),
        "only the box is drawn on a blank display: {inked:?}"
    );
    assert!(
        inked.contains(&(56, 99)) && inked.contains(&(141, 126)),
        "the box spans the lettering and its padding: {inked:?}"
    );
    assert!(
        rows(&screen, 99..106)[56..142].iter().all(|&ink| ink)
            && rows(&screen, 106..120)
                .chunks(200)
                .any(|row| row[63..135].contains(&false)),
        "white lettering on a black box"
    );
    let in_box = |pixels: &[bool]| {
        rows(pixels, 99..127)
            .chunks(200)
            .map(|row| row[56..142].to_vec())
            .collect::<Vec<_>>()
    };

    // Numbers moved to the top, clear of the arc's outer edge.
    let face = Face::new(Template::CpuTemp, text(""), text(""))
        .unwrap()
        .with_layout(
            Layout {
                middle_number_top: NumberTop::Row(row(20)),
                quarter_numbers_top: NumberTop::Row(row(30)),
                ..Layout::DEFAULT
            },
            LayoutPatch::default(),
        )
        .unwrap();
    let stalled = black(
        &Picture {
            face: Some(face.clone()),
            layout: face.layout(),
            scale: None,
            critical: [].into(),
            marks: Vec::new(),
        }
        .render_error()
        .unwrap(),
    );
    let changed = differing(
        &black(&face.render(scale(20.0, 80.0), &[]).unwrap()),
        &stalled,
    );
    assert!(
        changed.iter().all(|&at| boxed(at) || radius(at) >= 163.0)
            && changed.iter().any(|&(_, y)| y < 91),
        "a stalled face keeps everything but its numbers, and adds the box: {changed:?}"
    );
    assert_eq!(
        in_box(&stalled),
        in_box(&screen),
        "the same box over the face"
    );

    // A dial whose other sources still read keeps its numbers around the box.
    let picture = Picture {
        face: Some(face.clone()),
        layout: face.layout(),
        scale: Some(scale(20.0, 80.0)),
        critical: [].into(),
        marks: Vec::new(),
    };
    let marked = black(&picture.render_error().unwrap());
    let changed = differing(&black(&picture.render().unwrap()), &marked);
    assert!(
        !changed.is_empty() && changed.iter().copied().all(boxed),
        "only the box is added to the picture: {changed:?}"
    );
    assert_eq!(in_box(&marked), in_box(&screen), "the same box over it");
    let with_unit = |unit: &str| {
        let face = Face::new(Template::Blank, text("CPU"), text(unit)).unwrap();
        black(
            &Picture {
                layout: face.layout(),
                face: Some(face),
                scale: None,
                critical: [].into(),
                marks: Vec::new(),
            }
            .render_error()
            .unwrap(),
        )
    };
    assert_eq!(with_unit("RPM"), with_unit(""), "the box hides the unit");
}

fn inked_in(
    pixels: &[bool],
    rows: Range<usize>,
    columns: Range<usize>,
) -> bool {
    rows.flat_map(|y| columns.clone().map(move |x| y * 200 + x))
        .any(|at| pixels[at])
}

#[test]
fn layouts_move_and_resize_every_part() {
    let face = Face::new(Template::Blank, text("NVME"), text("°C")).unwrap();
    let layout = Layout {
        title_top: NumberTop::Row(row(10)),
        title_size: Some(TextSize::Small),
        unit_top: row(120),
        unit_size: TextSize::Huge,
        middle_number_top: NumberTop::Row(row(50)),
        quarter_numbers_top: NumberTop::Row(row(60)),
        number_size: TextSize::Medium,
        arc_diameter: arc(260),
        major_tick_length: tick(20),
        minor_tick_length: tick(4),
    };
    let pixels = black(
        &face
            .with_layout(layout, LayoutPatch::default())
            .unwrap()
            .render(scale(20.0, 80.0), &[])
            .unwrap(),
    );
    let inked = |rows: Range<usize>, columns: Range<usize>| {
        inked_in(&pixels, rows, columns)
    };
    assert!(
        !inked(0..10, 0..200)
            && inked(10..17, 0..200)
            && !inked(17..50, 0..200),
        "a 5x7 title in rows 10–16"
    );
    assert!(
        inked(50..59, 85..115) && !inked(59..70, 85..115),
        "a 6x9 middle number in rows 50–58"
    );
    assert!(
        !inked(50..60, 25..60)
            && inked(60..69, 25..60)
            && inked(60..69, 140..175),
        "6x9 quarter numbers from row 60, on the 25 % and 75 % ticks' lines"
    );
    assert!(
        !inked(100..120, 80..120)
            && inked(136..138, 80..120)
            && !inked(138..144, 80..120),
        "a 12x18 unit in rows 120–137"
    );
    // An arc of diameter 260 with 20 px bold and 4 px minor ticks.
    assert!(
        !inked_near(&pixels, on_scale(0.5, 127.0))
            && inked_near(&pixels, on_scale(0.5, 132.0))
            && inked_near(&pixels, on_scale(0.5, 148.0))
    );
    assert!(
        inked_near(&pixels, on_scale(0.45, 132.0))
            && !inked_near(&pixels, on_scale(0.45, 138.0))
    );

    // A title size redraws a stock face's title in the face lettering; without one the
    // stock artwork moves to the title top and is drawn over the icon, not instead of it.
    let sized = LayoutPatch {
        title_top: Some(Setting::Set(OrAuto(Some(row(40))))),
        title_size: Some(Setting::Set(OrAuto(Some(TextSize::Small)))),
        ..LayoutPatch::default()
    };
    let sized = Face::new(Template::CpuTemp, text(""), text(""))
        .unwrap()
        .with_layout(Layout::DEFAULT, sized)
        .unwrap();
    let sized = black(&sized.render(scale(20.0, 100.0), &[]).unwrap());
    assert!(
        !inked_in(&sized, 31..40, 0..200)
            && inked_in(&sized, 40..47, 0..200)
            && !inked_in(&sized, 47..53, 0..200)
    );
    let raised = Face::new(Template::CpuTemp, text(""), text(""))
        .unwrap()
        .with_layout(
            Layout {
                title_top: NumberTop::Row(row(20)),
                ..Layout::DEFAULT
            },
            LayoutPatch::default(),
        )
        .unwrap();
    let (raised, stock) = (
        black(&raised.render(scale(20.0, 100.0), &[]).unwrap()),
        black(&stock("cpu-temp")),
    );
    assert!(
        (0..200 * 14).all(|at| !stock[39 * 200 + at] || raised[20 * 200 + at]),
        "the title artwork lands at row 20"
    );
    assert!(
        (0..200 * 30).all(|at| !stock[3 * 200 + at] || raised[200 + at]),
        "the icon stays whole"
    );
}

#[test]
fn layouts_are_validated_against_the_display() {
    let face = Face::new(Template::Blank, text("NVME"), text("°C")).unwrap();
    assert!(
        ArcDiameter::try_make(199).is_err()
            && ArcDiameter::try_make(451).is_err()
            && TickLength::try_make(0).is_err()
            && TickLength::try_make(61).is_err()
            && Row::try_make(144).is_err(),
        "arcs are 200..=450, ticks 1..=60 and rows on the display"
    );
    for (layout, why) in [
        (
            Layout {
                title_top: NumberTop::Row(row(131)),
                ..Layout::DEFAULT
            },
            "a 14-row title from row 131",
        ),
        (
            Layout {
                unit_top: row(136),
                ..Layout::DEFAULT
            },
            "a 9-row unit from row 136",
        ),
        (
            Layout {
                middle_number_top: NumberTop::Row(row(138)),
                ..Layout::DEFAULT
            },
            "a 7-row number from row 138",
        ),
        (
            Layout {
                title_top: NumberTop::Auto([
                    Some(Offset::Add(-16)),
                    None,
                ]),
                ..Layout::DEFAULT
            },
            "an automatic title moved above a blank face's top",
        ),
        (
            Layout {
                arc_diameter: arc(440),
                ..Layout::DEFAULT
            },
            "numbers outside so large an arc leave the top",
        ),
    ] {
        assert!(
            face.clone()
                .with_layout(layout, LayoutPatch::default())
                .is_err(),
            "accepted {why}"
        );
    }
    assert!(
        face.clone()
            .with_layout(
                Layout {
                    arc_diameter: arc(440),
                    middle_number_top: NumberTop::Row(row(0)),
                    quarter_numbers_top: NumberTop::Row(row(0)),
                    ..Layout::DEFAULT
                },
                LayoutPatch::default()
            )
            .is_ok()
    );
    let wide =
        Face::new(Template::Blank, text(""), text("WATTS PER SQUARE")).unwrap();
    assert!(
        wide.with_layout(
            Layout::DEFAULT,
            LayoutPatch {
                unit_size: Some(Setting::Set(TextSize::Huge)),
                ..LayoutPatch::default()
            }
        )
        .is_err(),
        "too wide at 12x18"
    );
}

#[test]
fn face_layouts_inherit_round_trip_and_reject_unknown_values() {
    let dial = |uid: &str, face: &str| {
        format!(
            "[[dial]]\nname = \"n{}\"\nuid = \"{uid}\"\nface = {face}\n[[dial.source]]\nsensor = \"k10temp-pci-00c3/temp1_input\"\nmin = 30.0\nmax = 95.0\n",
            &uid[..4]
        )
    };
    let text = format!(
        "version = 1\n[face_layout]\ntitle_top = 20\narc_diameter = 280\nmiddle_number_top = 40\n\n{}{}",
        dial(
            "000102030405060708090a0b",
            "{ template = \"cpu-temp\", layout = { title_size = \"6x9\", quarter_numbers_top = 90, arc_diameter = 300, middle_number_top = \"auto\" } }"
        ),
        dial(
            "ffffffffffffffffffffffff",
            "{ title = \"X\", unit = \"WATTS PER SQUARE\" }"
        )
    );
    let config = Config::parse(&text).unwrap();
    let face = |config: &Config, index: usize| {
        config.dials[index].face.clone().unwrap()
    };
    // The dial's own values win, then face_layout's, then the built-in default's.
    assert_eq!(
        config.base_layout(),
        Layout {
            title_top: NumberTop::Row(row(20)),
            arc_diameter: arc(280),
            middle_number_top: NumberTop::Row(row(40)),
            ..Layout::DEFAULT
        }
    );
    assert_eq!(
        face(&config, 0).layout(),
        Layout {
            title_top: NumberTop::Row(row(20)),
            title_size: Some(TextSize::Medium),
            quarter_numbers_top: NumberTop::Row(row(90)),
            arc_diameter: arc(300),
            ..Layout::DEFAULT
        }
    );
    assert_eq!(face(&config, 1).layout(), config.base_layout());
    assert_eq!(Config::parse(&config.to_toml().unwrap()).unwrap(), config);

    let mut edited = config.clone();
    edited
        .set_face_layout(LayoutPatch {
            unit_top: Some(Setting::Set(row(110))),
            ..LayoutPatch::default()
        })
        .unwrap();
    assert_eq!(
        (
            face(&edited, 0).layout().unit_top,
            face(&edited, 0).layout().title_top,
            face(&edited, 1).layout().arc_diameter
        ),
        (row(110), NumberTop::AUTO, arc(290)),
        "faces follow a new default, and values it no longer sets fall back to the built-in ones"
    );
    assert_eq!(
        face(&edited, 0).layout().arc_diameter,
        arc(300),
        "a dial's own values stay"
    );
    for patch in [
        LayoutPatch {
            arc_diameter: Some(Setting::Offset(Offset::Add(-100))),
            ..LayoutPatch::default()
        },
        LayoutPatch {
            unit_size: Some(Setting::Set(TextSize::Huge)),
            ..LayoutPatch::default()
        },
    ] {
        let mut rejected = config.clone();
        assert!(
            rejected.set_face_layout(patch).is_err() && rejected == config,
            "{patch:?} is rejected without changing anything"
        );
    }

    let plain = Config::parse(&format!(
        "version = 1\n{}",
        dial("000102030405060708090a0b", "{ template = \"cpu-temp\" }")
    ))
    .unwrap();
    assert!(
        !plain.to_toml().unwrap().contains("layout"),
        "unset layouts are not written"
    );
    for bad in [
        "arc_diameter = 100",
        "title_tops = 3",
        "unit_size = \"7x9\"",
        "title_top = -1",
        "title_size = \"big\"",
    ] {
        assert!(
            Config::parse(&format!(
                "version = 1\n{}",
                dial(
                    "000102030405060708090a0b",
                    &format!(
                        "{{ template = \"cpu-temp\", layout = {{ {bad} }} }}"
                    )
                )
            ))
            .is_err(),
            "accepted {bad}"
        );
        assert!(
            Config::parse(&format!("version = 1\n[face_layout]\n{bad}\n"))
                .is_err(),
            "accepted face_layout {bad}"
        );
    }
}

#[test]
fn layout_values_are_absolute_or_offsets_from_the_inherited_value() {
    assert_eq!(Setting::<Row>::parse("30"), Ok(Setting::Set(row(30))));
    assert_eq!(
        Setting::<Row>::parse("5+"),
        Ok(Setting::Offset(Offset::Add(5)))
    );
    assert_eq!(
        Setting::<Row>::parse("5-"),
        Ok(Setting::Offset(Offset::Add(-5)))
    );
    assert_eq!(
        Setting::<Row>::parse("%10"),
        Ok(Setting::Offset(Offset::Percent(percent(10))))
    );
    assert_eq!(
        Setting::<Row>::parse("%10-"),
        Ok(Setting::Offset(Offset::Percent(percent(-10))))
    );
    assert_eq!(
        Setting::<OrAuto<Row>>::parse("auto"),
        Ok(Setting::Set(OrAuto(None)))
    );
    assert_eq!(
        Setting::<TextSize>::parse("6x9"),
        Ok(Setting::Set(TextSize::Medium))
    );
    for bad in [
        "+5",
        "-5",
        " 5",
        "10%",
        "%-10",
        "%5+",
        "%101-",
        "5+-",
        "+",
        "-",
        "%",
        "x",
        "x+",
        "144",
    ] {
        assert!(Setting::<Row>::parse(bad).is_err(), "accepted {bad}");
    }

    // face_layout offsets apply to the built-in values, a dial's to face_layout's.
    let text = "version = 1\n[face_layout]\ntitle_top = \"5-\"\narc_diameter = \"%10\"\nunit_size = \"1+\"\nmiddle_number_top = \"4+\"\n\n\
        [[dial]]\nname = \"cpu\"\nuid = \"000102030405060708090a0b\"\n\
        face = { template = \"cpu-temp\", layout = { title_top = \"%10-\", unit_size = \"%50\", middle_number_top = \"2-\", arc_diameter = \"11+\" } }\n\
        [[dial.source]]\nsensor = \"k10temp-pci-00c3/temp1_input\"\nmin = 30.0\nmax = 95.0\n";
    let config = Config::parse(text).unwrap();
    let auto = |offsets: [Option<Offset>; 2]| NumberTop::Auto(offsets);
    assert_eq!(
        config.base_layout(),
        Layout {
            title_top: auto([
                Some(Offset::Add(-5)),
                None
            ]),
            arc_diameter: arc(319),
            unit_size: TextSize::Large,
            middle_number_top: auto([
                Some(Offset::Add(4)),
                None
            ]),
            ..Layout::DEFAULT
        }
    );
    let face = config.dials[0].face.clone().unwrap();
    // The automatic title moved 5 up, then by 10 % less; 319 + 11; 10x14 scaled by 50 % is 21 rows tall, nearest 12x18; the automatic place moved 4 down, then 2 up.
    assert_eq!(
        face.layout(),
        Layout {
            title_top: auto([
                Some(Offset::Add(-5)),
                Some(Offset::Percent(percent(-10)))
            ]),
            arc_diameter: arc(330),
            unit_size: TextSize::Huge,
            middle_number_top: auto([
                Some(Offset::Add(4)),
                Some(Offset::Add(-2))
            ]),
            ..Layout::DEFAULT
        }
    );
    let written = config.to_toml().unwrap();
    assert!(
        written.contains("title_top = \"%10-\"")
            && written.contains("middle_number_top = \"2-\"")
            && written.contains("arc_diameter = \"11+\""),
        "{written}"
    );
    assert_eq!(Config::parse(&written).unwrap(), config);

    // An offset from a fixed row stays a row.
    let mut fixed = config.clone();
    fixed
        .set_face_layout(LayoutPatch {
            middle_number_top: Some(Setting::Set(OrAuto(Some(row(50))))),
            ..LayoutPatch::default()
        })
        .unwrap();
    assert_eq!(
        fixed.dials[0]
            .face
            .as_ref()
            .unwrap()
            .layout()
            .middle_number_top,
        NumberTop::Row(row(48))
    );

    // Sizes step through 5x7, 6x9, 10x14 and 12x18; an automatic title size steps from 10x14.
    let apply = |patch: LayoutPatch| patch.apply(Layout::DEFAULT);
    assert_eq!(
        apply(LayoutPatch {
            title_size: Some(Setting::Offset(Offset::Add(-1))),
            ..LayoutPatch::default()
        })
        .unwrap()
        .title_size,
        Some(TextSize::Medium)
    );
    assert_eq!(
        apply(LayoutPatch {
            number_size: Some(Setting::Offset(Offset::Percent(percent(-50)))),
            ..LayoutPatch::default()
        })
        .unwrap()
        .number_size,
        TextSize::Small
    );
    for patch in [
        LayoutPatch {
            title_top: Some(Setting::Offset(Offset::Add(-36))),
            ..LayoutPatch::default()
        },
        LayoutPatch {
            unit_size: Some(Setting::Offset(Offset::Add(3))),
            ..LayoutPatch::default()
        },
        LayoutPatch {
            number_size: Some(Setting::Offset(Offset::Add(-1))),
            ..LayoutPatch::default()
        },
    ] {
        assert!(
            apply(patch).and_then(|layout| layout.validate()).is_err(),
            "{patch:?} leaves its value's range"
        );
    }
}

#[test]
fn face_and_auto_range_round_trip_and_need_their_parts() {
    let text = "version = 1\ndefault_auto_range_aim = 20\n[[dial]]\nname = \"cpu\"\nuid = \"000102030405060708090a0b\"\nface = { template = \"cpu-temp\", danger_zone = true }\n[[dial.source]]\nsensor = \"k10temp-pci-00c3/temp1_input\"\nmin = 30.0\nmax = 95.0\nauto_range = { window_ms = 1800000, settle_ms = 5000, min_zoom = 10.0, start_around = 10.0, aim = 80 }\n";
    let config = Config::parse(text).unwrap();
    assert_eq!(
        config.dials[0]
            .face
            .as_ref()
            .map(|face| (face.template(), face.danger_zone())),
        Some((Template::CpuTemp, true))
    );
    assert_eq!(
        config.dials[0].sources[0]
            .auto_range
            .map(|auto| auto.window().get()),
        Some(Duration::from_secs(1800))
    );
    assert_eq!(
        config.dials[0].sources[0]
            .auto_range
            .and_then(|auto| auto.start_around()),
        Some(span(10.0))
    );
    assert_eq!(
        (
            config.default_aim,
            config.dials[0].sources[0]
                .auto_range
                .and_then(|auto| auto.aim())
        ),
        (aim(20), aim(80))
    );
    assert_eq!(Config::parse(&config.to_toml().unwrap()).unwrap(), config);
    let custom = Config::parse(&text.replace(
        "template = \"cpu-temp\"",
        "title = \"CPU TEMP\", unit = \"°C\"",
    ))
    .unwrap();
    assert_eq!(
        custom.dials[0]
            .face
            .as_ref()
            .map(|face| (face.template(), face.title().as_str())),
        Some((Template::Blank, "CPU TEMP")),
        "title and unit alone mean the blank face"
    );
    assert_eq!(Config::parse(&custom.to_toml().unwrap()).unwrap(), custom);
    let own_unit = Config::parse(&text.replace(
        "template = \"cpu-temp\"",
        "template = \"cpu-temp\", unit = \"F\"",
    ))
    .unwrap();
    assert_eq!(
        own_unit.dials[0]
            .face
            .as_ref()
            .map(|face| (face.template(), face.unit().as_str())),
        Some((Template::CpuTemp, "F")),
        "a stock face takes an own unit"
    );
    assert_eq!(
        Config::parse(&own_unit.to_toml().unwrap()).unwrap(),
        own_unit
    );
    let dial = "version = 1\n[[dial]]\nname = \"cpu\"\nuid = \"000102030405060708090a0b\"\n";
    let sensor = "[[dial.source]]\nsensor = \"k10temp-pci-00c3/temp1_input\"\nmin = 30.0\nmax = 95.0\n";
    for bad in [
        format!(
            "{dial}[[dial.source]]\nauto_range = {{ window_ms = 60000, settle_ms = 5000, min_zoom = 1.0 }}\n"
        ),
        format!(
            "{dial}auto_range = {{ window_ms = 60000, settle_ms = 5000, min_zoom = 1.0 }}\n{sensor}"
        ),
        format!(
            "{dial}{sensor}auto_range = {{ window_ms = 60000, settle_ms = 61000, min_zoom = 1.0 }}\n"
        ),
        format!(
            "{dial}{sensor}auto_range = {{ window_ms = 60000, settle_ms = 5000, min_zoom = 1.0, start_around = -3.0 }}\n"
        ),
        format!(
            "{dial}{sensor}auto_range = {{ window_ms = 60000, settle_ms = 5000, min_span = 1.0 }}\n"
        ),
        format!(
            "{dial}{sensor}auto_range = {{ window_ms = 60000, settle_ms = 5000, min_zoom = 1.0, aim = 101 }}\n"
        ),
        format!("{dial}face = {{ template = \"cpu-heat\" }}\n{sensor}"),
    ] {
        assert!(Config::parse(&bad).is_err(), "accepted {bad}");
    }
}

#[test]
fn cpu_load_turns_auto_range_on_unless_the_source_says_none() {
    let dial = |body: &str| {
        Config::parse(&format!(
            "version = 1\n[[dial]]\nname = \"load\"\nuid = \"000102030405060708090a0b\"\n[[dial.source]]\npreset = \"cpu-load\"\n{body}"
        ))
        .unwrap()
    };
    let given = Preset::CpuLoad.auto_range();
    assert!(given.is_some());
    let plain = dial("");
    assert_eq!(plain.dials[0].sources[0].auto_range, given);
    assert!(
        !plain.to_toml().unwrap().contains("auto_range"),
        "the preset's own settings are not written"
    );

    let off = dial("auto_range = \"none\"\n");
    assert_eq!(off.dials[0].sources[0].auto_range, None);
    assert_eq!(Config::parse(&off.to_toml().unwrap()).unwrap(), off);

    let aimed = dial("auto_range = { aim = 30, ceiling = 90.0 }\n");
    let auto = aimed.dials[0].sources[0].auto_range.unwrap();
    assert_eq!(
        (auto.window(), auto.min_zoom(), auto.aim(), auto.ceiling()),
        (
            given.unwrap().window(),
            given.unwrap().min_zoom(),
            aim(30),
            Some(reading(90.0))
        ),
        "absent keys take the preset's"
    );
    let text = aimed.to_toml().unwrap();
    assert!(!text.contains("window_ms"), "only its own keys: {text}");
    assert_eq!(Config::parse(&text).unwrap(), aimed);

    assert!(
        Config::parse(
            "version = 1\n[[dial]]\nname = \"cpu\"\nuid = \"000102030405060708090a0b\"\n[[dial.source]]\nsensor = \"k10temp-pci-00c3/temp1_input\"\nmin = 30.0\nmax = 95.0\nauto_range = { aim = 30 }\n"
        )
        .is_err(),
        "without a preset auto-range, window, settle and zoom are needed"
    );
}

#[test]
fn critical_sections_follow_sensor_values_and_the_active_scale() {
    let config = Config::parse(
        r#"version = 1
[[dial]]
name = "cpu"
uid = "000102030405060708090a0b"
critical = ["0..23", "32..1112"]
"#,
    )
    .unwrap();
    let critical = &config.dials[0].critical;
    let face = Face::new(Template::Blank, text(""), text("")).unwrap();
    let pixel = |pixels: &[bool], fraction, radius| {
        let (x, y) = on_scale(fraction, radius);
        pixels[y * 200 + x]
    };
    let normal = black(&face.render(scale(0.0, 100.0), &[]).unwrap());
    let highlighted = black(&face.render(scale(0.0, 100.0), critical).unwrap());
    // White tick strokes and black gaps on both sides of the safe 23..32 gap.
    for fraction in [
        0.2,
        0.35,
        0.5,
        0.75,
    ] {
        assert!(pixel(&normal, fraction, 148.0));
        assert!(
            !pixel(&highlighted, fraction, 148.0),
            "white tick at {fraction}"
        );
    }
    for fraction in [
        0.175,
        0.375,
        0.525,
        0.975,
    ] {
        assert!(!pixel(&normal, fraction, 155.0));
        assert!(
            pixel(&highlighted, fraction, 155.0),
            "black band at {fraction}"
        );
    }
    assert!(pixel(&highlighted, 0.25, 148.0), "safe tick remains black");
    assert!(!pixel(&highlighted, 0.275, 155.0), "safe gap remains white");
    assert_eq!(rows(&normal, 0..50), rows(&highlighted, 0..50));

    // A zoom wholly inside the safe gap removes the highlight; it is not a
    // fixed percentage wedge. Reversed scales mirror the sensor intervals.
    assert_eq!(
        face.render(scale(24.0, 31.0), critical).unwrap(),
        face.render(scale(24.0, 31.0), &[]).unwrap(),
    );
    let reversed = black(&face.render(scale(100.0, 0.0), critical).unwrap());
    assert!(pixel(&reversed, 0.75, 148.0));
    assert!(!pixel(&reversed, 0.65, 148.0));
    assert!(!pixel(&reversed, 0.725, 155.0));
    assert!(pixel(&reversed, 0.625, 155.0));
}

#[test]
fn critical_ranges_include_endpoints_and_follow_custom_arc_geometry() {
    let config = Config::parse(
        r#"version = 1
[[dial]]
name = "cpu"
uid = "000102030405060708090a0b"
critical = ["-0.5..0", "-0.25..0.25", "0.5..0.5"]
"#,
    )
    .unwrap();
    let face = Face::new(Template::Blank, text(""), text(""))
        .unwrap()
        .with_layout(
            Layout {
                arc_diameter: arc(260),
                major_tick_length: tick(20),
                minor_tick_length: tick(4),
                ..Layout::DEFAULT
            },
            LayoutPatch::default(),
        )
        .unwrap();
    let pixels = black(
        &face
            .render(scale(-1.0, 1.0), &config.dials[0].critical)
            .unwrap(),
    );
    for fraction in [
        0.25,
        0.5,
        0.75,
    ] {
        let (x, y) = on_scale(fraction, 138.0);
        assert!(
            !pixels[y * 200 + x],
            "closed endpoint's tick is white at {fraction}"
        );
        assert!(
            pixels[y * 200 + x + 2],
            "white endpoint's tick has a black surround"
        );
    }
    for fraction in [
        0.275,
        0.475,
        0.575,
    ] {
        let (x, y) = on_scale(fraction, 140.0);
        assert!(
            pixels[y * 200 + x],
            "overlapping intervals form one black band"
        );
    }
    let (x, y) = on_scale(0.675, 140.0);
    assert!(!pixels[y * 200 + x], "out-of-range gap stays white");
}
