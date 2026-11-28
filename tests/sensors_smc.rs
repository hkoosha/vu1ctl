//! The `smc` source's portable mapper. The fixtures are synthetic key tables
//! in the style of an Intel MacBook Pro and an Apple Silicon Mac: no recorded
//! hardware dumps are available.
use std::collections::{
    BTreeMap,
    BTreeSet,
};
use std::fs;
use std::path::PathBuf;

use vu1ctl::sensors::binding::SensorValue;
use vu1ctl::sensors::reading::{
    Quantity,
    SensorId,
};
use vu1ctl::sensors::smc::{
    SmcValue,
    readings,
    sample,
    wanted,
};

/// A key from its code, data type and bytes in hex.
fn smc_value(
    key: &str,
    data_type: &str,
    hex: &str,
) -> SmcValue {
    SmcValue {
        key: key.as_bytes().try_into().unwrap(),
        data_type: data_type.as_bytes().try_into().unwrap(),
        bytes: (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect(),
    }
}

fn fixture(name: &str) -> Vec<SmcValue> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/smc")
        .join(name);
    let text = fs::read_to_string(&path).unwrap();
    let table: serde_json::Value = serde_json::from_str(&text).unwrap();
    let field = |key: &serde_json::Value, name: &str| -> String {
        key[name].as_str().unwrap().to_owned()
    };
    table["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| {
            smc_value(
                &field(key, "key"),
                &field(key, "type"),
                &field(key, "bytes"),
            )
        })
        .collect()
}

/// What `summary` lists, from `(id, label, value)`.
fn expected<const N: usize>(
    readings: [(&str, &str, f64); N]
) -> Vec<(String, String, SensorValue)> {
    readings
        .into_iter()
        .map(|(id, label, raw)| (id.to_owned(), label.to_owned(), value(raw)))
        .collect()
}

fn id(text: &str) -> SensorId {
    text.parse().unwrap()
}

fn value(raw: f64) -> SensorValue {
    SensorValue::try_make(raw).unwrap()
}

/// `(id, label, value)` of each reading, in order.
fn summary(values: &[SmcValue]) -> Vec<(String, String, SensorValue)> {
    readings(values)
        .into_iter()
        .map(|reading| {
            (
                reading.id.to_string(),
                reading.label,
                reading.value.expect("readings have values"),
            )
        })
        .collect()
}

#[test]
fn intel_keys_map_to_numbered_temperatures_and_fans() {
    let values = fixture("intel.json");
    // temp1 is TA0P (0 °C) and temp5 TH0P (−127 °C): both skipped. TC0E has
    // no numeric type; the second TC0D is a duplicate.
    assert_eq!(
        summary(&values),
        expected([
            ("smc/temp2_input", "TC0D CPU die", 61.25),
            ("smc/temp3_input", "TC0P CPU proximity", 58.5),
            ("smc/temp4_input", "TG0P GPU proximity", 53.0),
            ("smc/fan1_input", "F0Ac", 2000.0),
            ("smc/fan2_input", "F1Ac", 2125.0),
        ])
    );
    let all = readings(&values);
    assert!(all[..3].iter().all(|r| r.quantity == Quantity::Temperature));
    assert!(all[..3].iter().all(|r| r.unit == "°C" && r.measurement));
    assert!(all[3..].iter().all(|r| r.quantity == Quantity::Rpm));
}

#[test]
fn apple_silicon_keys_decode_little_endian_floats() {
    let values = fixture("apple_silicon.json");
    // temp2 is TaLP (NaN), temp6 Tp09 (2 bytes for a flt) and temp7 Ts0P
    // (1000 °C): all skipped.
    assert_eq!(
        summary(&values),
        expected([
            ("smc/temp1_input", "TB0T battery", 30.5),
            ("smc/temp3_input", "Tg05 GPU die", 39.0),
            ("smc/temp4_input", "Tp01 CPU core die", 45.5),
            ("smc/temp5_input", "Tp05 CPU core die", 47.25),
            ("smc/fan1_input", "F0Ac", 0.0),
        ])
    );
}

#[test]
fn numbering_does_not_depend_on_input_order_or_values() {
    let mut values = fixture("apple_silicon.json");
    let before = summary(&values);
    values.reverse();
    // Reversed, the duplicate-free table maps the same.
    assert_eq!(summary(&values), before);
    // A key turning implausible leaves a gap; the others keep their ids.
    let tg05 = values.iter_mut().find(|v| &v.key == b"Tg05").unwrap();
    tg05.bytes = 0f32.to_le_bytes().to_vec();
    let ids: Vec<String> = summary(&values).into_iter().map(|r| r.0).collect();
    assert_eq!(
        ids,
        [
            "smc/temp1_input",
            "smc/temp4_input",
            "smc/temp5_input",
            "smc/fan1_input",
        ]
    );
}

#[test]
fn sample_reports_skipped_keys_as_unavailable() {
    let values = fixture("intel.json");
    let ids = BTreeSet::from([
        id("smc/temp1_input"),
        id("smc/temp3_input"),
        id("smc/fan2_input"),
        id("smc/temp6_input"),
    ]);
    assert_eq!(
        sample(&values, &ids),
        BTreeMap::from([
            (id("smc/temp1_input"), None),
            (id("smc/temp3_input"), Some(value(58.5))),
            (id("smc/fan2_input"), Some(value(2125.0))),
        ])
    );
}

#[test]
fn fixed_point_and_integer_types_decode() {
    let values = [
        smc_value("TA0P", "sp87", "1e40"),
        smc_value("TA1P", "sp96", "0f40"),
        smc_value("TA2P", "sp4b", "1000"),
        smc_value("TA3P", "ui8 ", "2a"),
        smc_value("TA4P", "ui16", "002b"),
        smc_value("TA5P", "ui32", "0000002c"),
        smc_value("TA6P", "sp78", "f600"),
        // Sign + 10 + 5 bits, a type Apple uses: 0x1000 / 2^5.
        smc_value("TA7P", "spa5", "1000"),
        // Sign + 8 + 8 bits overflow 16: not a numeric type, so not numbered.
        smc_value("TA8P", "sp88", "1000"),
        smc_value("F2Ac", "fp88", "0580"),
    ];
    assert_eq!(
        summary(&values),
        expected([
            ("smc/temp1_input", "TA0P ambient", 60.5),
            ("smc/temp2_input", "TA1P", 61.0),
            ("smc/temp3_input", "TA2P", 2.0),
            ("smc/temp4_input", "TA3P", 42.0),
            ("smc/temp5_input", "TA4P", 43.0),
            ("smc/temp6_input", "TA5P", 44.0),
            ("smc/temp7_input", "TA6P", -10.0),
            ("smc/temp8_input", "TA7P", 128.0),
            ("smc/fan1_input", "F2Ac", 5.5),
        ])
    );
}

#[test]
fn only_temperatures_and_fan_speeds_are_wanted() {
    assert!(wanted(b"TC0P"));
    assert!(wanted(b"Tp01"));
    assert!(wanted(b"F0Ac"));
    assert!(wanted(b"F9Ac"));
    assert!(!wanted(b"F0Mn"));
    assert!(!wanted(b"FNum"));
    assert!(!wanted(b"#KEY"));
    assert!(!wanted(b"PCPC"));
}
