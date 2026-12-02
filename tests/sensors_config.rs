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
    Backlight,
    Defaults,
    DialBinding,
    Rule,
    Scale,
    ScaleSetting,
    SensorValue,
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
use vu1ctl::sensors::input::{
    External,
    Input,
};
use vu1ctl::sensors::lhm::LhmUrl;
use vu1ctl::sensors::matching::DialMatch;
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
uid = "000102030405060708090a0b"
sensor = "k10temp-pci-00c3/temp1_input"
min = 30.0
max = 90.0
backlight = "rules"                    # "none" | "fixed" | "rules"
fixed = { red = 0, green = 0, blue = 255 }  # rules fallback
rules = [
  { up_to = 60,  red = 0,   green = 255, blue = 0 },
  { up_to = 85,  red = 255, green = 128, blue = 0 },
  { up_to = 100, red = 255, green = 0,   blue = 0 },
]
"#;

fn uid(text: &str) -> DialUid {
    text.parse().unwrap()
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
    let expected = DialBinding::new(
        uid(UID),
        Some((sensor(), ScaleSetting::Fixed(scale(30.0, 90.0)))),
        Backlight::rules(plan_rules(), Some(rgb(0, 0, 255))).unwrap(),
    )
    .unwrap();
    assert_eq!(config.dials, std::slice::from_ref(&expected));
    assert_eq!(config.binding(uid(UID)), Some(&expected));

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
    edited.set_binding(
        DialBinding::new(
            uid("ffffffffffffffffffffffff"),
            None,
            Backlight::Fixed(rgb(1, 2, 3)),
        )
        .unwrap(),
    );
    edited.set_binding(
        DialBinding::new(
            uid("aaaaaaaaaaaaaaaaaaaaaaaa"),
            Some((
                Input::Sensor("nct6798-isa-0290/fan1_input".parse().unwrap()),
                ScaleSetting::Fixed(scale(2000.0, 0.0)),
            )),
            Backlight::None,
        )
        .unwrap(),
    );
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

    // set_binding replaces in place; remove keeps the order of the rest.
    let replacement =
        DialBinding::new(uid(UID), None, Backlight::None).unwrap();
    edited.set_binding(replacement.clone());
    assert_eq!(
        edited
            .dials
            .iter()
            .map(|d| d.uid.to_string())
            .collect::<Vec<_>>(),
        [
            UID,
            "ffffffffffffffffffffffff",
            "aaaaaaaaaaaaaaaaaaaaaaaa"
        ]
    );
    assert_eq!(edited.binding(uid(UID)), Some(&replacement));
    assert!(edited.remove(&uid("ffffffffffffffffffffffff").into()));
    assert!(!edited.remove(&uid("ffffffffffffffffffffffff").into()));
    assert_eq!(
        edited
            .dials
            .iter()
            .map(|d| d.uid.to_string())
            .collect::<Vec<_>>(),
        [
            UID,
            "aaaaaaaaaaaaaaaaaaaaaaaa"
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
    let config = Config::parse(&format!("version = 1\n[[dial]]\nuid = \"{UID}\"\nbacklight = \"fixed\"\nfixed = {{ red = 1, green = 2, blue = 3 }}\n")).unwrap();
    assert_eq!(config.dials[0].backlight, Backlight::Fixed(rgb(1, 2, 3)));
    assert!(Config::parse(&format!("version = 1\n[[dial]]\nuid = \"{UID}\"\nbacklight = \"fixed\"\nfixed = {{ red = 1, green = 2, blue = 3, white = 4 }}\n")).is_err(), "the unlit white channel is not configurable");
    let config = Config::parse(&format!("version = 1\n[[dial]]\nuid = \"{UID}\"\nsensor = \"k10temp-pci-00c3/temp1_input\"\nmin = 30\nmax = 90\n")).unwrap();
    assert_eq!(
        config.dials[0],
        DialBinding::new(
            uid(UID),
            Some((sensor(), ScaleSetting::Fixed(scale(30.0, 90.0)))),
            Backlight::Inherit
        )
        .unwrap(),
        "integers are accepted; without a backlight key the dial inherits"
    );
    let config = Config::parse(&format!("version = 1\n[[dial]]\nuid = \"{UID}\"\nsensor = \"k10temp-pci-00c3/temp1_input\"\n")).unwrap();
    assert_eq!(
        config.dials[0].input,
        Some((sensor(), ScaleSetting::Current)),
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
        format!("version = 1\n[[dial]]\nuid = \"{UID}\"\n{body}\n")
    };
    let bound = |body: &str| {
        dial(&format!(
            "sensor = \"k10temp-pci-00c3/temp1_input\"\nmin = 30.0\nmax = 90.0\n{body}"
        ))
    };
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
        ("unknown dial key", dial("name = \"cpu\"")),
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
        ("bad uid", "version = 1\n[[dial]]\nuid = \"0001\"\n".into()),
        (
            "duplicate uid",
            format!(
                "version = 1\n[[dial]]\nuid = \"{UID}\"\n[[dial]]\nuid = \"{}\"\n",
                UID.to_uppercase()
            ),
        ),
        (
            "sensor without chip",
            dial("sensor = \"temp1_input\"\nmin = 0\nmax = 1"),
        ),
        (
            "unknown subfeature",
            dial("sensor = \"k10temp-pci-00c3/temp1_bogus\"\nmin = 0\nmax = 1"),
        ),
        (
            "blank in chip",
            dial("sensor = \"k10 temp/temp1_input\"\nmin = 0\nmax = 1"),
        ),
        (
            "min without max",
            dial("sensor = \"k10temp-pci-00c3/temp1_input\"\nmin = 0"),
        ),
        ("scale without sensor", dial("min = 0\nmax = 1")),
        (
            "max without min",
            dial("sensor = \"k10temp-pci-00c3/temp1_input\"\nmax = 1"),
        ),
        (
            "min equals max",
            dial("sensor = \"k10temp-pci-00c3/temp1_input\"\nmin = 5\nmax = 5"),
        ),
        (
            "nan scale",
            dial(
                "sensor = \"k10temp-pci-00c3/temp1_input\"\nmin = nan\nmax = 5",
            ),
        ),
        (
            "infinite scale",
            dial(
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
        ("value with a sensor", bound("value = 50")),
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
            "rules without sensor",
            dial(
                "backlight = \"rules\"\nrules = [{ up_to = 10, red = 1, green = 2, blue = 3 }]",
            ),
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
    let sensor = format!(
        "version = 1\n[[dial]]\nuid = \"{UID}\"\nsensor = \"k10temp-pci-00c3/temp1_input\"\nmin = 1.0\nmax = 2.0\n"
    );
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
            format!("{sensor}face = {{ title = \"a~b\" }}\n"),
            "contains `~`, which the face lettering cannot draw",
        ),
        (
            format!(
                "{sensor}auto_range = {{ window_ms = 10000, settle_ms = 5000, min_zoom = 0.0 }}\n"
            ),
            "Span: value not in",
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

    assert!(
        DialBinding::new(uid(UID), None, rules.clone()).is_err(),
        "rules need a sensor"
    );
    let binding = DialBinding::new(
        uid(UID),
        Some((sensor(), ScaleSetting::Fixed(scale(30.0, 90.0)))),
        rules.clone(),
    )
    .unwrap();
    let evaluate = |binding: &DialBinding, reading: Option<SensorValue>| {
        binding.evaluate_with(
            binding.scale_for(reading),
            reading,
            Defaults::default(),
        )
    };
    assert_eq!(
        evaluate(&binding, Some(value(66.0))),
        (Some(percent(60)), Some(green))
    );
    assert_eq!(
        evaluate(&binding, Some(value(66.7))),
        (Some(percent(61)), Some(orange))
    );
    assert_eq!(
        evaluate(&binding, Some(value(200.0))),
        (Some(percent(100)), Some(red))
    );
    assert_eq!(evaluate(&binding, None), (None, None));
    let fixed_only =
        DialBinding::new(uid(UID), None, Backlight::Fixed(red)).unwrap();
    assert_eq!(evaluate(&fixed_only, Some(value(50.0))), (None, Some(red)));

    // Without min/max the range is the reading ± 10 %, widened to whole numbers
    // whose span is a multiple of 4 so the 25 %, 50 % and 75 % numbers are whole.
    let current = DialBinding::new(
        uid(UID),
        Some((sensor(), ScaleSetting::Current)),
        rules,
    )
    .unwrap();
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
         [[dial]]\nuid = \"{UID}\"\nvalue = 70\n\n\
         [[dial]]\nuid = \"ffffffffffffffffffffffff\"\nbacklight = \"none\"\n\n\
         [[dial]]\nuid = \"aaaaaaaaaaaaaaaaaaaaaaaa\"\nsensor = \"k10temp-pci-00c3/temp1_input\"\nmin = 30\nmax = 90\n"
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
    ] = &config.dials[..]
    else {
        panic!("three dials: {:?}", config.dials);
    };
    assert_eq!(
        (own.value, &own.backlight),
        (Some(percent(70)), &Backlight::Inherit),
        "a missing backlight key inherits"
    );
    let evaluate = |binding: &DialBinding, reading: Option<SensorValue>| {
        binding.evaluate_with(
            binding.scale_for(reading),
            reading,
            config.defaults,
        )
    };
    assert_eq!(evaluate(own, None), (Some(percent(70)), Some(yellow)));
    assert_eq!(
        evaluate(dark, None),
        (Some(percent(30)), None),
        "the default value; \"none\" keeps the default colour away"
    );
    assert_eq!(
        evaluate(bound, Some(value(60.0))),
        (Some(percent(50)), Some(yellow)),
        "a sensor drives the needle, not the default value"
    );
    assert_eq!(evaluate(bound, None), (None, Some(yellow)));
    assert_eq!(Config::parse(&config.to_toml().unwrap()).unwrap(), config);

    let mut plain = Config::default();
    assert!(
        !plain.to_toml().unwrap().contains("default_"),
        "unset defaults are left out"
    );
    plain.set_binding(
        DialBinding::new(uid(UID), None, Backlight::Inherit)
            .unwrap()
            .with_value(Some(percent(5)))
            .unwrap(),
    );
    let written = plain.to_toml().unwrap();
    assert!(
        !written.contains("backlight"),
        "an inheriting dial writes no backlight key: {written}"
    );
    assert_eq!(Config::parse(&written).unwrap(), plain);

    let error = bound.clone().with_value(Some(percent(5))).unwrap_err();
    assert!(
        error.message.contains("unbind it first"),
        "a fixed value excludes an input: {error}"
    );
}

#[test]
fn dials_without_an_entry_go_dark_unless_told_to_take_the_defaults() {
    let other = uid("ffffffffffffffffffffffff");
    let shown = |unconfigured: &str| {
        let config = Config::parse(&format!(
            "version = 1\n{unconfigured}default_value = 30\ndefault_backlight = {{ red = 255, green = 255, blue = 255 }}\n\n\
             [[dial]]\nuid = \"{UID}\"\nvalue = 70\n"
        ))
        .unwrap();
        assert!(
            config.unconfigured_binding(uid(UID)).is_none(),
            "a dial with an entry"
        );
        assert_eq!(Config::parse(&config.to_toml().unwrap()).unwrap(), config);
        config
            .unconfigured_binding(other)
            .map(|binding| binding.evaluate_with(None, None, config.defaults))
    };
    assert_eq!(shown(""), Some((Some(percent(0)), Some(rgb(0, 0, 0)))));
    assert_eq!(
        shown("unconfigured = \"defaults\"\n"),
        Some((Some(percent(30)), Some(rgb(255, 255, 255))))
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
    let dial =
        |n: u8, body: &str| format!("[[dial]]\nuid = \"{n:024}\"\n{body}\n");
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
    assert!(config.dials[2].debug);
    let inputs: Vec<_> = config
        .dials
        .iter()
        .map(|dial| dial.input.clone().unwrap())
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
fn a_dial_timeout_bounds_its_command_beyond_the_tick() {
    let config = |body: &str| {
        Config::parse(&format!(
            "version = 1\ninterval_ms = 200\nsensors_timeout_ms = 2000\n[[dial]]\nuid = \"{UID}\"\n{body}\n"
        ))
    };
    let own = config("command = [\"x\"]\ntimeout_ms = 5000").unwrap();
    assert_eq!(
        own.input_timeout(&own.dials[0]),
        Duration::from_secs(5),
        "not shortened to the tick"
    );
    assert_eq!(Config::parse(&own.to_toml().unwrap()).unwrap(), own);
    let shared = config("command = [\"x\"]").unwrap();
    assert_eq!(
        shared.input_timeout(&shared.dials[0]),
        Duration::from_millis(200),
        "without one, sensors_timeout_ms shortened to the tick"
    );
    let gpu = config("preset = \"gpu-temp\"\ntimeout_ms = 100").unwrap();
    assert_eq!(gpu.input_timeout(&gpu.dials[0]), Duration::from_millis(100));
    assert_eq!(Config::parse(&gpu.to_toml().unwrap()).unwrap(), gpu);

    for (body, why) in [
        ("command = [\"x\"]\ntimeout_ms = 99", "too short"),
        ("command = [\"x\"]\ntimeout_ms = 60001", "too long"),
        (
            "sensor = \"k10temp-pci-00c3/temp1_input\"\ntimeout_ms = 1000",
            "on a sensor",
        ),
        ("file = \"/x\"\ntimeout_ms = 1000", "on a file"),
        (
            "preset = \"cpu-temp\"\ntimeout_ms = 1000",
            "on a sensor preset",
        ),
        ("timeout_ms = 1000", "without an input"),
    ] {
        let error = config(body).expect_err(why);
        assert_eq!(error.code, "configuration", "{why}: {error}");
    }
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
    let read =
        |external: External| external.read(Duration::from_secs(5), false);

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
            external.read(Duration::from_millis(500), false).is_err(),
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
        "version = 1\n[[dial]]\nuid = \"{UID}\"\ncritical = [\"0..23\", \"32..1112\", \"-2.5..-1.25\", \"7..7\"]\n"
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
            "version = 1\n[[dial]]\nuid = \"{UID}\"\ncritical = [{range:?}]\n"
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
            "version = 1\n[[dial]]\nuid = \"{UID}\"\ncritical = {ranges}\n"
        );
        assert!(Config::parse(&text).is_err(), "{ranges}");
    }
}

#[test]
fn patterns_and_aliases_pick_the_dials_entries_drive() {
    let cpu = uid("aaaaaaaaaaaaaaaaaaaa0001");
    let gpu = uid("aaaaaaaaaaaaaaaaaaaa0002");
    let net = uid("bbbbbbbbbbbbbbbbbbbb0003");
    let config = Config::parse(
        "version = 1\n\n[aliases]\ncpu = \"aaaaaaaaaaaaaaaaaaaa0001\"\nrest = \"bbbb*\"\n\n\
         [[dial]]\nuid = \"a:cpu\"\nvalue = 10\n\n\
         [[dial]]\nuid = \"aaaa*\"\nvalue = 20\n\n\
         [[dial]]\nuid = \"a:rest\"\nvalue = 30\n",
    )
    .unwrap();
    let text = config.to_toml().unwrap();
    assert!(text.contains("[aliases]\ncpu = \"aaaaaaaaaaaaaaaaaaaa0001\""));
    assert_eq!(Config::parse(&text).unwrap(), config);
    let alias: DialMatch = "a:cpu".parse().unwrap();
    assert_eq!(config.key_for(cpu), alias);
    assert_eq!(config.binding(cpu).map(|b| &b.uid), Some(&alias));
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
    // unconfigured either; the alias of an absent pattern is unmatched.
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
        ambiguous.problems[0].contains("aaaa* matches several online dials"),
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
        "version = 1\n[[dial]]\nuid = \"*1\"\nvalue = 10\n\n[[dial]]\nuid = \"aaaa*\"\nvalue = 20\n",
    )
    .unwrap()
    .resolve(&BTreeSet::from([cpu]));
    assert!(overlap.dials.is_empty());
    assert!(overlap.problems[0].contains("matches both *1 and aaaa*"));
}

#[test]
fn aliases_and_patterns_are_checked() {
    let error = |text: &str| Config::parse(text).unwrap_err().message;
    let dial = |uid: &str| format!("[[dial]]\nuid = \"{uid}\"\nvalue = 10\n");
    let cases = [
        (
            format!("version = 1\n{}", dial("a:cpu")),
            "dial a:cpu: no alias cpu in [aliases]",
        ),
        (
            format!(
                "version = 1\n[aliases]\ncpu = \"a:gpu\"\ngpu = \"{UID}\"\n"
            ),
            "alias cpu names another alias",
        ),
        (
            format!(
                "version = 1\n[aliases]\ncpu = \"{UID}\"\n{}{}",
                dial("a:cpu"),
                dial(UID)
            ),
            "both name",
        ),
        (
            format!("version = 1\n{}{}", dial("0*"), dial("0*")),
            "more than once",
        ),
        (format!("version = 1\n{}", dial("0g*")), "0g*"),
        (
            format!("version = 1\n[aliases]\n1cpu = \"{UID}\"\n"),
            "1cpu",
        ),
        (
            format!("version = 1\n{}sum_interfaces = false\n", dial(UID)),
            "sum_interfaces needs interface",
        ),
    ];
    for (text, expected) in cases {
        let message = error(&text);
        assert!(message.contains(expected), "{text}: {message}");
    }
}

#[test]
fn the_daemon_table_is_checked_and_kept_by_rewrites() {
    let text = format!(
        "version = 1\n\n[daemon]\nserial_port = \"/dev/ttyUSB0\"\nauto_serial = true\n\n[[dial]]\nuid = \"{UID}\"\nvalue = 10\n"
    );
    let mut config = Config::parse(&text).unwrap();
    config.remove(&uid(UID).into());
    let rewritten = config.to_toml().unwrap();
    assert!(
        rewritten.contains(
            "[daemon]\nserial_port = \"/dev/ttyUSB0\"\nauto_serial = true"
        ),
        "{rewritten}"
    );
    let error = Config::parse("version = 1\n[daemon]\nmax_connections = 0\n")
        .unwrap_err()
        .message;
    assert!(
        error.contains("max_connections = 0") && error.contains("1..=1024"),
        "{error}"
    );
}

#[test]
fn interface_patterns_write_sum_interfaces_only_when_off() {
    let parse = |extra: &str| {
        Config::parse(&format!(
            "version = 1\n[[dial]]\nuid = \"{UID}\"\npreset = \"net-in\"\ninterface = \"enp*\"\n{extra}"
        ))
        .unwrap()
    };
    let sum = |config: &Config| match &config.dials[0].input.as_ref().unwrap().0
    {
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
