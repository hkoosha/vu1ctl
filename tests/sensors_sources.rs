//! The portable half of the sensor sources: the `sensors -j` parser and
//! sensor classification. The Linux hosts' runner and hwmon tests are unit
//! tests in `src/os/linux/`.
use vu1ctl::sensors::binding::SensorValue;
use vu1ctl::sensors::lmsensors::parse;
use vu1ctl::sensors::reading::{
    Quantity,
    Reading,
    SensorId,
    classify,
};

fn id(text: &str) -> SensorId {
    text.parse().unwrap()
}
fn find<'a>(
    readings: &'a [Reading],
    text: &str,
) -> &'a Reading {
    readings
        .iter()
        .find(|r| r.id.to_string() == text)
        .unwrap_or_else(|| panic!("{text} missing"))
}

/// Synthetic `sensors -j` output in lm-sensors' old JSON format (compact printf output), covering
/// Adapter strings, duplicate labels, unescaped labels, NaN for unreadable subfeatures, `-nan`, limits and alarms.
const SENSORS_JSON: &str = include_str!("fixtures/sensors.json");

#[test]
fn parser_reads_sensors_json() {
    let readings = parse(SENSORS_JSON.as_bytes()).unwrap();
    let tctl = find(&readings, "k10temp-pci-00c3/temp1_input");
    assert_eq!(
        (
            tctl.label.as_str(),
            tctl.value.map(SensorValue::raw),
            tctl.unit,
            tctl.quantity,
            tctl.measurement
        ),
        ("Tctl", Some(42.75), "°C", Quantity::Temperature, true)
    );
    let alarm = find(&readings, "nct6798-isa-0290/in0_alarm");
    assert_eq!(
        (
            alarm.label.as_str(),
            alarm.value.map(SensorValue::raw),
            alarm.unit,
            alarm.quantity,
            alarm.measurement
        ),
        ("in0", Some(0.0), "", Quantity::Boolean, false)
    );
    let limit = find(&readings, "nct6798-isa-0290/in0_max");
    assert_eq!(
        (
            limit.value.map(SensorValue::raw),
            limit.unit,
            limit.quantity,
            limit.measurement
        ),
        (Some(1.744), "V", Quantity::Voltage, false)
    );
    // Duplicate labels within one chip are kept, in source order.
    let cputin: Vec<_> = readings
        .iter()
        .filter(|r| r.label == "CPUTIN")
        .map(|r| {
            (
                r.id.subfeature().as_str().to_owned(),
                r.value.map(SensorValue::raw),
            )
        })
        .collect();
    assert_eq!(
        cputin,
        [
            ("temp2_input".to_owned(), Some(35.5)),
            ("temp8_input".to_owned(), None)
        ]
    );
    assert_eq!(
        find(&readings, "nct6798-isa-0290/temp7_input").value,
        None,
        "NaN is unavailable, never zero"
    );
    let odd = find(&readings, "nct6798-isa-0290/fan2_input");
    assert_eq!(
        (odd.label.as_str(), odd.value),
        (r"Fan\Speed {A}, x", None),
        "labels are not unescaped; infinity is unavailable"
    );
    assert!(
        readings
            .iter()
            .all(|r| r.id.subfeature().as_str() != "temp1_foo"),
        "unknown subfeatures are skipped"
    );
    assert!(
        readings
            .iter()
            .all(|r| r.id.chip().as_str() != "dell_ddv-virtual-0")
    );
    let pwm = find(&readings, "nct6798-isa-0290/pwm1");
    assert_eq!(
        (pwm.label.as_str(), pwm.unit, pwm.quantity, pwm.measurement),
        ("pwm1", "%", Quantity::Pwm, true)
    );
    assert_eq!(
        find(&readings, "nct6798-isa-0290/pwm1_enable").quantity,
        Quantity::Boolean
    );
    assert_eq!(
        find(&readings, "nct6798-isa-0290/pwm1_mode").quantity,
        Quantity::None
    );
    assert_eq!(find(&readings, "nct6798-isa-0290/pwm1_freq").unit, "Hz");
    assert_eq!(
        find(&readings, "nct6798-isa-0290/fan1_pulses").quantity,
        Quantity::None
    );
    assert_eq!(
        find(&readings, "nct6798-isa-0290/temp1_type").quantity,
        Quantity::None
    );
    assert_eq!(
        find(&readings, "nct6798-isa-0290/temp1_offset").quantity,
        Quantity::None
    );
    let vid = find(&readings, "nct6798-isa-0290/cpu0_vid");
    assert_eq!(
        (vid.label.as_str(), vid.unit, vid.measurement),
        ("cpu0_vid", "V", true)
    );
    assert_eq!(
        find(&readings, "nct6798-isa-0290/intrusion0_alarm").quantity,
        Quantity::Boolean
    );
    assert_eq!(
        find(&readings, "nct6798-isa-0290/beep_enable").quantity,
        Quantity::Boolean
    );
    let power = find(&readings, "amdgpu-pci-0300/power1_average");
    assert_eq!(
        (
            power.value.map(SensorValue::raw),
            power.unit,
            power.measurement
        ),
        (Some(15.0), "W", true)
    );
    assert!(!find(&readings, "amdgpu-pci-0300/power1_cap").measurement);
    assert_eq!(
        find(&readings, "amdgpu-pci-0300/power1_average_interval").unit,
        "s"
    );
    assert_eq!(find(&readings, "amdgpu-pci-0300/freq1_input").unit, "Hz");
    assert_eq!(find(&readings, "amdgpu-pci-0300/energy1_input").unit, "J");
    assert_eq!(
        find(&readings, "amdgpu-pci-0300/curr1_input")
            .value
            .map(SensorValue::raw),
        Some(-1.5)
    );
    assert_eq!(
        find(&readings, "amdgpu-pci-0300/humidity1_input").unit,
        "%RH"
    );
    assert_eq!(find(&readings, "nct6798-isa-0290/fan1_input").unit, "RPM");
    assert_eq!(readings.len(), 36);
    let order: Vec<_> =
        readings.iter().take(3).map(|r| r.id.to_string()).collect();
    assert_eq!(
        order,
        [
            "k10temp-pci-00c3/temp1_input",
            "k10temp-pci-00c3/temp3_input",
            "nct6798-isa-0290/in0_input"
        ]
    );
}

