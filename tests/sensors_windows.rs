//! The `windows` source's portable half: register decoding, power from
//! energy counters, and the readings presets find. Register values are
//! synthetic, built from the documented bit fields.
use std::collections::BTreeSet;
use std::time::{
    Duration,
    Instant,
};

use vu1ctl::sensors::binding::SensorValue;
use vu1ctl::sensors::input::Input;
use vu1ctl::sensors::preset::Preset;
use vu1ctl::sensors::reading::{
    Quantity,
    SensorId,
};
use vu1ctl::sensors::windows::{
    Channel,
    Energy,
    PciAddress,
    coretemp,
    energy_unit,
    readings,
    sample,
    tctl,
    tctl_offset,
};

fn id(text: &str) -> SensorId {
    text.parse().unwrap()
}

fn value(raw: f64) -> Option<SensorValue> {
    Some(SensorValue::try_make(raw).unwrap())
}

/// `(id, label, value)` of each reading, in order.
fn summary(channels: &[Channel]) -> Vec<(String, String, Option<SensorValue>)> {
    readings(channels)
        .into_iter()
        .map(|reading| (reading.id.to_string(), reading.label, reading.value))
        .collect()
}

#[test]
fn intel_package_temperature_is_tjmax_less_the_readout() {
    // TjMax 100 °C in bits 23:16; readout 45 in bits 22:16, with the status
    // and log bits around it set.
    assert_eq!(coretemp(0x0064_0000, 0x882d_0003), 55.0);
    // A TCC offset (bits 29:24) does not move TjMax.
    assert_eq!(coretemp(0x0a69_0000, 0x0014_0000), 85.0);
    // No TjMax reported: 100 °C, as Linux coretemp.
    assert_eq!(coretemp(0, 0x0028_0000), 60.0);
}

#[test]
fn amd_tctl_decodes_eighth_degrees_and_the_range_offset() {
    let raw = |eighths: u32| eighths << 21;
    assert_eq!(tctl(raw(423)), 52.875);
    // Range select (bit 19): the reading is 49 °C high.
    assert_eq!(tctl(raw(800) | 1 << 19), 51.0);
    // Both TJ select bits (17:16) do the same.
    assert_eq!(tctl(raw(800) | 3 << 16), 51.0);
    // One of them does not.
    assert_eq!(tctl(raw(800) | 1 << 16), 100.0);
}

#[test]
fn only_listed_zen_1_parts_have_a_tctl_offset() {
    assert_eq!(
        tctl_offset(0x17, "AMD Ryzen 7 1800X Eight-Core Processor"),
        Some(20.0)
    );
    assert_eq!(
        tctl_offset(0x17, "AMD Ryzen 7 2700X Eight-Core Processor"),
        Some(10.0)
    );
    assert_eq!(
        tctl_offset(0x17, "AMD Ryzen Threadripper 2990WX 32-Core Processor"),
        Some(27.0)
    );
    assert_eq!(
        tctl_offset(0x17, "AMD Ryzen 7 2700 Eight-Core Processor"),
        None
    );
    assert_eq!(
        tctl_offset(0x19, "AMD Ryzen 9 5950X 16-Core Processor"),
        None
    );
}

