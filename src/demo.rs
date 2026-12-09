//! `vu1ctl demo`: every online dial pretends to be a random gauge and acts out
//! scenes of 20–45 s, each with its own generated face, needle motion and
//! backlight effect. Some scenes also zoom their range mid-way, relabelling the
//! face the way an automatic range does.
use std::collections::{
    BTreeMap,
    BTreeSet,
};
use std::f64::consts::TAU;
use std::sync::Arc;
use std::sync::atomic::{
    AtomicBool,
    Ordering,
};
use std::time::{
    Duration,
    Instant,
    SystemTime,
};

use serde_json::{
    Value,
    json,
};

use crate::sensors::binding::{
    Scale,
    SensorValue,
    sensor_value,
};
use crate::sensors::face::{
    Face,
    FaceText,
    Picture,
    Template,
};
use crate::sensors::output::Output;
use crate::sensors::range::fit;
use crate::sensors::stream::{
    Reporter,
    wait_until,
};
use crate::serial::backlight::{
    ColorChannel,
    Rgb,
};
use crate::serial::device::DialUid;
use crate::serial::needle::Percent;
use crate::server::rpc::RpcError;
use crate::server::target::Target;

const TICK: Duration = Duration::from_millis(200);
const REFRESH: Duration = Duration::from_secs(10);
const RECONNECT: Duration = Duration::from_secs(2);
const SCENE_SECONDS: (f64, f64) = (20.0, 45.0);

/// Something a dial can pretend to measure, in its own units.
struct Gauge {
    template: Template,
    title: &'static str,
    unit: &'static str,
    low: SensorValue,
    high: SensorValue,
    rest: f64,
}
impl Gauge {
    fn name(&self) -> &'static str {
        if self.title.is_empty() {
            self.template.name()
        }
        else {
            self.title
        }
    }
    fn face(&self) -> Result<Face, RpcError> {
        Face::new(
            self.template,
            FaceText::parse("title", self.title)?,
            FaceText::parse("unit", self.unit)?,
        )
    }
}
const GAUGES: &[Gauge] = &[
    Gauge {
        template: Template::CpuTemp,
        title: "",
        unit: "",
        low: sensor_value!(30.0),
        high: sensor_value!(90.0),
        rest: 48.0,
    },
    Gauge {
        template: Template::GpuTemp,
        title: "",
        unit: "",
        low: sensor_value!(30.0),
        high: sensor_value!(90.0),
        rest: 42.0,
    },
    Gauge {
        template: Template::CpuLoad,
        title: "",
        unit: "",
        low: sensor_value!(0.0),
        high: sensor_value!(40.0),
        rest: 25.0,
    },
    Gauge {
        template: Template::GpuLoad,
        title: "",
        unit: "",
        low: sensor_value!(0.0),
        high: sensor_value!(100.0),
        rest: 15.0,
    },
    Gauge {
        template: Template::FanSpeed,
        title: "",
        unit: "",
        low: sensor_value!(0.0),
        high: sensor_value!(2000.0),
        rest: 900.0,
    },
    Gauge {
        template: Template::Blank,
        title: "NVME TEMP",
        unit: "°C",
        low: sensor_value!(25.0),
        high: sensor_value!(80.0),
        rest: 40.0,
    },
    Gauge {
        template: Template::Blank,
        title: "WATER",
        unit: "°C",
        low: sensor_value!(20.0),
        high: sensor_value!(50.0),
        rest: 31.0,
    },
    Gauge {
        template: Template::Blank,
        title: "POWER",
        unit: "WATTS",
        low: sensor_value!(0.0),
        high: sensor_value!(400.0),
        rest: 120.0,
    },
    Gauge {
        template: Template::Blank,
        title: "NETWORK",
        unit: "MB/S",
        low: sensor_value!(0.0),
        high: sensor_value!(125.0),
        rest: 8.0,
    },
    Gauge {
        template: Template::Blank,
        title: "MEMORY",
        unit: "%",
        low: sensor_value!(0.0),
        high: sensor_value!(100.0),
        rest: 55.0,
    },
    Gauge {
        template: Template::Blank,
        title: "VCORE",
        unit: "VOLTS",
        low: sensor_value!(0.8),
        high: sensor_value!(1.5),
        rest: 1.1,
    },
];

#[derive(Clone, Copy, Debug)]
enum Motion {
    /// Wanders around the resting value, with occasional spikes.
    Drift,
    /// Sweeps smoothly over the whole range and back.
    Sweep { period: f64 },
    /// Holds a level, then moves to another.
    Steps,
}