#[test]
fn parser_accepts_pretty_printed_output_and_rejects_malformed_input() {
    let pretty = "{\n   \"acpitz-acpi-0\":{\n      \"Adapter\": \"ACPI interface\",\n      \"temp1\":{\n         \"temp1_input\": 16.800,\n         \"temp1_crit\": 2e1\n      }\n   }\n}\n";
    let readings = parse(pretty.as_bytes()).unwrap();
    assert_eq!(
        readings
            .iter()
            .map(|r| (r.id.to_string(), r.value.map(SensorValue::raw)))
            .collect::<Vec<_>>(),
        [
            ("acpitz-acpi-0/temp1_input".to_owned(), Some(16.8)),
            ("acpitz-acpi-0/temp1_crit".to_owned(), Some(20.0))
        ]
    );
    assert_eq!(parse(b"{}").unwrap(), []);
    for bad in [
        "",
        "{",
        "[1]",
        "\"x\"",
        "{\"a\":}",
        "{\"a\":1}",
        "{\"a\":{\"b\":{\"c\":{\"d\":1}}}}",
        "{\"a\":{\"b\":{\"temp1_input\":1.0}}} x",
        "{\"a\":{\"b\":{\"temp1_input\":\"x\"}}}",
        "{\"a\":{\"b\":{\"temp1_input\":1.0.0}}}",
        "{\"a\":{\"b\":{\"temp1_input\":1,}}}",
        "{\"a\":{\"b\":{\"temp1_input\":12abc}}}",
        "{\"a\":{\"b\":{\"temp1_input\":nanx}}}",
        "{\"a\":{\"b\":{\"temp1_input\":-}}}",
        "{\"a\":{\"b\":{\"temp1_input\" 1}}}",
        "{\"a\":{\"b\":{\"temp1_input\":1}}",
        "{\"a\":{\"b\":{\"temp1_input\":1}",
        "{\"a\":{\"b\":{\"temp1_input\":1e}}}",
        "{a:{}}",
        "{\"a\":{\"b\":1}}",
        "{\"unterminated",
    ] {
        let error = parse(bad.as_bytes()).expect_err(bad);
        assert_eq!(error.code, "sensor_source", "{bad}: {error}");
    }
}