#[test]
fn package_power_comes_from_energy_between_reads() {
    // Intel's usual ESU 14 and AMD's 16.
    assert_eq!(energy_unit(0x000a_0e03), 1.0 / 16_384.0);
    assert_eq!(energy_unit(0x000a_1003), 1.0 / 65_536.0);
    let unit = 1.0 / 16_384.0;
    let start = Instant::now();
    let mut energy = Energy::default();
    assert!(!energy.primed(start));
    assert_eq!(energy.power(1_000, start, unit), None);
    assert!(energy.primed(start));
    // 65 W for half a second.
    let half = start + Duration::from_millis(500);
    let counts = (65.0 * 0.5 * 16_384.0) as u32;
    let watts = energy.power(1_000 + counts, half, unit).unwrap();
    assert!((watts - 65.0).abs() < 0.001, "{watts}");
    // The 32-bit counter wraps: 16 384 counts, 1 J, in half a second.
    let mut energy = Energy::default();
    energy.power(u32::MAX - 8_191, start, unit);
    let watts = energy.power(8_192, half, unit).unwrap();
    assert!((watts - 2.0).abs() < 0.001, "{watts}");
    // No time between reads gives no rate; a failed read starts over.
    assert_eq!(energy.power(9_000, half, unit), None);
    energy.forget();
    let later = half + Duration::from_secs(1);
    assert_eq!(energy.power(9_000, later, unit), None);
    // A count a minute old may have wrapped more than once: a first one again.
    let stale = later + Duration::from_secs(60);
    assert!(!energy.primed(stale));
    assert_eq!(energy.power(9_000 + 16_384, stale, unit), None);
    let next = stale + Duration::from_secs(1);
    let watts = energy.power(9_000 + 32_768, next, unit).unwrap();
    assert!((watts - 1.0).abs() < 0.001, "{watts}");
}

#[test]
fn channels_map_to_linux_style_readings() {
    let dgpu = PciAddress {
        bus: 1,
        device: 0,
        function: 0,
    };
    let igpu = PciAddress {
        bus: 0,
        device: 2,
        function: 0,
    };
    let channels = [
        Channel::coretemp(0, Some(55.0)),
        Channel::package_power(0, Some(42.5)),
        Channel::tctl(Some(72.0)),
        Channel::tdie(Some(52.0)),
        Channel::gpu_temperature(dgpu, " NVIDIA GeForce RTX 4080 ", Some(613)),
        Channel::gpu_fan(dgpu, "NVIDIA GeForce RTX 4080", Some(0)),
        // Driver reports no temperature yet.
        Channel::gpu_temperature(igpu, "", Some(0)),
        Channel::drive_temperature(0, true, "Samsung SSD 990 PRO", 0, Some(38)),
        Channel::drive_temperature(0, true, "Samsung SSD 990 PRO", 2, Some(45)),
        Channel::drive_temperature(1, false, " ST4000DM004 ", 0, Some(33)),
        Channel::drive_temperature(2, false, "", 0, None),
        Channel::thermal_zone(1, r"\_TZ.TZ00", Some(301.15)),
        // An unused zone reads absolute zero.
        Channel::thermal_zone(2, r"\_TZ.TZ01", Some(0.0)),
    ];
    assert_eq!(
        summary(&channels),
        [
            ("coretemp-pawnio-0/temp1_input", "Package id 0", value(55.0)),
            ("rapl-pawnio-0/power1_input", "Package", value(42.5)),
            ("k10temp-pawnio-0/temp1_input", "Tctl", value(72.0)),
            ("k10temp-pawnio-0/temp2_input", "Tdie", value(52.0)),
            (
                "d3dkmt-pci-0100/temp1_input",
                "NVIDIA GeForce RTX 4080",
                value(61.3),
            ),
            (
                "d3dkmt-pci-0100/fan1_input",
                "NVIDIA GeForce RTX 4080",
                value(0.0)
            ),
            ("d3dkmt-pci-0010/temp1_input", "GPU", None),
            ("nvme-disk-0/temp1_input", "Composite", value(38.0)),
            ("nvme-disk-0/temp3_input", "Sensor 2", value(45.0)),
            ("drivetemp-disk-1/temp1_input", "ST4000DM004", value(33.0)),
            ("drivetemp-disk-2/temp1_input", "Temperature", None),
            ("acpitz-acpi-0/temp1_input", r"\_TZ.TZ00", value(28.0)),
            ("acpitz-acpi-0/temp2_input", r"\_TZ.TZ01", None),
        ]
        .map(|(id, label, value)| (
            id.to_owned(),
            label.to_owned(),
            value
        ))
    );
    let quantities: Vec<Quantity> =
        readings(&channels).iter().map(|r| r.quantity).collect();
    assert_eq!(
        &quantities[..3],
        [
            Quantity::Temperature,
            Quantity::Power,
            Quantity::Temperature,
        ]
    );
    assert_eq!(quantities[5], Quantity::Rpm);
}