#[derive(Clone, Copy, Debug)]
enum Lighting {
    /// Green up to 60 %, amber up to 85 %, then red.
    Traffic,
    /// Blue at 0 % through to red at 100 %.
    Heat,
    /// Around the colour wheel once per period.
    Rainbow { period: f64 },
    /// One colour for the whole scene.
    Fixed(Rgb),
}

/// One dial's current act.
struct Scene {
    gauge: &'static Gauge,
    face: Face,
    scale: Scale,
    motion: Motion,
    lighting: Lighting,
    value: f64,
    target: f64,
    spiking: bool,
    next_change: Instant,
    started: Instant,
    zoom: Option<Instant>,
    ends: Instant,
}

impl Scene {
    /// A random gauge, motion and lighting. The needle starts at the bottom of the
    /// scale and rises into the act.
    fn new(
        rng: &mut Rng,
        uid: DialUid,
        now: Instant,
    ) -> Self {
        let gauge = &GAUGES[rng.below(GAUGES.len())];
        let face = gauge
            .face()
            .expect("demo gauges have drawable faces")
            .with_danger_zone(rng.chance(0.3));
        let scale = Scale::new(gauge.low, gauge.high)
            .expect("demo gauges have valid ranges");
        let motion = match rng.below(4) {
            0 | 1 => Motion::Drift,
            2 => Motion::Sweep {
                period: rng.range(4.0, 10.0),
            },
            _ => Motion::Steps,
        };
        let lighting = match rng.below(4) {
            0 => Lighting::Traffic,
            1 => Lighting::Heat,
            2 => Lighting::Rainbow {
                period: rng.range(6.0, 15.0),
            },
            _ => Lighting::Fixed(hue(30.0 * rng.below(12) as f64)),
        };
        let length = rng.range(SCENE_SECONDS.0, SCENE_SECONDS.1);
        let zoom = (matches!(motion, Motion::Drift) && rng.chance(0.5))
            .then(|| now + seconds(length * rng.range(0.4, 0.6)));
        tracing::info!(dial = %uid, gauge = gauge.name(), ?motion, ?lighting, zoom = zoom.is_some(), "new scene");
        Self {
            gauge,
            face,
            scale,
            motion,
            lighting,
            value: gauge.low.raw(),
            target: gauge.rest,
            spiking: false,
            next_change: now,
            started: now,
            zoom,
            ends: now + seconds(length),
        }
    }
    /// Moves the value on by `dt` seconds.
    fn advance(
        &mut self,
        rng: &mut Rng,
        uid: DialUid,
        now: Instant,
        dt: f64,
    ) {
        let (low, high, rest) =
            (self.gauge.low.raw(), self.gauge.high.raw(), self.gauge.rest);
        let span = high - low;
        match self.motion {
            Motion::Drift => {
                if now >= self.next_change {
                    self.spiking = !self.spiking && rng.chance(0.4);
                    self.target = if self.spiking {
                        rng.range(rest, high)
                    }
                    else {
                        rest
                    };
                    self.next_change = now
                        + seconds(if self.spiking {
                            rng.range(2.0, 4.0)
                        }
                        else {
                            rng.range(3.0, 8.0)
                        });
                }
                self.value += (self.target - self.value) * ease(dt, 1.5)
                    + span * 0.02 * rng.range(-1.0, 1.0);
            }
            Motion::Sweep { period } => {
                self.value = low
                    + span
                        * (0.5
                            - 0.5
                                * (TAU
                                    * now
                                        .duration_since(self.started)
                                        .as_secs_f64()
                                    / period)
                                    .cos())
            }
            Motion::Steps => {
                if now >= self.next_change {
                    self.target = rng.range(low, high);
                    self.next_change = now + seconds(rng.range(1.5, 4.0));
                }
                self.value += (self.target - self.value) * ease(dt, 0.4);
            }
        }
        self.value = self.value.clamp(low, high);
        if self.zoom.is_some_and(|at| now >= at) {
            self.zoom = None;
            if let Some((min, max)) = fit(
                self.value - span * 0.2,
                self.value + span * 0.2,
                self.value,
                0.5,
                span * 0.1,
                None,
            ) && let (Ok(from), Ok(to)) =
                (SensorValue::try_make(min), SensorValue::try_make(max))
                && let Ok(scale) = Scale::new(from, to)
            {
                tracing::info!(dial = %uid, min, max, "range zoomed");
                self.scale = scale;
            }
        }
    }
    fn color(
        &self,
        percent: Percent,
        now: Instant,
    ) -> Rgb {
        let fraction = percent.into_f64() / 100.0;
        match self.lighting {
            Lighting::Traffic => match percent.raw() {
                0..=60 => rgb(0, 255, 0),
                61..=85 => rgb(255, 128, 0),
                _ => rgb(255, 0, 0),
            },
            // Stepped so the backlight changes with the needle, not on every percent.
            Lighting::Heat => hue(240.0 - (fraction * 20.0).round() * 12.0),
            Lighting::Rainbow { period } => {
                hue((now.duration_since(self.started).as_secs_f64() / period
                    * 24.0)
                    .round()
                    * 15.0)
            }
            Lighting::Fixed(color) => color,
        }
    }
}

