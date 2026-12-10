use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{
    AtomicUsize,
    Ordering,
};
use std::time::Duration;

use vu1ctl::args::{
    COLORS,
    parse_color,
};
use vu1ctl::os::{
    HardwareSensors,
    host,
};
use vu1ctl::sensors::binding::{
    ARC_GAP,
    ARC_THICKNESS,
    AverageTime,
    BAR_THICKNESS,
    Backlight,
    Backoff,
    BackoffDelay,
    CommandTimeout,
    Curve,
    Defaults,
    Delta,
    DialBinding,
    MarkRange,
    NUMBER_DECIMALS,
    PollInterval,
    RedrawInterval,
    Rule,
    Scale,
    ScaleSetting,
    SensorValue,
    Settings,
    Sink,
    SourceBinding,
    moving_average,
};
use vu1ctl::sensors::config::{
    Config,
    SourceKey,
    SourceKind,
};
use vu1ctl::sensors::config_store::{
    self,
    Saved,
};
use vu1ctl::sensors::face::{
    Column,
    Mark,
    Row,
    Side,
    TextSize,
};
use vu1ctl::sensors::input::{
    External,
    Input,
};
use vu1ctl::sensors::lhm::LhmUrl;
use vu1ctl::sensors::matching::{
    DialMatch,
    DialRef,
    EntryName,
};
use vu1ctl::serial::backlight::{
    ColorChannel,
    Rgb,
};
use vu1ctl::serial::device::DialUid;
use vu1ctl::serial::needle::Percent;

struct TempDir(PathBuf);
impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "vu1ctl-config-{label}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const UID: &str = "000102030405060708090a0b";
const PLAN_EXAMPLE: &str = r#"version = 1
interval_ms = 500                      # 200..=60000
# sensors_command = "/usr/bin/sensors" # default: `sensors` on PATH
# sensors_timeout_ms = 2000
# sysfs_root = "/sys"

[[dial]]
name = "cpu"
uid = "000102030405060708090a0b"
backlight = "rules"                    # "none" | "fixed" | "rules"
fixed = { red = 0, green = 0, blue = 255 }  # rules fallback
rules = [
  { up_to = 60,  red = 0,   green = 255, blue = 0 },
  { up_to = 85,  red = 255, green = 128, blue = 0 },
  { up_to = 100, red = 255, green = 0,   blue = 0 },
]

[[dial.source]]
sensor = "k10temp-pci-00c3/temp1_input"
min = 30.0
max = 90.0
"#;

fn uid(text: &str) -> DialUid {
    text.parse().unwrap()
}
fn name(text: &str) -> EntryName {
    text.parse().unwrap()
}
/// An entry named `entry` for `dial`, with nothing else set.
fn entry(
    entry: &str,
    dial: &str,
) -> DialBinding {
    DialBinding::new(name(entry), dial.parse().unwrap())
}
fn percent(value: u8) -> Percent {
    Percent::try_make(value).unwrap()
}
fn rgb(
    red: u8,
    green: u8,
    blue: u8,
) -> Rgb {
    let c = |v| ColorChannel::try_make(v).unwrap();
    Rgb {
        red: c(red),
        green: c(green),
        blue: c(blue),
    }
}
fn sensor() -> Input {
    Input::Sensor("k10temp-pci-00c3/temp1_input".parse().unwrap())
}
fn value(raw: f64) -> SensorValue {
    SensorValue::try_make(raw).unwrap()
}
fn scale(
    min: f64,
    max: f64,
) -> Scale {
    Scale::new(value(min), value(max)).unwrap()
}
/// The CPU sensor on `min..max`, driving the needle.
fn needle(
    min: f64,
    max: f64,
) -> SourceBinding {
    SourceBinding::new(sensor(), ScaleSetting::Fixed(scale(min, max)))
}
fn plan_rules() -> Vec<Rule> {
    vec![
        Rule {
            up_to: percent(60),
            color: rgb(0, 255, 0),
        },
        Rule {
            up_to: percent(85),
            color: rgb(255, 128, 0),
        },
        Rule {
            up_to: percent(100),
            color: rgb(255, 0, 0),
        },
    ]
}
/// Needle percent and colour of `binding` with `readings`, one per source.
fn evaluate(
    binding: &DialBinding,
    readings: &[Option<SensorValue>],
    defaults: Defaults,
) -> (Option<Percent>, Option<Rgb>) {
    let values: Vec<_> = binding
        .sources
        .iter()
        .zip(readings)
        .map(|(source, value)| (*value, source.scale_for(*value)))
        .collect();
    binding.evaluate(binding.shown(&values).needle, defaults)
}