#[test]
fn identifiers_and_classification() {
    let sensor = id("k10temp-pci-00c3/temp1_input");
    assert_eq!(
        (
            sensor.chip().as_str(),
            sensor.subfeature().as_str(),
            sensor.to_string().as_str()
        ),
        (
            "k10temp-pci-00c3",
            "temp1_input",
            "k10temp-pci-00c3/temp1_input"
        )
    );
    assert_eq!(
        serde_json::to_string(&sensor).unwrap(),
        "\"k10temp-pci-00c3/temp1_input\""
    );
    assert_eq!(
        serde_json::from_str::<SensorId>("\"k10temp-pci-00c3/temp1_input\"")
            .unwrap(),
        sensor
    );
    for bad in [
        "k10temp",
        "/temp1_input",
        "a b/temp1_input",
        "a\"b/temp1_input",
        "k10temp/temp1_bogus",
        "k10temp/temp1",
        "k10temp/x/temp1_input",
        "k10temp/temp_input",
        "é/temp1_input",
    ] {
        assert_eq!(
            bad.parse::<SensorId>().expect_err(bad).code,
            "validation",
            "{bad}"
        );
    }
    assert!(
        format!("{}/temp1_input", "c".repeat(128))
            .parse::<SensorId>()
            .is_ok()
    );
    assert!(
        format!("{}/temp1_input", "c".repeat(129))
            .parse::<SensorId>()
            .is_err()
    );
    let check = |name: &str,
                 feature: &str,
                 quantity: Quantity,
                 measurement: bool,
                 scale: f64| {
        let s = classify(name).unwrap_or_else(|| panic!("{name}"));
        assert_eq!(
            (s.feature.as_str(), s.quantity, s.measurement, s.scale),
            (feature, quantity, measurement, scale),
            "{name}"
        );
    };
    check("in0_input", "in0", Quantity::Voltage, true, 1000.0);
    check("in10_rated_max", "in10", Quantity::Voltage, false, 1000.0);
    check("in0_alarm", "in0", Quantity::Boolean, false, 1.0);
    check("fan1_input", "fan1", Quantity::Rpm, true, 1.0);
    check("fan1_div", "fan1", Quantity::None, false, 1.0);
    check("fan1_fault", "fan1", Quantity::Boolean, false, 1.0);
    check("temp1_input", "temp1", Quantity::Temperature, true, 1000.0);
    check(
        "temp1_crit_hyst",
        "temp1",
        Quantity::Temperature,
        false,
        1000.0,
    );
    check("temp1_offset", "temp1", Quantity::None, false, 1000.0);
    check("temp1_type", "temp1", Quantity::None, false, 1.0);
    check(
        "temp1_emergency_alarm",
        "temp1",
        Quantity::Boolean,
        false,
        1.0,
    );
    check("power1_average", "power1", Quantity::Power, true, 1e6);
    check("power1_input", "power1", Quantity::Power, true, 1e6);
    check("power1_cap", "power1", Quantity::Power, false, 1e6);
    check(
        "power1_average_interval",
        "power1",
        Quantity::Interval,
        false,
        1000.0,
    );
    check("power1_cap_alarm", "power1", Quantity::Boolean, false, 1.0);
    check("energy1_input", "energy1", Quantity::Energy, true, 1e6);
    check("curr1_input", "curr1", Quantity::Current, true, 1000.0);
    check("curr1_crit_alarm", "curr1", Quantity::Boolean, false, 1.0);
    check(
        "humidity1_input",
        "humidity1",
        Quantity::Humidity,
        true,
        1000.0,
    );
    check("pwm1", "pwm1", Quantity::Pwm, true, 2.55);
    check("pwm1_freq", "pwm1", Quantity::Frequency, false, 1.0);
    check("pwm1_enable", "pwm1", Quantity::Boolean, false, 1.0);
    check("pwm1_mode", "pwm1", Quantity::None, false, 1.0);
    check("pwm10", "pwm1", Quantity::Pwm, true, 2.55); // libsensors' get_feature_name keeps four bytes for pwm
    check("cpu0_vid", "cpu0_vid", Quantity::Voltage, true, 1000.0);
    check(
        "intrusion0_alarm",
        "intrusion0",
        Quantity::Boolean,
        false,
        1.0,
    );
    check(
        "intrusion0_beep",
        "intrusion0",
        Quantity::Boolean,
        false,
        1.0,
    );
    check("beep_enable", "beep_enable", Quantity::Boolean, false, 1.0);
    check("freq1_input", "freq1", Quantity::Frequency, true, 1.0);
    for unknown in [
        "temp1",
        "temp_input",
        "tempx_input",
        "temp1-input",
        "fan1_pulse",
        "pwm1_input",
        "energy1_max",
        "beep",
        "in1_input_x",
        "name",
        "uevent",
        "temp1_label",
    ] {
        assert!(classify(unknown).is_none(), "{unknown}");
    }
}