/// What each dial last received; anything else is sent.
#[derive(Default)]
struct Sent {
    face: Option<(Face, Scale)>,
    value: Option<Percent>,
    color: Option<Rgb>,
}

fn deliver(
    output: &mut Output,
    uid: DialUid,
    scene: &Scene,
    sent: &mut Sent,
    now: Instant,
) -> Result<(), RpcError> {
    // The face first, so the needle moves on the scale it belongs to.
    if !matches!(&sent.face, Some((face, scale)) if *face == scene.face && *scale == scene.scale)
    {
        let picture = Picture {
            face: Some(scene.face.clone()),
            layout: scene.face.layout(),
            scale: Some(scene.scale),
            critical: Arc::from([]),
            marks: Vec::new(),
        };
        output.set_image(uid, &picture.render()?)?;
        sent.face = Some((scene.face.clone(), scene.scale));
    }
    let Some(percent) = SensorValue::try_make(scene.value)
        .ok()
        .and_then(|value| scene.scale.percent(value))
    else {
        return Ok(());
    };
    if sent.value != Some(percent) {
        output.set_value(uid, percent)?;
        sent.value = Some(percent);
    }
    let color = scene.color(percent, now);
    if sent.color != Some(color) {
        output.set_backlight(uid, color)?;
        sent.color = Some(color);
    }
    Ok(())
}

/// Runs the demo on every online dial until `stop` is set or `duration` passes.
/// The dials keep whatever the demo showed last.
pub fn run(
    target: Target,
    timeout: Duration,
    duration: Option<Duration>,
    stop: &AtomicBool,
) -> Result<Value, RpcError> {
    let mut output = Output::open(target, timeout)?;
    let result = show(
        &mut output,
        duration.map(|duration| Instant::now() + duration),
        stop,
    );
    output.close()?;
    Ok(result)
}

fn show(
    output: &mut Output,
    until: Option<Instant>,
    stop: &AtomicBool,
) -> Value {
    let mut rng = Rng::from_clock();
    let mut report = Reporter::default();
    let (mut scenes, mut sent, mut online, mut performed) = (
        BTreeMap::<DialUid, Scene>::new(),
        BTreeMap::<DialUid, Sent>::new(),
        BTreeSet::new(),
        BTreeSet::new(),
    );
    let mut count = 0u64;
    let start = Instant::now();
    let (mut next_connect, mut next_refresh, mut next_tick, mut last) =
        (start, start, start, start);
    while !stop.load(Ordering::Acquire)
        && until.is_none_or(|until| Instant::now() < until)
    {
        let now = Instant::now();
        if !output.connected() && now >= next_connect {
            match output.connect() {
                Ok(()) => {
                    report.clear("connection");
                    // A reconnected daemon may have restarted with zeroed dials.
                    sent.clear();
                    next_refresh = now;
                }
                Err(error) => {
                    report.problem("connection", format!("cannot reach the target, retrying in {} s: {error}", RECONNECT.as_secs()));
                    next_connect = now + RECONNECT;
                }
            }
        }
        if output.connected() && now >= next_refresh {
            next_refresh = now + REFRESH;
            if output.direct() && online.is_empty() {
                match output.provision(stop) {
                    Ok(()) => {}
                    // Interrupted: leave at once, closing the output stops it.
                    Err(_) if stop.load(Ordering::Acquire) => break,
                    Err(error) => report.problem(
                        "provision",
                        format!("provisioning failed: {error}"),
                    ),
                }
            }
            match output.online() {
                Ok(dials) => {
                    // A dial that reappears may have lost its state: resend everything to it.
                    for uid in dials.difference(&online) {
                        sent.remove(uid);
                    }
                    online = dials;
                    if online.is_empty() {
                        report.problem("dial list", "no dials online".into());
                    }
                    else {
                        report.clear("dial list");
                    }
                }
                Err(error) => report.problem(
                    "dial list",
                    format!("dial list refresh failed: {error}"),
                ),
            }
        }
        let dt = now.duration_since(last).as_secs_f64().min(1.0);
        last = now;
        for &uid in &online {
            if !output.connected() {
                break;
            }
            if scenes.get(&uid).is_none_or(|scene| now >= scene.ends) {
                count += 1;
                scenes.insert(uid, Scene::new(&mut rng, uid, now));
            }
            let Some(scene) = scenes.get_mut(&uid)
            else {
                continue;
            };
            scene.advance(&mut rng, uid, now, dt);
            let key = format!("dial {uid}");
            match deliver(output, uid, scene, sent.entry(uid).or_default(), now)
            {
                Ok(()) => {
                    report.clear(&key);
                    performed.insert(uid);
                }
                Err(error) => {
                    report.problem(&key, format!("update failed: {error}"))
                }
            }
        }
        if !output.connected() {
            report.problem(
                "connection",
                "connection to the target was lost".into(),
            );
            next_connect = Instant::now();
        }
        next_tick += TICK;
        let now = Instant::now();
        if next_tick <= now {
            next_tick = now + TICK;
        }
        wait_until(until.map_or(next_tick, |until| next_tick.min(until)), stop);
    }
    json!({"stopped": true, "dials": performed.len(), "scenes": count})
}