#[test]
fn plan_example_parses_and_round_trips() {
    let config = Config::parse(PLAN_EXAMPLE).unwrap();
    assert_eq!(config.interval, Duration::from_millis(500));
    assert_eq!(
        (
            config.sensors_command.as_os_str(),
            config.sensors_timeout,
            config.sysfs_root.as_os_str()
        ),
        ("sensors".as_ref(), Duration::from_secs(2), "/sys".as_ref())
    );
    let expected = DialBinding {
        backlight: Backlight::rules(plan_rules(), Some(rgb(0, 0, 255)))
            .unwrap(),
        sources: vec![needle(30.0, 90.0)],
        ..entry("cpu", UID)
    };
    assert_eq!(config.dials, std::slice::from_ref(&expected));
    assert_eq!(config.binding(uid(UID)), Some(&expected));
    assert_eq!(config.named(&name("cpu")), Some(&expected));

    let dir = TempDir::new("roundtrip");
    let path = dir.0.join("nested/vu1/vu1.toml");
    let mut edited = config.clone();
    // Linux: hwmon rather than the default `sensors`; elsewhere the one source.
    edited.source = *host().sources().last().unwrap();
    edited.interval = Duration::from_millis(250);
    // Keys this host does not accept are neither written nor read back.
    if host().accepts(SourceKey::SensorsCommand) {
        edited.sensors_command = "/usr/local/bin/sensors".into();
    }
    edited.sensors_timeout = Duration::from_millis(100);
    if host().accepts(SourceKey::SysfsRoot) {
        edited.sysfs_root = "/tmp/sys".into();
    }
    if host().accepts(SourceKey::LhmUrl) {
        edited.lhm_url =
            LhmUrl::try_from_str("http://192.168.1.2:8086/data.json").unwrap();
    }
    edited.set_binding(DialBinding {
        backlight: Backlight::Fixed(rgb(1, 2, 3)),
        ..entry("lamp", "ffffffffffffffffffffffff")
    });
    edited.set_binding(DialBinding {
        backlight: Backlight::None,
        sources: vec![
            SourceBinding::new(
                Input::Sensor("nct6798-isa-0290/fan1_input".parse().unwrap()),
                ScaleSetting::Fixed(scale(2000.0, 0.0)),
            ),
        ],
        ..entry("fan", "aaaaaaaaaaaaaaaaaaaaaaaa")
    });
    config_store::save(&path, &edited).unwrap();
    assert_eq!(Config::load(&path).unwrap(), edited);
    assert_eq!(Config::load_or_default(&path).unwrap(), edited);
    assert_eq!(Config::parse(&edited.to_toml().unwrap()).unwrap(), edited);
    assert_eq!(
        Config::parse(&Config::default().to_toml().unwrap()).unwrap(),
        Config::default()
    );
    let mut left: Vec<_> = fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    left.sort();
    assert_eq!(left, ["vu1.toml"], "no temporary files left behind");

    // set_binding replaces the entry of that name in place; remove keeps the
    // order of the rest.
    let replacement = DialBinding {
        backlight: Backlight::None,
        ..entry("cpu", UID)
    };
    edited.set_binding(replacement.clone());
    let names = |config: &Config| {
        config
            .dials
            .iter()
            .map(|d| d.name.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(&edited),
        [
            "cpu",
            "lamp",
            "fan"
        ]
    );
    assert_eq!(edited.binding(uid(UID)), Some(&replacement));
    assert!(edited.remove(&name("lamp")));
    assert!(!edited.remove(&name("lamp")));
    assert_eq!(
        names(&edited),
        [
            "cpu",
            "fan"
        ]
    );
    // replace may rename an entry, keeping its place.
    assert!(edited.replace(
        &name("cpu"),
        DialBinding {
            name: name("processor"),
            ..replacement
        }
    ));
    assert_eq!(
        names(&edited),
        [
            "processor",
            "fan"
        ]
    );
    config_store::save(&path, &edited).unwrap();
    assert_eq!(Config::load(&path).unwrap(), edited);
}

#[test]
fn defaults_and_missing_files() {
    let defaults = Config::default();
    assert_eq!(
        (defaults.interval, defaults.source, defaults.sensors_timeout),
        (
            Duration::from_millis(500),
            host().sources()[0],
            Duration::from_millis(2000)
        ),
        "the source defaults to the first one the host offers"
    );
    assert_eq!(
        (defaults.sensors_command, defaults.sysfs_root),
        (PathBuf::from("sensors"), PathBuf::from("/sys"))
    );
    assert!(defaults.dials.is_empty());
    assert_eq!(Config::parse("version = 1\n").unwrap(), Config::default());
    let config = Config::parse(&format!("version = 1\n[[dial]]\nname = \"lamp\"\nuid = \"{UID}\"\nbacklight = \"fixed\"\nfixed = {{ red = 1, green = 2, blue = 3 }}\n")).unwrap();
    assert_eq!(config.dials[0].backlight, Backlight::Fixed(rgb(1, 2, 3)));
    assert!(Config::parse(&format!("version = 1\n[[dial]]\nname = \"lamp\"\nuid = \"{UID}\"\nbacklight = \"fixed\"\nfixed = {{ red = 1, green = 2, blue = 3, white = 4 }}\n")).is_err(), "the unlit white channel is not configurable");
    let config = Config::parse(&format!("version = 1\n[[dial]]\nname = \"cpu\"\nuid = \"{UID}\"\n[[dial.source]]\nsensor = \"k10temp-pci-00c3/temp1_input\"\nmin = 30\nmax = 90\n")).unwrap();
    assert_eq!(
        config.dials[0],
        DialBinding {
            sources: vec![needle(30.0, 90.0)],
            ..entry("cpu", UID)
        },
        "integers are accepted; without a sink the source drives the needle; without a backlight key the dial inherits"
    );
    let config = Config::parse(&format!("version = 1\n[[dial]]\nname = \"cpu\"\nuid = \"{UID}\"\n[[dial.source]]\nsensor = \"k10temp-pci-00c3/temp1_input\"\n")).unwrap();
    assert_eq!(
        config.dials[0].sources[0].scale,
        ScaleSetting::Current,
        "without min and max the range comes from the reading"
    );

    let dir = TempDir::new("missing");
    let missing = dir.0.join("vu1.toml");
    assert_eq!(Config::load(&missing).unwrap_err().code, "configuration");
    assert_eq!(
        Config::load_or_default(&missing).unwrap(),
        Config::default()
    );

    fs::write(
        &missing,
        format!("version = 1\n#{}\n", "x".repeat(64 * 1024)),
    )
    .unwrap();
    assert!(
        Config::load(&missing).is_err(),
        "files over 64 KiB are rejected"
    );
    assert!(Config::load(&dir.0).is_err(), "directories are rejected");
    fs::write(
        &missing,
        [
            0xff,
            0xfe,
        ],
    )
    .unwrap();
    assert_eq!(Config::load(&missing).unwrap_err().code, "configuration");
}

#[test]
fn invalid_configurations_are_rejected() {
    let dial = |body: &str| {
        format!(
            "version = 1\n[[dial]]\nname = \"cpu\"\nuid = \"{UID}\"\n{body}\n"
        )
    };
    // `dial` keys, then a source with `source` keys.
    let sourced = |body: &str, source: &str| {
        dial(&format!("{body}\n[[dial.source]]\n{source}"))
    };
    let bound = |body: &str| {
        sourced(
            body,
            "sensor = \"k10temp-pci-00c3/temp1_input\"\nmin = 30.0\nmax = 90.0",
        )
    };
    let source = |body: &str| sourced("", body);
    let cases = [
        ("missing version", String::new()),
        ("version 2", "version = 2\n".into()),
        (
            "interval too short",
            "version = 1\ninterval_ms = 199\n".into(),
        ),
        (
            "interval too long",
            "version = 1\ninterval_ms = 60001\n".into(),
        ),
        (
            "timeout too short",
            "version = 1\nsensors_timeout_ms = 99\n".into(),
        ),
        (
            "timeout too long",
            "version = 1\nsensors_timeout_ms = 60001\n".into(),
        ),
        (
            "relative sysfs root",
            "version = 1\nsysfs_root = \"sys\"\n".into(),
        ),
        (
            "empty sensors command",
            "version = 1\nsensors_command = \"\"\n".into(),
        ),
        (
            "unknown source",
            "version = 1\nsource = \"libsensors\"\n".into(),
        ),
        ("unknown top-level key", "version = 1\nport = 1\n".into()),
        (
            "an [aliases] table",
            format!("version = 1\n[aliases]\ncpu = \"{UID}\"\n"),
        ),
        ("unknown dial key", dial("label = \"cpu\"")),
        ("unknown source key", source("label = \"cpu\"")),
        (
            "missing name",
            format!("version = 1\n[[dial]]\nuid = \"{UID}\"\n"),
        ),
        (
            "missing uid",
            "version = 1\n[[dial]]\nname = \"cpu\"\n".into(),
        ),
        (
            "capitals in a name",
            format!("version = 1\n[[dial]]\nname = \"Cpu\"\nuid = \"{UID}\"\n"),
        ),
        (
            "a name starting with a digit",
            format!("version = 1\n[[dial]]\nname = \"1cpu\"\nuid = \"{UID}\"\n"),
        ),
        (
            "a name with a hyphen",
            format!("version = 1\n[[dial]]\nname = \"cpu-temp\"\nuid = \"{UID}\"\n"),
        ),
        (
            "a name that reads as a UID",
            format!(
                "version = 1\n[[dial]]\nname = \"abcdef0102030405060708ab\"\nuid = \"{UID}\"\n"
            ),
        ),
        (
            "a name over 32 characters",
            format!(
                "version = 1\n[[dial]]\nname = \"{}\"\nuid = \"{UID}\"\n",
                "a".repeat(33)
            ),
        ),
        (
            "unknown colour key",
            dial(
                "backlight = \"fixed\"\nfixed = { red = 1, green = 2, blue = 3, alpha = 4 }",
            ),
        ),
        (
            "unknown rule key",
            bound(
                "backlight = \"rules\"\nrules = [{ up_to = 10, red = 1, green = 2, blue = 3, below = 1 }]",
            ),
        ),
        (
            "bad uid",
            "version = 1\n[[dial]]\nname = \"cpu\"\nuid = \"0001\"\n".into(),
        ),
        (
            "duplicate uid",
            format!(
                "version = 1\n[[dial]]\nname = \"cpu\"\nuid = \"{UID}\"\n[[dial]]\nname = \"gpu\"\nuid = \"{}\"\n",
                UID.to_uppercase()
            ),
        ),
        (
            "duplicate name",
            format!(
                "version = 1\n[[dial]]\nname = \"cpu\"\nuid = \"{UID}\"\n[[dial]]\nname = \"cpu\"\nuid = \"ffffffffffffffffffffffff\"\n"
            ),
        ),
        (
            "sensor without chip",
            source("sensor = \"temp1_input\"\nmin = 0\nmax = 1"),
        ),
        (
            "unknown subfeature",
            source("sensor = \"k10temp-pci-00c3/temp1_bogus\"\nmin = 0\nmax = 1"),
        ),
        (
            "blank in chip",
            source("sensor = \"k10 temp/temp1_input\"\nmin = 0\nmax = 1"),
        ),
        (
            "min without max",
            source("sensor = \"k10temp-pci-00c3/temp1_input\"\nmin = 0"),
        ),
        ("a source without an input", source("min = 0\nmax = 1")),
        (
            "a range on the dial without an input",
            dial("min = 0\nmax = 1"),
        ),
        (
            "a sink on the dial",
            dial(
                "sensor = \"k10temp-pci-00c3/temp1_input\"\nsink = { kind = \"bar\" }",
            ),
        ),
        (
            "max without min",
            source("sensor = \"k10temp-pci-00c3/temp1_input\"\nmax = 1"),
        ),
        (
            "min equals max",
            source("sensor = \"k10temp-pci-00c3/temp1_input\"\nmin = 5\nmax = 5"),
        ),
        (
            "nan scale",
            source(
                "sensor = \"k10temp-pci-00c3/temp1_input\"\nmin = nan\nmax = 5",
            ),
        ),
        (
            "infinite scale",
            source(
                "sensor = \"k10temp-pci-00c3/temp1_input\"\nmin = 0\nmax = inf",
            ),
        ),
        ("unknown backlight mode", dial("backlight = \"blink\"")),
        ("fixed without colour", dial("backlight = \"fixed\"")),
        (
            "fixed with rules",
            bound(
                "backlight = \"fixed\"\nfixed = { red = 1, green = 2, blue = 3 }\nrules = [{ up_to = 10, red = 1, green = 2, blue = 3 }]",
            ),
        ),
        (
            "colour without mode",
            dial("fixed = { red = 1, green = 2, blue = 3 }"),
        ),
        (
            "rules without mode",
            bound("rules = [{ up_to = 10, red = 1, green = 2, blue = 3 }]"),
        ),
        (
            "none with colour",
            dial("backlight = \"none\"\nfixed = { red = 1, green = 2, blue = 3 }"),
        ),
        ("value with a needle source", bound("value = 50")),
        ("value above 100", dial("value = 101")),
        ("default value above 100", "version = 1\ndefault_value = 101\n".into()),
        (
            "default colour channel above 255",
            "version = 1\ndefault_backlight = { red = 256, green = 0, blue = 0 }\n"
                .into(),
        ),
        (
            "inherit with a colour",
            dial("backlight = \"inherit\"\nfixed = { red = 1, green = 2, blue = 3 }"),
        ),
        ("rules without rules", bound("backlight = \"rules\"")),
        ("empty rules", bound("backlight = \"rules\"\nrules = []")),
        (
            "equal limits",
            bound(
                "backlight = \"rules\"\nrules = [{ up_to = 60, red = 1, green = 2, blue = 3 }, { up_to = 60, red = 1, green = 2, blue = 3 }]",
            ),
        ),
        (
            "descending limits",
            bound(
                "backlight = \"rules\"\nrules = [{ up_to = 80, red = 1, green = 2, blue = 3 }, { up_to = 60, red = 1, green = 2, blue = 3 }]",
            ),
        ),
        (
            "limit above 100",
            bound(
                "backlight = \"rules\"\nrules = [{ up_to = 101, red = 1, green = 2, blue = 3 }]",
            ),
        ),
        (
            "negative limit",
            bound(
                "backlight = \"rules\"\nrules = [{ up_to = -1, red = 1, green = 2, blue = 3 }]",
            ),
        ),
        (
            "channel above 255",
            dial(
                "backlight = \"fixed\"\nfixed = { red = 256, green = 2, blue = 3 }",
            ),
        ),
        (
            "missing channel",
            dial("backlight = \"fixed\"\nfixed = { red = 1, green = 2 }"),
        ),
        (
            "rules without a source",
            dial(
                "backlight = \"rules\"\nrules = [{ up_to = 10, red = 1, green = 2, blue = 3 }]",
            ),
        ),
        (
            "rules with only a bar source",
            sourced(
                "backlight = \"rules\"\nrules = [{ up_to = 10, red = 1, green = 2, blue = 3 }]",
                "sensor = \"k10temp-pci-00c3/temp1_input\"\nmin = 0\nmax = 1\nsink = { kind = \"bar\" }",
            ),
        ),
        ("a poll interval without a source", dial("poll_interval_ms = 2000")),
        ("a delta without a source", dial("delta = 2")),
        (
            "a redraw interval without a source",
            dial("redraw_interval_ms = 1000"),
        ),
        ("an average without a source", dial("average_ms = 1000")),
        ("an average over a day", bound("average_ms = 86400001")),
        (
            "a redraw interval over a day",
            bound("redraw_interval_ms = 86400001"),
        ),
        ("a negative delta", bound("delta = -1")),
        ("a delta over 100 %", bound("delta = \"150%\"")),
        ("a delta that is no number", bound("delta = \"lots\"")),
        (
            "an unknown sink",
            source("sensor = \"k10temp-pci-00c3/temp1_input\"\nsink = { kind = \"dial\" }"),
        ),
        (
            "a number without its place",
            source("sensor = \"k10temp-pci-00c3/temp1_input\"\nsink = { kind = \"number\", x = 10 }"),
        ),
        (
            "a number off the display",
            source("sensor = \"k10temp-pci-00c3/temp1_input\"\nsink = { kind = \"number\", x = 200, y = 0 }"),
        ),
        (
            "a bar with a gap",
            source("sensor = \"k10temp-pci-00c3/temp1_input\"\nsink = { kind = \"bar\", gap = 1 }"),
        ),
        (
            "a bar of thickness 0",
            source("sensor = \"k10temp-pci-00c3/temp1_input\"\nsink = { kind = \"bar\", thickness = 0 }"),
        ),
        (
            "a needle with a thickness",
            source("sensor = \"k10temp-pci-00c3/temp1_input\"\nsink = { kind = \"needle\", thickness = 1 }"),
        ),
        (
            "seven decimals",
            source("sensor = \"k10temp-pci-00c3/temp1_input\"\nsink = { kind = \"number\", x = 1, y = 1, decimals = 7 }"),
        ),
        ("not toml", "version = = 1".into()),
    ];
    for (name, text) in cases {
        let error = Config::parse(&text).expect_err(name);
        assert_eq!(error.code, "configuration", "{name}: {error}");
    }
    assert_eq!(
        Config::parse(
            "version = 1\ninterval_ms = 200\nsensors_timeout_ms = 100\n"
        )
        .unwrap()
        .interval,
        Duration::from_millis(200)
    );
    assert_eq!(
        Config::parse(
            "version = 1\ninterval_ms = 60000\nsensors_timeout_ms = 60000\n"
        )
        .unwrap()
        .sensors_timeout,
        Duration::from_secs(60)
    );
    for &kind in <SourceKind as clap::ValueEnum>::value_variants() {
        let parsed = Config::parse(&format!(
            "version = 1\nsource = \"{}\"\n",
            kind.name()
        ));
        if host().sources().contains(&kind) {
            assert_eq!(parsed.unwrap().source, kind);
        }
        else {
            assert_eq!(
                parsed.unwrap_err().code,
                "configuration",
                "{} is not offered here",
                kind.name()
            );
        }
    }

    let dir = TempDir::new("invalid");
    let path = dir.0.join("vu1.toml");
    fs::write(&path, "version = 2\n").unwrap();
    let error = Config::load(&path).unwrap_err();
    assert!(
        error.code == "configuration" && error.message.contains("vu1.toml"),
        "{error}"
    );
    let mut unsavable = Config::default();
    unsavable.interval = Duration::from_millis(10);
    assert_eq!(
        config_store::save(&path, &unsavable).unwrap_err().code,
        "configuration"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "version = 2\n",
        "an invalid configuration is never written"
    );
}

#[test]
fn rejected_values_say_why() {
    let dial =
        format!("version = 1\n[[dial]]\nname = \"cpu\"\nuid = \"{UID}\"\n");
    let source = "[[dial.source]]\nsensor = \"k10temp-pci-00c3/temp1_input\"\nmin = 1.0\nmax = 2.0\n";
    for (text, why) in [
        (
            "version = 1\ndefault_value = 150\n".to_owned(),
            "Percent: value not in 0..=100",
        ),
        (
            "version = 1\n[face_layout]\narc_diameter = 500\n".to_owned(),
            "arc diameter 500 is outside 200–450",
        ),
        (
            "version = 1\n[face_layout]\ntitle_top = 200\n".to_owned(),
            "row 200 is outside 0–143",
        ),
        (
            "version = 1\n[face_layout]\narc_diameter = \"300+\"\n".to_owned(),
            "arc_diameter 300+ takes the inherited 290 out of range: arc diameter 590 is outside 200–450",
        ),
        (
            format!("{dial}face = {{ title = \"a~b\" }}\n{source}"),
            "contains `~`, which the face lettering cannot draw",
        ),
        (
            format!(
                "{dial}{source}auto_range = {{ window_ms = 10000, settle_ms = 5000, min_zoom = 0.0 }}\n"
            ),
            "Span: value not in",
        ),
        (
            format!("version = 1\n[[dial]]\nname = \"Cpu\"\nuid = \"{UID}\"\n"),
            "\"Cpu\" is not a dial name",
        ),
        (
            format!(
                "{dial}[[dial]]\nname = \"cpu\"\nuid = \"ffffffffffffffffffffffff\"\n"
            ),
            "dial cpu is configured more than once",
        ),
        (
            format!("{dial}value = 50\n{source}"),
            "dial cpu: value is for a dial without a needle source",
        ),
        (
            format!(
                "{dial}backlight = \"rules\"\nrules = [{{ up_to = 10, red = 1, green = 2, blue = 3 }}]\n"
            ),
            "dial cpu: backlight rules need a needle source",
        ),
        (
            format!(
                "{dial}{source}[[dial.source]]\nsensor = \"k10temp-pci-00c3/temp1_input\"\ntimeout_ms = 1000\n"
            ),
            "dial cpu: source 2:",
        ),
    ] {
        let error = Config::parse(&text).expect_err(why);
        assert!(error.message.contains(why), "{text}: {error}");
    }
}

#[test]
fn scaling_endpoints_rounding_inversion_and_clamping() {
    assert!(Scale::new(value(1.0), value(1.0)).is_err());
    for raw in [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        assert!(
            SensorValue::try_make(raw).is_err(),
            "scale ends and readings are finite: {raw}"
        );
    }
    let s = scale(30.0, 90.0);
    assert_eq!((s.min().raw(), s.max().raw()), (30.0, 90.0));
    let p = |s: &Scale, v: f64| s.percent(value(v)).map(|p| p.raw());
    assert_eq!(
        (p(&s, 30.0), p(&s, 90.0), p(&s, 60.0)),
        (Some(0), Some(100), Some(50))
    );
    assert_eq!(
        (p(&s, -40.0), p(&s, 1000.0), p(&s, f64::MAX)),
        (Some(0), Some(100), Some(100)),
        "out-of-scale readings pin the needle"
    );
    let fine = scale(0.0, 1000.0);
    assert_eq!(
        (
            p(&fine, 4.9),
            p(&fine, 5.0),
            p(&fine, 14.9),
            p(&fine, 15.0),
            p(&fine, 995.0)
        ),
        (Some(0), Some(1), Some(1), Some(2), Some(100)),
        "round half away from zero"
    );
    assert_eq!(p(&scale(0.0, 100.0), 2.5), Some(3), "not banker's rounding");
    let inverted = scale(90.0, 30.0);
    assert_eq!(
        (
            p(&inverted, 90.0),
            p(&inverted, 30.0),
            p(&inverted, 45.0),
            p(&inverted, 100.0),
            p(&inverted, 0.0)
        ),
        (Some(0), Some(100), Some(75), Some(0), Some(100))
    );
    assert!(
        Scale::new(value(-f64::MAX), value(f64::MAX)).is_err(),
        "a span that overflows is rejected"
    );
}

#[test]
fn backlight_rules_follow_find_threshold() {
    let fallback = rgb(0, 0, 255);
    let rules = Backlight::rules(plan_rules(), Some(fallback)).unwrap();
    let color = |b: &Backlight, v: u8| b.color(Some(percent(v)), None);
    let (green, orange, red) =
        (rgb(0, 255, 0), rgb(255, 128, 0), rgb(255, 0, 0));
    for (value, expected) in [
        (0, green),
        (60, green),
        (61, orange),
        (85, orange),
        (86, red),
        (100, red),
    ] {
        assert_eq!(color(&rules, value), Some(expected), "{value}%");
    }
    assert_eq!(rules.color(None, None), None, "no reading, nothing sent");
    let partial = Backlight::rules(
        vec![
            Rule {
                up_to: percent(50),
                color: green,
            },
        ],
        Some(fallback),
    )
    .unwrap();
    assert_eq!(
        (color(&partial, 50), color(&partial, 51)),
        (Some(green), Some(fallback)),
        "beyond every rule: the fixed colour"
    );
    let bare = Backlight::rules(
        vec![
            Rule {
                up_to: percent(50),
                color: green,
            },
        ],
        None,
    )
    .unwrap();
    assert_eq!(
        color(&bare, 51),
        None,
        "no rule and no fixed colour: leave the backlight alone"
    );
    assert_eq!(
        (
            Backlight::Fixed(red).color(None, Some(green)),
            color(&Backlight::Fixed(red), 3)
        ),
        (Some(red), Some(red))
    );
    assert_eq!(
        (
            Backlight::None.color(None, Some(green)),
            color(&Backlight::None, 3)
        ),
        (None, None),
        "none overrides the default"
    );
    assert_eq!(
        (
            Backlight::Inherit.color(None, Some(green)),
            Backlight::Inherit.color(Some(percent(3)), None)
        ),
        (Some(green), None),
        "inherit takes the default, if any"
    );
    assert!(Backlight::rules(Vec::new(), None).is_err());
    assert!(
        Backlight::rules(
            vec![
                Rule {
                    up_to: percent(50),
                    color: green
                },
                Rule {
                    up_to: percent(50),
                    color: red
                }
            ],
            None
        )
        .is_err()
    );
    assert!(
        Backlight::rules(
            vec![
                Rule {
                    up_to: percent(60),
                    color: green
                },
                Rule {
                    up_to: percent(50),
                    color: red
                }
            ],
            None
        )
        .is_err()
    );

    let ruled = |sources: Vec<SourceBinding>| DialBinding {
        backlight: rules.clone(),
        sources,
        ..entry("cpu", UID)
    };
    assert!(ruled(Vec::new()).checked().is_err(), "rules need a needle");
    let bar = SourceBinding {
        sink: Sink::Bar {
            thickness: BAR_THICKNESS,
            range: MarkRange::Own,
            curve: Curve::Linear,
        },
        ..needle(30.0, 90.0)
    };
    assert!(
        ruled(vec![bar.clone()]).checked().is_err(),
        "a bar does not drive the needle the rules follow"
    );
    let binding = ruled(vec![
        needle(30.0, 90.0),
        bar,
    ])
    .checked()
    .unwrap();
    let defaults = Defaults::default();
    let both = |v: f64| {
        [
            Some(value(v)),
            Some(value(v)),
        ]
    };
    assert_eq!(
        evaluate(&binding, &both(66.0), defaults),
        (Some(percent(60)), Some(green))
    );
    assert_eq!(
        evaluate(&binding, &both(66.7), defaults),
        (Some(percent(61)), Some(orange))
    );
    assert_eq!(
        evaluate(&binding, &both(200.0), defaults),
        (Some(percent(100)), Some(red))
    );
    assert_eq!(
        evaluate(
            &binding,
            &[
                None,
                None
            ],
            defaults
        ),
        (None, None)
    );
    let fixed_only = DialBinding {
        backlight: Backlight::Fixed(red),
        ..entry("lamp", UID)
    };
    assert_eq!(evaluate(&fixed_only, &[], defaults), (None, Some(red)));

    // Without min/max the range is the reading ± 10 %, widened to whole numbers
    // whose span is a multiple of 4 so the 25 %, 50 % and 75 % numbers are whole.
    let current = SourceBinding::new(sensor(), ScaleSetting::Current);
    assert_eq!(
        current.scale_for(Some(value(60.0))),
        Some(scale(54.0, 66.0))
    );
    assert_eq!(
        current.scale_for(Some(value(50.0))),
        Some(scale(44.0, 56.0))
    );
    assert_eq!(
        current.scale_for(Some(value(-50.0))),
        Some(scale(-56.0, -44.0))
    );
    assert_eq!(
        current.scale_for(Some(value(42.6))),
        Some(scale(37.0, 49.0))
    );
    assert_eq!(current.scale_for(Some(value(0.3))), Some(scale(-2.0, 2.0)));
    assert_eq!(current.scale_for(Some(value(0.0))), None);
    assert_eq!(current.scale_for(None), None);
}

#[test]
fn the_last_needle_source_with_a_reading_drives_the_needle() {
    let first = needle(0.0, 100.0);
    let second = SourceBinding {
        input: Input::External(External::file("/x".into(), None).unwrap()),
        ..needle(0.0, 10.0)
    };
    let arc = SourceBinding {
        sink: Sink::Arc {
            side: Side::Outside,
            thickness: ARC_THICKNESS,
            gap: ARC_GAP,
            label: Default::default(),
            range: MarkRange::Own,
            curve: Curve::Linear,
        },
        ..needle(0.0, 200.0)
    };
    let binding = DialBinding {
        sources: vec![
            first,
            arc,
            second,
        ],
        ..entry("cpu", UID)
    }
    .checked()
    .unwrap();
    let shown = |readings: [Option<f64>; 3]| {
        let values: Vec<_> = binding
            .sources
            .iter()
            .zip(readings)
            .map(|(source, reading)| {
                let reading = reading.map(value);
                (reading, source.scale_for(reading))
            })
            .collect();
        binding.shown(&values)
    };
    let all = shown([
        Some(30.0),
        Some(50.0),
        Some(5.0),
    ]);
    assert_eq!(
        (all.needle, all.scale),
        (Some(percent(50)), Some(scale(0.0, 10.0))),
        "the later needle source wins and labels the face"
    );
    assert!(
        matches!(all.marks[..], [Mark::Arc { percent: p, side: Side::Outside, .. }] if p == percent(25)),
        "{:?}",
        all.marks
    );
    let failing = shown([
        Some(30.0),
        None,
        None,
    ]);
    assert_eq!(
        (failing.needle, failing.scale),
        (Some(percent(30)), Some(scale(0.0, 100.0))),
        "a failing source leaves the needle to the one before it"
    );
    assert!(
        matches!(failing.marks[..], [Mark::Arc { percent: p, side: Side::Outside, .. }] if p == percent(0)),
        "a failing arc stays, empty: {:?}",
        failing.marks
    );
}

#[test]
fn a_mark_on_the_needles_range_follows_it_and_fills_beyond_it() {
    let outgoing = SourceBinding {
        input: Input::External(External::file("/out".into(), None).unwrap()),
        sink: Sink::Arc {
            side: Side::Inside,
            thickness: ARC_THICKNESS,
            gap: ARC_GAP,
            label: Default::default(),
            range: MarkRange::Needle,
            curve: Curve::Linear,
        },
        ..needle(0.0, 2.0)
    };
    // Listed before the needle source, it still takes the needle's range.
    let binding = DialBinding {
        sources: vec![
            outgoing.clone(),
            needle(0.0, 10.0),
        ],
        ..entry("net", UID)
    }
    .checked()
    .unwrap();
    let arc = |out: f64, needle_scale: Scale| {
        let shown = binding.shown(&[
            (Some(value(out)), Some(scale(0.0, 2.0))),
            (Some(value(5.0)), Some(needle_scale)),
        ]);
        match shown.marks[..] {
            [Mark::Arc { percent, .. }] => percent,
            _ => panic!("{:?}", shown.marks),
        }
    };
    assert_eq!(
        arc(2.0, scale(0.0, 10.0)),
        percent(20),
        "on 0..10, not 0..2"
    );
    assert_eq!(
        arc(40.0, scale(0.0, 10.0)),
        percent(100),
        "full past the end"
    );
    assert_eq!(arc(2.0, scale(0.0, 4.0)), percent(50), "rescales with it");

    let alone = DialBinding {
        sources: vec![outgoing],
        ..entry("net", UID)
    }
    .checked();
    assert!(alone.is_err(), "the needle's range needs a needle source");

    let config = Config::parse(&format!(
        "version = 1\n[[dial]]\nname = \"net\"\nuid = \"{UID}\"\nfile = \"/in\"\nmin = 0\nmax = 10\n\
         [[dial.source]]\nfile = \"/out\"\nmin = 0\nmax = 2\nsink = {{ kind = \"arc_below\", range = \"needle\" }}\n"
    ))
    .unwrap();
    assert_eq!(config.dials[0].sources[1].sink.range(), MarkRange::Needle);
    let text = config.to_toml().unwrap();
    assert!(text.contains("range = \"needle\""), "{text}");
    assert_eq!(Config::parse(&text).unwrap(), config);
}

#[test]
fn a_curve_stretches_the_low_end_and_still_fills_at_the_top() {
    let load = scale(0.0, 100.0);
    let drawn = |curve: Curve, reading: f64| {
        curve.percent(load, value(reading)).unwrap()
    };
    assert_eq!(
        [
            0.0,
            4.0,
            25.0,
            100.0,
            150.0,
            -5.0
        ]
        .map(|r| drawn(Curve::Sqrt, r)),
        [
            0,
            20,
            50,
            100,
            100,
            0
        ]
        .map(percent),
        "square root, clamped to the range"
    );
    assert_eq!(
        [
            0.0,
            1.0,
            10.0,
            100.0
        ]
        .map(|r| drawn(Curve::Log, r)),
        [
            0,
            15,
            52,
            100
        ]
        .map(percent),
        "two decades"
    );
    assert_eq!(drawn(Curve::Linear, 4.0), percent(4));
    let inverted = scale(100.0, 0.0);
    assert_eq!(
        Curve::Sqrt.percent(inverted, value(96.0)),
        Some(percent(20)),
        "an inverted range counts from its min end"
    );

    let config = Config::parse(&format!(
        "version = 1\n[[dial]]\nname = \"cpu\"\nuid = \"{UID}\"\nfile = \"/temp\"\nmin = 30\nmax = 90\n\
         [[dial.source]]\nfile = \"/load\"\nmin = 0\nmax = 100\nsink = {{ kind = \"arc_below\", curve = \"sqrt\" }}\n"
    ))
    .unwrap();
    let arc = &config.dials[0].sources[1];
    assert_eq!(arc.sink.curve(), Curve::Sqrt);
    let shown = config.dials[0].shown(&[
        (Some(value(60.0)), Some(scale(30.0, 90.0))),
        (Some(value(4.0)), Some(load)),
    ]);
    assert!(
        matches!(shown.marks[..], [Mark::Arc { percent: p, .. }] if p == percent(20)),
        "{:?}",
        shown.marks
    );
    let text = config.to_toml().unwrap();
    assert!(text.contains("curve = \"sqrt\""), "{text}");
    assert_eq!(Config::parse(&text).unwrap(), config);
}

#[test]
fn saves_keep_the_previous_version_as_a_backup() {
    let dir = TempDir::new("backup");
    let path = dir.0.join("vu1.toml");
    let backup = config_store::backup_path(&path);
    assert_eq!(backup, dir.0.join("vu1.toml.bak"));

    fs::write(&backup, "older").unwrap();
    let mut config = Config::default();
    assert_eq!(config_store::save(&path, &config).unwrap(), Saved::Created);
    assert_eq!(
        fs::read_to_string(&backup).unwrap(),
        "older",
        "a new file has no previous version to back up"
    );
    let first = fs::read(&path).unwrap();

    config.defaults.value = Some(percent(40));
    assert_eq!(config_store::save(&path, &config).unwrap(), Saved::Replaced);
    assert_eq!(
        fs::read(&backup).unwrap(),
        first,
        "the backup holds the replaced bytes"
    );
    let second = fs::read(&path).unwrap();

    assert_eq!(
        config_store::save(&path, &config).unwrap(),
        Saved::Unchanged
    );
    assert_eq!(fs::read(&backup).unwrap(), first);

    config.defaults.backlight = Some(rgb(1, 2, 3));
    assert_eq!(config_store::save(&path, &config).unwrap(), Saved::Replaced);
    assert_eq!(
        fs::read(&backup).unwrap(),
        second,
        "the next change replaces the backup"
    );
    assert_eq!(Config::load(&path).unwrap(), config);
    assert_eq!(
        fs::read_dir(&dir.0).unwrap().count(),
        2,
        "no temporary files left behind"
    );
}

#[test]
fn defaults_and_fixed_values_round_trip_and_dials_inherit_them() {
    let text = format!(
        "version = 1\ndefault_value = 30\ndefault_backlight = {{ red = 255, green = 255, blue = 0 }}\n\n\
         [[dial]]\nname = \"own\"\nuid = \"{UID}\"\nvalue = 70\n\n\
         [[dial]]\nname = \"dark\"\nuid = \"ffffffffffffffffffffffff\"\nbacklight = \"none\"\n\n\
         [[dial]]\nname = \"bound\"\nuid = \"aaaaaaaaaaaaaaaaaaaaaaaa\"\n\
         [[dial.source]]\nsensor = \"k10temp-pci-00c3/temp1_input\"\nmin = 30\nmax = 90\n\n\
         [[dial]]\nname = \"barred\"\nuid = \"bbbbbbbbbbbbbbbbbbbbbbbb\"\nvalue = 10\n\
         [[dial.source]]\nsensor = \"k10temp-pci-00c3/temp1_input\"\nmin = 30\nmax = 90\nsink = {{ kind = \"bar\" }}\n"
    );
    let config = Config::parse(&text).unwrap();
    let yellow = rgb(255, 255, 0);
    assert_eq!(
        config.defaults,
        Defaults {
            backlight: Some(yellow),
            value: Some(percent(30)),
        }
    );
    let [
        own,
        dark,
        bound,
        barred,
    ] = &config.dials[..]
    else {
        panic!("four dials: {:?}", config.dials);
    };
    assert_eq!(
        (own.value, &own.backlight),
        (Some(percent(70)), &Backlight::Inherit),
        "a missing backlight key inherits"
    );
    let defaults = config.defaults;
    assert_eq!(
        evaluate(own, &[], defaults),
        (Some(percent(70)), Some(yellow))
    );
    assert_eq!(
        evaluate(dark, &[], defaults),
        (Some(percent(30)), None),
        "the default value; \"none\" keeps the default colour away"
    );
    assert_eq!(
        evaluate(bound, &[Some(value(60.0))], defaults),
        (Some(percent(50)), Some(yellow)),
        "a needle source drives the needle, not the default value"
    );
    assert_eq!(evaluate(bound, &[None], defaults), (None, Some(yellow)));
    assert_eq!(
        evaluate(barred, &[Some(value(60.0))], defaults),
        (Some(percent(10)), Some(yellow)),
        "a dial whose sources draw on the display keeps its own value"
    );
    assert_eq!(Config::parse(&config.to_toml().unwrap()).unwrap(), config);

    let mut plain = Config::default();
    assert!(
        !plain.to_toml().unwrap().contains("default_"),
        "unset defaults are left out"
    );
    plain.set_binding(DialBinding {
        value: Some(percent(5)),
        ..entry("own", UID)
    });
    let written = plain.to_toml().unwrap();
    assert!(
        !written.contains("backlight"),
        "an inheriting dial writes no backlight key: {written}"
    );
    assert_eq!(Config::parse(&written).unwrap(), plain);

    let error = DialBinding {
        value: Some(percent(5)),
        ..bound.clone()
    }
    .checked()
    .unwrap_err();
    assert!(
        error
            .message
            .contains("value is for a dial without a needle source"),
        "a fixed value excludes a needle source: {error}"
    );
}

#[test]
fn dials_without_an_entry_go_dark_unless_told_to_take_the_defaults() {
    let other = uid("ffffffffffffffffffffffff");
    let shown = |unconfigured: &str| {
        let config = Config::parse(&format!(
            "version = 1\n{unconfigured}default_value = 30\ndefault_backlight = {{ red = 255, green = 255, blue = 255 }}\n\n\
             [[dial]]\nname = \"own\"\nuid = \"{UID}\"\nvalue = 70\n"
        ))
        .unwrap();
        assert!(
            config.unconfigured(uid(UID)).is_none(),
            "a dial with an entry"
        );
        assert_eq!(Config::parse(&config.to_toml().unwrap()).unwrap(), config);
        config.unconfigured(other)
    };
    assert_eq!(shown(""), Some((percent(0), rgb(0, 0, 0))));
    assert_eq!(
        shown("unconfigured = \"defaults\"\n"),
        Some((percent(30), rgb(255, 255, 255)))
    );
    assert_eq!(shown("unconfigured = \"leave\"\n"), None);
}

#[test]
fn provision_off_survives_a_rewrite() {
    let config = Config::parse("version = 1\nprovision = false\n").unwrap();
    assert!(!config.provision);
    assert_eq!(Config::parse(&config.to_toml().unwrap()).unwrap(), config);
    assert!(Config::parse("version = 1\n").unwrap().provision);
}

#[test]
fn colours_are_names_in_any_case_or_three_channels() {
    for (
        name,
        [
            red,
            green,
            blue,
        ],
    ) in COLORS
    {
        for text in [
            name.to_owned(),
            name.to_uppercase(),
            format!(" {name} "),
        ] {
            assert_eq!(
                parse_color(&text),
                Ok(rgb(red, green, blue)),
                "{text:?}"
            );
        }
    }
    assert_eq!(
        [
            "off",
            "white",
            "yellow",
            "orange",
            "purple"
        ]
        .map(|name| parse_color(name).unwrap()),
        [
            rgb(0, 0, 0),
            rgb(255, 255, 255),
            rgb(255, 255, 0),
            rgb(255, 128, 0),
            rgb(128, 0, 255)
        ]
    );
    assert_eq!(parse_color("1, 2,3"), Ok(rgb(1, 2, 3)));
    for bad in [
        "pink",
        "1,2",
        "1,2,3,4",
        "256,0,0",
        "-1,0,0",
        "",
        "red,0,0",
    ] {
        let error = parse_color(bad).unwrap_err();
        assert!(
            error.contains("off, black, white, red, green, blue, yellow, cyan, magenta, orange, purple")
                && error.contains("R,G,B"),
            "{bad:?}: {error}"
        );
    }
}

#[test]
#[cfg(feature = "source_json")]
fn commands_and_files_are_inputs_and_round_trip() {
    let dial = |n: u8, body: &str| {
        format!(
            "[[dial]]\nname = \"d{n}\"\nuid = \"{n:024}\"\n[[dial.source]]\n{body}\n"
        )
    };
    let text = format!(
        "version = 1\n{}{}{}",
        dial(
            1,
            "command = [\"sh\", \"-c\", \"echo 5\"]\nmin = 0\nmax = 10"
        ),
        dial(2, "file = \"/run/load\""),
        dial(
            3,
            "command = [\"curl\", \"-s\", \"http://x\"]\nfilter = \".cpu.temp\"\ndebug = true"
        ),
    );
    let config = Config::parse(&text).unwrap();
    let third = &config.dials[2];
    assert!(third.settings_of(&third.sources[0]).debug() && !third.debug());
    let inputs: Vec<_> = config
        .dials
        .iter()
        .map(|dial| (dial.sources[0].input.clone(), dial.sources[0].scale))
        .collect();
    assert_eq!(
        inputs,
        [
            (
                Input::External(
                    External::command(
                        vec![
                            "sh".into(),
                            "-c".into(),
                            "echo 5".into()
                        ],
                        None
                    )
                    .unwrap()
                ),
                ScaleSetting::Fixed(scale(0.0, 10.0))
            ),
            (
                Input::External(
                    External::file("/run/load".into(), None).unwrap()
                ),
                ScaleSetting::Current
            ),
            (
                Input::External(
                    External::command(
                        vec![
                            "curl".into(),
                            "-s".into(),
                            "http://x".into()
                        ],
                        Some(".cpu.temp".into())
                    )
                    .unwrap()
                ),
                ScaleSetting::Current
            ),
        ]
    );
    assert_eq!(Config::parse(&config.to_toml().unwrap()).unwrap(), config);

    for (body, why) in [
        (
            "sensor = \"k10temp-pci-00c3/temp1_input\"\nfile = \"/x\"",
            "two inputs",
        ),
        ("command = [\"x\"]\nfile = \"/x\"", "two inputs"),
        ("filter = \".\"", "a filter without a command or file"),
        (
            "sensor = \"k10temp-pci-00c3/temp1_input\"\nfilter = \".\"",
            "a filter on a sensor",
        ),
        ("command = []", "a command without a program"),
        ("command = [\"\"]", "an empty program"),
        ("file = \"\"", "an empty path"),
        (
            "file = \"/x\"\nfilter = \".a |\"",
            "a filter that does not parse",
        ),
        (
            "file = \"/x\"\nfilter = \"nope\"",
            "a filter calling an undefined filter",
        ),
    ] {
        let error = Config::parse(&format!("version = 1\n{}", dial(1, body)))
            .expect_err(why);
        assert_eq!(error.code, "configuration", "{why}: {error}");
    }
}

#[test]
fn a_timeout_bounds_its_command_beyond_the_tick() {
    let config = |dial: &str, source: &str| {
        Config::parse(&format!(
            "version = 1\ninterval_ms = 200\nsensors_timeout_ms = 2000\n[[dial]]\nname = \"cpu\"\nuid = \"{UID}\"\n{dial}\n[[dial.source]]\n{source}\n"
        ))
    };
    let timeout = |config: &Config| {
        let dial = &config.dials[0];
        config.timeout(dial.settings_of(&dial.sources[0]))
    };
    let own = config("", "command = [\"x\"]\ntimeout_ms = 5000").unwrap();
    assert_eq!(
        timeout(&own),
        Duration::from_secs(5),
        "not shortened to the tick"
    );
    assert_eq!(Config::parse(&own.to_toml().unwrap()).unwrap(), own);
    let inherited = config("timeout_ms = 4000", "command = [\"x\"]").unwrap();
    assert_eq!(timeout(&inherited), Duration::from_secs(4), "the dial's");
    let shared = config("", "command = [\"x\"]").unwrap();
    assert_eq!(
        timeout(&shared),
        Duration::from_millis(200),
        "without one, sensors_timeout_ms shortened to the tick"
    );
    let gpu = config("", "preset = \"gpu-temp\"\ntimeout_ms = 100").unwrap();
    assert_eq!(timeout(&gpu), Duration::from_millis(100));
    assert_eq!(Config::parse(&gpu.to_toml().unwrap()).unwrap(), gpu);

    for (dial, source, why) in [
        ("", "command = [\"x\"]\ntimeout_ms = 99", "too short"),
        ("", "command = [\"x\"]\ntimeout_ms = 60001", "too long"),
        (
            "",
            "sensor = \"k10temp-pci-00c3/temp1_input\"\ntimeout_ms = 1000",
            "on a sensor",
        ),
        ("", "file = \"/x\"\ntimeout_ms = 1000", "on a file"),
        (
            "",
            "preset = \"cpu-temp\"\ntimeout_ms = 1000",
            "on a sensor preset",
        ),
        (
            "timeout_ms = 1000",
            "file = \"/x\"",
            "on a dial without a command",
        ),
    ] {
        let error = config(dial, source).expect_err(why);
        assert_eq!(error.code, "configuration", "{why}: {error}");
    }
}

#[test]
fn sources_inherit_the_dials_settings_and_round_trip() {
    let config = Config::parse(&format!(
        "version = 1\nbackoff_max_ms = 30000\n[[dial]]\nname = \"credits\"\nuid = \"{UID}\"\n\
         debug = true\npoll_interval_ms = 60000\ntimeout_ms = 5000\nredraw_interval_ms = 0\ndelta = 2\naverage_ms = 60000\nbackoff_initial_ms = 2000\n\
         [[dial.source]]\ncommand = [\"x\"]\nmin = 0\nmax = 100\n\
         [[dial.source]]\nfile = \"/x\"\nmin = 0\nmax = 200\ndebug = false\npoll_interval_ms = 1000\nredraw_interval_ms = 2500\ndelta = \"5%\"\naverage_ms = 0\nbackoff = false\nsink = {{ kind = \"bar\" }}\n"
    ))
    .unwrap();
    let dial = &config.dials[0];
    let (first, second) = (&dial.sources[0], &dial.sources[1]);
    let poll =
        |ms| Some(PollInterval::try_make(Duration::from_millis(ms)).unwrap());
    let redraw =
        |ms| Some(RedrawInterval::try_make(Duration::from_millis(ms)).unwrap());
    assert_eq!(
        dial.settings,
        Settings {
            debug: Some(true),
            poll_interval: poll(60_000),
            timeout: Some(
                CommandTimeout::try_make(Duration::from_secs(5)).unwrap()
            ),
            redraw_interval: redraw(0),
            delta: Some(Delta::Absolute(2.0)),
            average: Some(
                AverageTime::try_make(Duration::from_secs(60)).unwrap()
            ),
            backoff: None,
            backoff_initial: Some(delay(2000)),
            backoff_max: None,
        }
    );
    assert_eq!(dial.settings_of(first), dial.settings, "all inherited");
    let own = dial.settings_of(second);
    assert_eq!(
        (
            own.debug(),
            own.poll_interval,
            own.timeout,
            own.redraw_interval(),
            own.delta,
            own.average(),
            dial.settings_of(first).average(),
        ),
        (
            false,
            poll(1000),
            dial.settings.timeout,
            Duration::from_millis(2500),
            Some(Delta::Percent(5.0)),
            None,
            Some(Duration::from_secs(60)),
        ),
        "a source's own values win, the rest inherited; average 0 is none"
    );
    let range = Some(scale(0.0, 200.0));
    assert_eq!(
        (
            dial.settings_of(first).threshold(range),
            own.threshold(range)
        ),
        (2.0, 10.0),
        "an absolute delta in the reading's unit, a percentage of the range"
    );
    assert_eq!(
        (config.backoff(dial.settings_of(first)), config.backoff(own)),
        (
            Some(Backoff {
                initial: delay(2000),
                max: delay(30_000)
            }),
            None
        ),
        "each backoff value comes from the source, its dial or the file"
    );
    assert_eq!(
        Settings::default().redraw_interval(),
        Duration::from_secs(5)
    );

    let text = config.to_toml().unwrap();
    assert!(
        text.contains("delta = 2.0")
            && text.contains("delta = \"5%\"")
            && text.contains("average_ms = 60000")
            && text.contains("average_ms = 0"),
        "{text}"
    );
    assert_eq!(Config::parse(&text).unwrap(), config);
}

#[test]
fn moving_average_follows_a_step_whatever_the_feeding_rate() {
    let value = |raw| SensorValue::try_make(raw).unwrap();
    let tau = Duration::from_secs(1);
    let step = |average, elapsed| {
        moving_average(average, value(100.0), elapsed, tau).raw()
    };
    assert_eq!(step(value(0.0), Duration::ZERO), 0.0, "no time, no move");
    let after_tau = step(value(0.0), tau);
    assert!(
        (after_tau - 100.0 * (1.0 - (-1.0f64).exp())).abs() < 1e-9,
        "63 % of the step after one time constant: {after_tau}"
    );
    // Read every 100 ms or once after 2 s, the average lands in one place.
    let fine = (0..20).fold(value(0.0), |average, _| {
        value(step(average, Duration::from_millis(100)))
    });
    let coarse = step(value(0.0), Duration::from_secs(2));
    assert!(
        (fine.raw() - coarse).abs() < 1e-9,
        "{} vs {coarse}",
        fine.raw()
    );
    assert_eq!(
        moving_average(
            value(f64::MAX),
            value(f64::MAX),
            Duration::from_millis(1),
            tau
        )
        .raw(),
        f64::MAX,
        "stays finite at the edge of the range"
    );
}

fn delay(ms: u64) -> BackoffDelay {
    BackoffDelay::try_make(Duration::from_millis(ms)).unwrap()
}

#[test]
fn backoff_is_on_by_default_and_doubles_up_to_its_max() {
    let config = Config::parse("version = 1\n").unwrap();
    let backoff = config.backoff(Settings::default()).unwrap();
    assert_eq!(
        (1..=8)
            .map(|failures| backoff.delay(failures).as_secs())
            .collect::<Vec<_>>(),
        [
            1,
            2,
            4,
            8,
            16,
            32,
            60,
            60
        ],
        "from 1 s, doubling, at most 1 min"
    );
    assert_eq!(
        backoff.delay(u32::MAX),
        Duration::from_secs(60),
        "no overflow"
    );
    assert_eq!(
        Backoff {
            initial: delay(5000),
            max: delay(1000)
        }
        .delay(3),
        Duration::from_secs(5),
        "a max below the first wait keeps the first wait"
    );

    let off = Config::parse("version = 1\nbackoff = false\n").unwrap();
    assert_eq!(off.backoff(Settings::default()), None, "off in the file");
    assert_eq!(
        off.backoff(Settings {
            backoff: Some(true),
            ..Settings::default()
        }),
        Some(backoff),
        "a dial or source turns it back on with the file's waits"
    );
    let text = off.to_toml().unwrap();
    assert!(text.contains("backoff = false"), "{text}");
    assert!(
        !config.to_toml().unwrap().contains("backoff"),
        "defaults are left out"
    );
}

#[test]
fn sinks_round_trip_and_leave_their_defaults_out() {
    let text = |sinks: &[&str]| {
        let sources: String = sinks
            .iter()
            .map(|sink| {
                format!(
                    "[[dial.source]]\nsensor = \"k10temp-pci-00c3/temp1_input\"\nmin = 0\nmax = 100\nsink = {sink}\n"
                )
            })
            .collect();
        format!(
            "version = 1\n[[dial]]\nname = \"cpu\"\nuid = \"{UID}\"\n{sources}"
        )
    };
    let defaults = Config::parse(&text(&[
        "{ kind = \"needle\" }",
        "{ kind = \"bar\" }",
        "{ kind = \"arc_below\" }",
        "{ kind = \"arc_above\" }",
        "{ kind = \"number\", x = 10, y = 100 }",
    ]))
    .unwrap();
    let sinks: Vec<_> = defaults.dials[0]
        .sources
        .iter()
        .map(|source| source.sink.clone())
        .collect();
    assert_eq!(
        sinks,
        [
            Sink::Needle,
            Sink::Bar {
                thickness: BAR_THICKNESS,
                range: MarkRange::Own,
                curve: Curve::Linear,
            },
            Sink::Arc {
                side: Side::Inside,
                thickness: ARC_THICKNESS,
                gap: ARC_GAP,
                label: Default::default(),
                range: MarkRange::Own,
                curve: Curve::Linear,
            },
            Sink::Arc {
                side: Side::Outside,
                thickness: ARC_THICKNESS,
                gap: ARC_GAP,
                label: Default::default(),
                range: MarkRange::Own,
                curve: Curve::Linear,
            },
            Sink::Number {
                x: Column::try_make(10).unwrap(),
                y: Row::try_make(100).unwrap(),
                size: TextSize::Large,
                decimals: NUMBER_DECIMALS,
                suffix: Default::default(),
            },
        ]
    );
    let written = defaults.to_toml().unwrap();
    for key in [
        "thickness",
        "gap",
        "size",
        "decimals",
        "suffix",
        "label",
        "\"needle\"",
    ] {
        assert!(!written.contains(key), "{key} is a default: {written}");
    }
    assert_eq!(Config::parse(&written).unwrap(), defaults);

    let own = Config::parse(&text(&[
        "{ kind = \"bar\", thickness = 12 }",
        "{ kind = \"arc_above\", thickness = 2, gap = 0, label = \"swap\" }",
        "{ kind = \"number\", x = 0, y = 143, size = \"5x7\", decimals = 2, suffix = \"C\" }",
    ]))
    .unwrap();
    let written = own.to_toml().unwrap();
    for key in [
        "thickness = 12",
        "gap = 0",
        "size = \"5x7\"",
        "decimals = 2",
        "suffix = \"C\"",
        "label = \"swap\"",
    ] {
        assert!(written.contains(key), "{key}: {written}");
    }
    assert_eq!(Config::parse(&written).unwrap(), own);
}

#[test]
#[cfg(feature = "source_json")]
fn files_read_numbers_or_filtered_json() {
    let dir = TempDir::new("inputs");
    let file = |name: &str, content: &str| {
        let path = dir.0.join(name);
        fs::write(&path, content).unwrap();
        path
    };
    let read = |external: External| external.read(Duration::from_secs(5), None);

    assert_eq!(
        read(External::file(file("n", " 17\n"), None).unwrap()),
        Ok(value(17.0)),
        "whitespace aside"
    );
    let json = file("t.json", r#"{"cpu": {"temp": 61.5, "name": "k10"}}"#);
    assert_eq!(
        read(External::file(json.clone(), Some(".cpu.temp".into())).unwrap()),
        Ok(value(61.5))
    );
    assert_eq!(
        read(External::file(file("bare", "3"), Some(".".into())).unwrap()),
        Ok(value(3.0)),
        ". takes a bare JSON number"
    );

    for (external, why) in [
        (
            External::file(dir.0.join("missing"), None).unwrap(),
            "a missing file",
        ),
        (
            External::file(json.clone(), Some(".cpu.name".into())).unwrap(),
            "a string",
        ),
        (
            External::file(json.clone(), Some(".gpu".into())).unwrap(),
            "null",
        ),
        (
            External::file(json.clone(), Some("empty".into())).unwrap(),
            "no output",
        ),
        (
            External::file(file("broken", "{"), Some(".".into())).unwrap(),
            "not JSON",
        ),
        (
            External::command(vec!["vu1ctl-no-such-program".into()], None)
                .unwrap(),
            "a missing program",
        ),
    ] {
        let started = std::time::Instant::now();
        assert!(
            external.read(Duration::from_millis(500), None).is_err(),
            "{why} gives no reading"
        );
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{why} is bounded"
        );
    }
}

#[test]
fn critical_ranges_round_trip_without_a_generated_face() {
    let text = format!(
        "version = 1\n[[dial]]\nname = \"cpu\"\nuid = \"{UID}\"\ncritical = [\"0..23\", \"32..1112\", \"-2.5..-1.25\", \"7..7\"]\n"
    );
    let config = Config::parse(&text).unwrap();
    let ranges = &config.dials[0].critical;
    assert!(ranges[0].contains(0.0) && ranges[0].contains(23.0));
    assert!(!ranges[0].contains(-0.01) && !ranges[0].contains(23.01));
    assert!(ranges[2].contains(-2.0));
    assert!(ranges[3].contains(7.0) && !ranges[3].contains(7.01));
    assert_eq!(Config::parse(&config.to_toml().unwrap()).unwrap(), config);
    let directory = TempDir::new("critical-persistence");
    let path = directory.0.join("vu1.toml");
    config_store::save(&path, &config).unwrap();
    vu1ctl::persist::persist(
        &path,
        Some(uid(UID)),
        &[
            vu1ctl::persist::Change::Backlight(None),
            vu1ctl::persist::Change::Value(None),
        ],
    )
    .unwrap();
    assert_eq!(
        Config::load(&path).unwrap(),
        config,
        "forgetting other settings keeps ranges"
    );
    let empty =
        Config::parse(&text.replace(
            "[\"0..23\", \"32..1112\", \"-2.5..-1.25\", \"7..7\"]",
            "[]",
        ))
        .unwrap();
    assert!(empty.dials[0].critical.is_empty());
    assert_eq!(Config::parse(&empty.to_toml().unwrap()).unwrap(), empty);
}

#[test]
fn critical_ranges_reject_malformed_nonfinite_and_reversed_bounds() {
    for range in [
        "23..0",
        "0..=23",
        "0...23",
        "0..",
        "..23",
        "23",
        "NaN..23",
        "0..inf",
        "-inf..0",
        "0..1..2",
        "0..1e999",
    ] {
        let text = format!(
            "version = 1\n[[dial]]\nname = \"cpu\"\nuid = \"{UID}\"\ncritical = [{range:?}]\n"
        );
        let error = Config::parse(&text).unwrap_err();
        assert!(error.message.contains("critical range"), "{range}: {error}");
    }
    for ranges in [
        "\"0..23\"",
        "[23]",
        "[true]",
    ] {
        let text = format!(
            "version = 1\n[[dial]]\nname = \"cpu\"\nuid = \"{UID}\"\ncritical = {ranges}\n"
        );
        assert!(Config::parse(&text).is_err(), "{ranges}");
    }
}

#[test]
fn patterns_pick_the_dials_entries_drive() {
    let cpu = uid("aaaaaaaaaaaaaaaaaaaa0001");
    let gpu = uid("aaaaaaaaaaaaaaaaaaaa0002");
    let net = uid("bbbbbbbbbbbbbbbbbbbb0003");
    let config = Config::parse(
        "version = 1\n\n\
         [[dial]]\nname = \"cpu\"\nuid = \"aaaaaaaaaaaaaaaaaaaa0001\"\nvalue = 10\n\n\
         [[dial]]\nname = \"gpu\"\nuid = \"aaaa*\"\nvalue = 20\n\n\
         [[dial]]\nname = \"net\"\nuid = \"bbbb*\"\nvalue = 30\n",
    )
    .unwrap();
    assert_eq!(Config::parse(&config.to_toml().unwrap()).unwrap(), config);
    // The command line finds an entry by its name, or by what its uid holds.
    let found = |text: &str| {
        config
            .find(&text.parse::<DialRef>().unwrap())
            .map(|dial| dial.name.to_string())
    };
    assert_eq!(found("gpu").as_deref(), Some("gpu"));
    assert_eq!(found("aaaa*").as_deref(), Some("gpu"));
    assert_eq!(found("aaaaaaaaaaaaaaaaaaaa0001").as_deref(), Some("cpu"));
    assert_eq!(
        found("aaaaaaaaaaaaaaaaaaaa0002"),
        None,
        "a UID a pattern matches"
    );
    assert_eq!(found("disk"), None);
    assert_eq!(
        config.binding(cpu).map(|b| &b.uid),
        Some(&DialMatch::Uid(cpu))
    );
    // The exact entry wins; the pattern takes the one dial left it matches.
    let all = config.resolve(&BTreeSet::from([
        cpu,
        gpu,
        net,
    ]));
    assert_eq!(
        all.dials,
        [
            (cpu, 0),
            (gpu, 1),
            (net, 2)
        ]
    );
    assert!(all.problems.is_empty() && all.unmatched.is_empty());

    // A pattern matching two dials drives neither, and they are not
    // unconfigured either; a pattern matching none is unmatched.
    let twin = uid("aaaaaaaaaaaaaaaaaaaa0004");
    let ambiguous = config.resolve(&BTreeSet::from([
        cpu,
        gpu,
        twin,
    ]));
    assert_eq!(ambiguous.dials, [(cpu, 0)]);
    assert_eq!(ambiguous.unmatched, [2]);
    assert_eq!(
        ambiguous.contested,
        BTreeSet::from([
            gpu,
            twin
        ])
    );
    assert!(ambiguous.claims(twin) && ambiguous.entry(twin).is_none());
    assert_eq!(ambiguous.problems.len(), 1);
    assert!(
        ambiguous.problems[0]
            .contains("gpu (aaaa*) matches several online dials"),
        "{:?}",
        ambiguous.problems
    );
    assert_eq!(
        config.resolve(&BTreeSet::new()).unmatched,
        [
            0,
            1,
            2
        ]
    );

    // A dial two patterns match is left alone.
    let overlap = Config::parse(
        "version = 1\n[[dial]]\nname = \"ones\"\nuid = \"*1\"\nvalue = 10\n\n[[dial]]\nname = \"as\"\nuid = \"aaaa*\"\nvalue = 20\n",
    )
    .unwrap()
    .resolve(&BTreeSet::from([cpu]));
    assert!(overlap.dials.is_empty());
    assert!(
        overlap.problems[0].contains("matches both ones (*1) and as (aaaa*)"),
        "{:?}",
        overlap.problems
    );
}

#[test]
fn names_and_patterns_are_checked() {
    let error = |text: &str| Config::parse(text).unwrap_err().message;
    let dial = |name: &str, uid: &str| {
        format!("[[dial]]\nname = \"{name}\"\nuid = \"{uid}\"\nvalue = 10\n")
    };
    let cases = [
        (
            format!("version = 1\n{}{}", dial("a", "0*"), dial("b", "0*")),
            "dial b and dial a both name 0*",
        ),
        (
            format!("version = 1\n{}{}", dial("a", UID), dial("a", "0*")),
            "dial a is configured more than once",
        ),
        (format!("version = 1\n{}", dial("a", "0g*")), "0g*"),
        (format!("version = 1\n{}", dial("a:cpu", UID)), "a:cpu"),
        (
            format!(
                "version = 1\n{}[[dial.source]]\nfile = \"/x\"\nsum_interfaces = false\n",
                dial("a", UID).replace("value = 10\n", "")
            ),
            "sum_interfaces needs interface",
        ),
    ];
    for (text, expected) in cases {
        let message = error(&text);
        assert!(message.contains(expected), "{text}: {message}");
    }
    assert_eq!(
        EntryName::of_uid(uid(UID)).to_string(),
        format!("dial_{UID}"),
        "the name of an entry created for a UID"
    );
    assert!(
        Config::parse(&format!(
            "version = 1\n{}",
            dial(&format!("dial_{UID}"), UID)
        ))
        .is_ok(),
        "that name is valid in the file"
    );
}

#[test]
fn a_daemon_table_is_rejected() {
    for text in [
        "version = 1\n\n[daemon]\nserial_port = \"/dev/ttyUSB0\"\n",
        "version = 1\n\n[daemon]\n",
    ] {
        let error = Config::parse(text).unwrap_err().message;
        assert!(error.contains("unknown field `daemon`"), "{text}: {error}");
    }
}

#[test]
fn auto_serial_is_off_unless_set_and_kept_by_rewrites() {
    let off = Config::parse("version = 1\n").unwrap();
    assert!(!off.auto_serial);
    assert!(!off.to_toml().unwrap().contains("auto_serial"));
    let on = Config::parse("version = 1\nauto_serial = true\n").unwrap();
    assert!(on.auto_serial);
    assert_eq!(Config::parse(&on.to_toml().unwrap()).unwrap(), on);
    assert!(Config::parse("version = 1\nauto_serial = \"yes\"\n").is_err());
}

#[test]
fn interface_patterns_write_sum_interfaces_only_when_off() {
    let parse = |extra: &str| {
        Config::parse(&format!(
            "version = 1\n[[dial]]\nname = \"net\"\nuid = \"{UID}\"\n[[dial.source]]\npreset = \"net-in\"\ninterface = \"enp*\"\n{extra}"
        ))
        .unwrap()
    };
    let sum = |config: &Config| match &config.dials[0].sources[0].input {
        Input::Network(network) => network.sum,
        other => panic!("{other:?}"),
    };
    let summed = parse("");
    assert!(sum(&summed));
    assert!(!summed.to_toml().unwrap().contains("sum_interfaces"));
    assert_eq!(parse("sum_interfaces = true\n"), summed);
    let single = parse("sum_interfaces = false\n");
    assert!(!sum(&single));
    let text = single.to_toml().unwrap();
    assert!(text.contains("sum_interfaces = false"), "{text}");
    assert_eq!(Config::parse(&text).unwrap(), single);
}

#[test]
fn a_dials_own_input_keys_are_its_first_source_and_drive_the_needle() {
    let head =
        format!("version = 1\n[[dial]]\nname = \"gas\"\nuid = \"{UID}\"\n");
    let input = "command = [\"/opt/bin/credits.sh\"]\nfilter = \".usage\"\nmin = 0.0\nmax = 100.0\n";
    let short =
        Config::parse(&format!("{head}poll_interval_ms = 3000\n{input}"))
            .unwrap();
    let long = Config::parse(&format!(
        "{head}poll_interval_ms = 3000\n[[dial.source]]\n{input}"
    ))
    .unwrap();
    assert_eq!(short, long);
    let dial = &short.dials[0];
    assert_eq!(dial.sources.len(), 1);
    assert_eq!(dial.sources[0].sink, Sink::Needle);
    // The dial's settings stay the dial's: its own source inherits them.
    assert!(dial.sources[0].settings.is_empty());
    assert_eq!(
        dial.settings.poll_interval,
        Some(PollInterval::try_make(Duration::from_millis(3000)).unwrap())
    );
    // Both forms are written the short way, and read back the same.
    for config in [
        &short,
        &long,
    ] {
        let text = config.to_toml().unwrap();
        assert!(!text.contains("[[dial.source]]"), "{text}");
        assert_eq!(&Config::parse(&text).unwrap(), config);
    }

    // The dial's own source comes first; the tables follow it.
    let mixed = Config::parse(&format!(
        "{head}{input}[[dial.source]]\nfile = \"/run/n\"\nsink = {{ kind = \"number\", x = 1, y = 1 }}\n"
    ))
    .unwrap();
    let sources = &mixed.dials[0].sources;
    assert_eq!(sources.len(), 2);
    assert_eq!(sources[0].sink, Sink::Needle);
    assert!(sources[1].sink.is_display());
    assert_eq!(Config::parse(&mixed.to_toml().unwrap()).unwrap(), mixed);
    // ...and errors in the tables count on from it.
    let error = Config::parse(&format!(
        "{head}{input}[[dial.source]]\nfile = \"/run/n\"\nfilter = \".x\"\nmin = 1\n"
    ))
    .unwrap_err()
    .message;
    assert!(error.contains("dial gas: source 2: min and max"), "{error}");

    // A first source with settings or a sink of its own keeps its table.
    for own in [
        "delta = 2.0\n",
        "sink = { kind = \"bar\" }\n",
    ] {
        let config =
            Config::parse(&format!("{head}[[dial.source]]\n{input}{own}"))
                .unwrap();
        let text = config.to_toml().unwrap();
        assert!(text.contains("[[dial.source]]"), "{text}");
        assert_eq!(Config::parse(&text).unwrap(), config);
    }
}

#[test]
fn changes_name_what_differs_by_dial_source_and_key() {
    let parse =
        |text: &str| Config::parse(&format!("version = 1\n{text}")).unwrap();
    let gas = format!(
        "[[dial]]\nname = \"gas\"\nuid = \"{UID}\"\ncommand = [\"/c\"]\nmin = 0\nmax = 100\nface = {{ title = \"GAS\" }}\n"
    );
    let goto = "[[dial]]\nname = \"goto\"\nuid = \"0102*\"\nvalue = 10\n";
    let before = parse(&format!("{gas}{goto}"));

    // Comments, layout and how a dial's own source is written change nothing.
    let same = parse(&format!(
        "# a comment\n\n[[dial]]\nname = \"gas\"\nuid = \"{UID}\"\nface = {{ title = \"GAS\" }}\n[[dial.source]]\ncommand = [\"/c\"]\nmax = 100\nmin = 0\n{goto}"
    ));
    assert_eq!(same.changes_from(&before).unwrap(), Vec::<String>::new());

    let after = parse(&format!(
        "interval_ms = 250\n[[dial]]\nname = \"gas\"\nuid = \"{UID}\"\ncommand = [\"/c\"]\nmin = 0\nmax = 100\nface = {{ title = \"FUEL\" }}\n[[dial.source]]\ncommand = [\"/c\"]\nmin = 0\nmax = 100\ndelta = \"5%\"\nsink = {{ kind = \"arc_below\" }}\n[[dial]]\nname = \"walk\"\nuid = \"0203*\"\nvalue = 20\n"
    ));
    let changes = after.changes_from(&before).unwrap();
    assert_eq!(
        changes,
        [
            "interval_ms: 500 → 250",
            "dial gas: face.title: \"GAS\" → \"FUEL\"",
            "dial gas: source 2 added: { command = [\"/c\"], min = 0.0, max = 100.0, delta = \"5%\", sink = { kind = \"arc_below\" } }",
            "dial walk: added",
            "dial goto: removed",
        ],
        "{changes:#?}"
    );
    let back = before.changes_from(&after).unwrap();
    assert!(
        back.contains(&"dial gas: source 2 removed".to_owned()),
        "{back:#?}"
    );

    // A setting moved onto the dial's own source shows on that source.
    let own = parse(&format!(
        "[[dial]]\nname = \"gas\"\nuid = \"{UID}\"\nface = {{ title = \"GAS\" }}\n[[dial.source]]\ncommand = [\"/c\"]\nmin = 0\nmax = 100\ndelta = 2\n{goto}"
    ));
    assert_eq!(
        own.changes_from(&before).unwrap(),
        ["dial gas: source 1 delta: (unset) → 2.0"]
    );
}

#[test]
fn uids_map_names_to_dials_without_two_names_for_one_uid() {
    let other = "0102030405060708090a0b0c";
    let parse = |text: &str| Config::parse(&format!("version = 1\n{text}"));
    let entry = |name: &str, own: &str| {
        format!("[[dial]]\nname = \"{name}\"\n{own}value = 10\n")
    };

    // An entry without a uid takes its name's from [uids]; names without an
    // entry may stand there too.
    let mapped = parse(&format!(
        "[uids]\ngas = \"{UID}\"\nspare = \"{other}\"\n{}",
        entry("gas", "")
    ))
    .unwrap();
    assert_eq!(mapped.dials[0].uid, DialMatch::Uid(uid(UID)));
    assert_eq!(mapped.binding(uid(UID)).unwrap().name, name("gas"));
    assert_eq!(
        mapped.mapped(&DialMatch::Uid(uid(other))),
        Some(&name("spare"))
    );
    let written = mapped.to_toml().unwrap();
    assert!(
        written.contains(&format!("[uids]\ngas = \"{UID}\"")),
        "{written}"
    );
    assert!(!written.contains(&format!("uid = \"{UID}\"")), "{written}");
    assert_eq!(Config::parse(&written).unwrap(), mapped);

    // Both may give it, as long as they agree; the file then keeps [uids].
    let both = parse(&format!(
        "[uids]\ngas = \"{UID}\"\n{}",
        entry("gas", &format!("uid = \"{UID}\"\n"))
    ))
    .unwrap();
    let mut expected = mapped.clone();
    expected.uids.remove(&name("spare"));
    assert_eq!(both, expected);
    assert!(
        !both
            .to_toml()
            .unwrap()
            .contains(&format!("uid = \"{UID}\""))
    );
    // An entry's own uid is still written where [uids] does not give it.
    let own = parse(&entry("gas", &format!("uid = \"{UID}\"\n"))).unwrap();
    assert!(own.to_toml().unwrap().contains(&format!("uid = \"{UID}\"")));

    for (text, expected) in [
        (
            format!(
                "[uids]\ngas = \"{UID}\"\n{}",
                entry("gas", &format!("uid = \"{other}\"\n"))
            ),
            format!(
                "dial gas: uid {other} differs from {UID}, which [uids] gives it"
            ),
        ),
        (entry("gas", ""), "dial gas: no uid".to_owned()),
        (
            format!("[uids]\ngas = \"{UID}\"\nfuel = \"{UID}\"\n"),
            format!("[uids] gives both fuel and gas the uid {UID}"),
        ),
        (
            format!(
                "[uids]\nfuel = \"{UID}\"\n{}",
                entry("gas", &format!("uid = \"{UID}\"\n"))
            ),
            format!("dial gas and dial fuel both name {UID}"),
        ),
        (
            format!(
                "[uids]\ngas = \"{UID}\"\n{}{}",
                entry("gas", ""),
                entry("fuel", &format!("uid = \"{UID}\"\n"))
            ),
            format!("dial fuel and dial gas both name {UID}"),
        ),
        (
            "[uids]\nGas = \"00*\"\n".to_owned(),
            "is not a dial name".to_owned(),
        ),
    ] {
        let message = parse(&text).unwrap_err().message;
        assert!(message.contains(&expected), "{text}: {message}");
    }
}

/// `install` keeps an existing vu1.toml, so a copy of the example must start
/// the service on every OS: no other OS's source or keys.
#[test]
fn example_loads_on_this_os() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("examples")
        .join("vu1.toml");
    let config = Config::load(&path).unwrap();
    assert_eq!(config.source, SourceKind::host_default());
    vu1ctl::install::check_sensors_config(&path).unwrap();
}