#[test]
fn sample_gives_only_the_requested_ids() {
    let channels = [
        Channel::coretemp(0, Some(55.0)),
        Channel::coretemp(1, Some(57.0)),
        Channel::package_power(0, None),
        // A runaway value is unavailable, not passed on.
        Channel::package_power(1, Some(1.0e9)),
    ];
    let ids = BTreeSet::from([
        id("coretemp-pawnio-1/temp1_input"),
        id("rapl-pawnio-0/power1_input"),
        id("rapl-pawnio-1/power1_input"),
        id("nvme-disk-0/temp1_input"),
    ]);
    let values = sample(&channels, &ids);
    assert_eq!(
        values.into_iter().collect::<Vec<_>>(),
        [
            (id("coretemp-pawnio-1/temp1_input"), value(57.0)),
            (id("rapl-pawnio-0/power1_input"), None),
            (id("rapl-pawnio-1/power1_input"), None),
        ]
    );
    // The same id twice is ambiguous.
    let twice = [
        Channel::tctl(Some(50.0)),
        Channel::tctl(Some(51.0)),
    ];
    let ids = BTreeSet::from([id("k10temp-pawnio-0/temp1_input")]);
    assert_eq!(
        sample(&twice, &ids).into_iter().collect::<Vec<_>>(),
        [(id("k10temp-pawnio-0/temp1_input"), None)]
    );
}

#[test]
fn presets_find_windows_readings() {
    let sensor = |text: &str| Ok(Input::Sensor(id(text)));
    let dgpu = PciAddress {
        bus: 3,
        device: 0,
        function: 0,
    };
    let intel = readings(&[
        // Listed without a value when this process may not open PawnIO: the
        // preset is still found, and the service reads it.
        Channel::coretemp(0, None),
        Channel::thermal_zone(1, r"\_TZ.CPUZ", Some(330.0)),
        Channel::gpu_temperature(dgpu, "AMD Radeon RX 7900 XTX", Some(480)),
        Channel::drive_temperature(0, true, "WD_BLACK SN850X", 0, Some(40)),
        Channel::drive_temperature(0, true, "WD_BLACK SN850X", 1, Some(50)),
    ]);
    assert_eq!(
        Preset::CpuTemp.detect_sensor(&intel, false),
        sensor("coretemp-pawnio-0/temp1_input")
    );
    // The WDDM driver's reading goes before running nvidia-smi.
    assert_eq!(
        Preset::GpuTemp.detect_sensor(&intel, true),
        sensor("d3dkmt-pci-0300/temp1_input")
    );
    assert_eq!(
        Preset::DriveTemp.detect_sensor(&intel, false),
        sensor("nvme-disk-0/temp1_input")
    );
    let zen1 = readings(&[
        Channel::tctl(Some(72.0)),
        Channel::tdie(Some(52.0)),
    ]);
    assert_eq!(
        Preset::CpuTemp.detect_sensor(&zen1, false),
        sensor("k10temp-pawnio-0/temp2_input")
    );
    let sata = readings(&[
        Channel::drive_temperature(1, false, "ST4000DM004", 0, Some(33)),
    ]);
    assert_eq!(
        Preset::DriveTemp.detect_sensor(&sata, false),
        sensor("drivetemp-disk-1/temp1_input")
    );
    // ACPI zones alone are not taken for the CPU.
    let zones =
        readings(&[Channel::thermal_zone(1, r"\_TZ.CPUZ", Some(330.0))]);
    assert!(Preset::CpuTemp.detect_sensor(&zones, false).is_err());
}