fn seconds(value: f64) -> Duration {
    Duration::from_secs_f64(value)
}
/// The share of the remaining distance covered in `dt` seconds with time constant `tau`.
fn ease(
    dt: f64,
    tau: f64,
) -> f64 {
    1.0 - (-dt / tau).exp()
}
fn rgb(
    red: u8,
    green: u8,
    blue: u8,
) -> Rgb {
    Rgb {
        red: ColorChannel::make(red),
        green: ColorChannel::make(green),
        blue: ColorChannel::make(blue),
    }
}
/// A fully saturated colour at `degrees` around the colour wheel.
fn hue(degrees: f64) -> Rgb {
    let sector = degrees.rem_euclid(360.0) / 60.0;
    let rising = ((1.0 - (sector % 2.0 - 1.0).abs()) * 255.0).round() as u8;
    match sector as u8 {
        0 => rgb(255, rising, 0),
        1 => rgb(rising, 255, 0),
        2 => rgb(0, 255, rising),
        3 => rgb(0, rising, 255),
        4 => rgb(rising, 0, 255),
        _ => rgb(255, 0, rising),
    }
}

/// SplitMix64: plenty for picking scenes, no dependency.
struct Rng(u64);
impl Rng {
    fn from_clock() -> Self {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos() as u64);
        Self(nanos ^ u64::from(std::process::id()).rotate_left(32))
    }
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    /// Uniform in [0, 1).
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn range(
        &mut self,
        low: f64,
        high: f64,
    ) -> f64 {
        low + (high - low) * self.unit()
    }
    fn below(
        &mut self,
        count: usize,
    ) -> usize {
        ((self.unit() * count as f64) as usize).min(count - 1)
    }
    fn chance(
        &mut self,
        probability: f64,
    ) -> bool {
        self.unit() < probability
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_gauge_builds_its_face_and_range() {
        for gauge in GAUGES {
            let scale = Scale::new(gauge.low, gauge.high).unwrap();
            let face = gauge.face().unwrap();
            Picture {
                layout: face.layout(),
                face: Some(face),
                scale: Some(scale),
                critical: Arc::from([]),
                marks: Vec::new(),
            }
            .render()
            .unwrap();
            assert!(
                (gauge.low.raw()..=gauge.high.raw()).contains(&gauge.rest),
                "{}",
                gauge.name()
            );
        }
    }

    #[test]
    fn hues_cover_the_wheel() {
        assert_eq!(hue(0.0), rgb(255, 0, 0));
        assert_eq!(hue(120.0), rgb(0, 255, 0));
        assert_eq!(hue(240.0), rgb(0, 0, 255));
        assert_eq!(hue(360.0), rgb(255, 0, 0));
        assert_eq!(hue(-60.0), rgb(255, 0, 255));
    }

    #[test]
    fn scenes_stay_on_their_gauge() {
        let mut rng = Rng(7);
        let uid: DialUid = "000102030405060708090a0b".parse().unwrap();
        let start = Instant::now();
        for _ in 0..50 {
            let mut scene = Scene::new(&mut rng, uid, start);
            for step in 1..=300 {
                scene.advance(
                    &mut rng,
                    uid,
                    start + TICK * step,
                    TICK.as_secs_f64(),
                );
                assert!(
                    (scene.gauge.low.raw()..=scene.gauge.high.raw())
                        .contains(&scene.value)
                );
                assert!(
                    SensorValue::try_make(scene.value).is_ok_and(|value| scene
                        .scale
                        .percent(value)
                        .is_some())
                );
            }
        }
    }
}
