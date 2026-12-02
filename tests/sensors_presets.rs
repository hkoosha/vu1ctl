use std::collections::{
    BTreeMap,
    BTreeSet,
};
use std::num::NonZeroU32;
use std::sync::{
    Arc,
    Mutex,
};
use std::time::Duration;

use clap::ValueEnum;
use vu1ctl::os::{
    CpuStats,
    NetStats,
};
use vu1ctl::sensors::binding::{
    Backlight,
    ScaleSetting,
    SensorValue,
};
use vu1ctl::sensors::config::Config;
use vu1ctl::sensors::cpu::{
    CpuTimes,
    Load,
};
use vu1ctl::sensors::face::Template;
use vu1ctl::sensors::input::Input;
use vu1ctl::sensors::network::{
    Counters,
    Direction,
    Interface,
    Network,
    default_interface,
};
use vu1ctl::sensors::preset::{
    Needs,
    Preset,
};
use vu1ctl::sensors::reading::{
    Quantity,
    Reading,
};

/// Scripted network counters: `/proc/net/route` text for the default route,
/// and byte counts the test changes between reads.
#[derive(Clone, Debug, Default)]
struct FakeNet {
    routes: String,
    bytes: Arc<Mutex<BTreeMap<String, (u64, u64)>>>,
}
impl FakeNet {
    fn set(
        &self,
        interface: &str,
        received: u64,
        transmitted: u64,
    ) {
        self.bytes
            .lock()
            .unwrap()
            .insert(interface.to_owned(), (received, transmitted));
    }
}
impl NetStats for FakeNet {
    fn counters(
        &self,
        interface: &Interface,
    ) -> Result<(u64, u64), String> {
        let name = interface.as_str();
        self.bytes
            .lock()
            .unwrap()
            .get(name)
            .copied()
            .ok_or_else(|| format!("{name}: no such interface"))
    }
    fn all_counters(&self) -> Result<BTreeMap<Interface, (u64, u64)>, String> {
        Ok(self
            .bytes
            .lock()
            .unwrap()
            .iter()
            .map(|(name, counts)| {
                (Interface::try_from_str(name).unwrap(), *counts)
            })
            .collect())
    }
    fn default_route(&self) -> Result<Interface, String> {
        default_interface(&self.routes)
    }
}

/// Scripted CPU times the test changes between reads.
#[derive(Clone, Debug)]
struct FakeCpu(Arc<Mutex<CpuTimes>>);
impl FakeCpu {
    fn set(
        &self,
        busy: u64,
        total: u64,
    ) {
        *self.0.lock().unwrap() = CpuTimes { busy, total };
    }
}
impl CpuStats for FakeCpu {
    fn times(&mut self) -> Result<CpuTimes, String> {
        Ok(*self.0.lock().unwrap())
    }
    fn count(&self) -> Result<NonZeroU32, String> {
        Ok(NonZeroU32::new(4).unwrap())
    }
}

const UID: &str = "000102030405060708090a0b";

fn reading(
    id: &str,
    label: &str,
    value: f64,
) -> Reading {
    let quantity = if id.contains("/fan") {
        Quantity::Rpm
    }
    else {
        Quantity::Temperature
    };
    Reading {
        id: id.parse().unwrap(),
        label: label.to_owned(),
        value: Some(SensorValue::try_make(value).unwrap()),
        unit: quantity.unit(),
        quantity,
        measurement: true,
    }
}
fn sensor(id: &str) -> Input {
    Input::Sensor(id.parse().unwrap())
}
fn dial(body: &str) -> Config {
    Config::parse(&format!("version = 1\n[[dial]]\nuid = \"{UID}\"\n{body}"))
        .unwrap()
}

#[test]
fn cpu_temperature_is_found_on_amd_intel_and_arm() {
    let board = reading("nct6687-isa-0a20/temp1_input", "CPU", 53.0);
    let zen = [
        reading("k10temp-pci-00c3/temp1_input", "Tctl", 52.9),
        reading("k10temp-pci-00c3/temp3_input", "Tccd1", 33.1),
        board.clone(),
    ];
    assert_eq!(
        Preset::CpuTemp.detect_sensor(&zen, false),
        Ok(sensor("k10temp-pci-00c3/temp1_input"))
    );
    // Zen 1 reports Tctl with an offset next to the true Tdie.
    let zen1 = [
        reading("k10temp-pci-00c3/temp1_input", "Tctl", 72.0),
        reading("k10temp-pci-00c3/temp2_input", "Tdie", 52.0),
    ];
    assert_eq!(
        Preset::CpuTemp.detect_sensor(&zen1, false),
        Ok(sensor("k10temp-pci-00c3/temp2_input"))
    );
    let intel = [
        reading("coretemp-isa-0000/temp2_input", "Core 0", 40.0),
        reading("coretemp-isa-0000/temp1_input", "Package id 0", 45.0),
        board.clone(),
    ];
    assert_eq!(
        Preset::CpuTemp.detect_sensor(&intel, false),
        Ok(sensor("coretemp-isa-0000/temp1_input"))
    );
    let pi = [reading("cpu_thermal-virtual-0/temp1_input", "temp1", 48.0)];
    assert_eq!(
        Preset::CpuTemp.detect_sensor(&pi, false),
        Ok(sensor("cpu_thermal-virtual-0/temp1_input"))
    );
    // Two sockets: the user picks.
    let dual = [
        reading("coretemp-isa-0000/temp1_input", "Package id 0", 45.0),
        reading("coretemp-isa-0001/temp1_input", "Package id 1", 47.0),
    ];
    let error = Preset::CpuTemp.detect_sensor(&dual, false).unwrap_err();
    assert!(
        error.contains("coretemp-isa-0000/temp1_input")
            && error.contains("coretemp-isa-0001/temp1_input")
            && error.contains("set `sensor`"),
        "{error}"
    );
    // A motherboard's own "CPU" reading is not the CPU's sensor.
    let error = Preset::CpuTemp.detect_sensor(&[board], false).unwrap_err();
    assert!(
        error.starts_with("no CPU temperature sensor found"),
        "{error}"
    );
}

#[test]
fn gpu_temperature_prefers_the_discrete_card() {
    let apu = reading("amdgpu-pci-7400/temp1_input", "edge", 40.0);
    let radeon = [
        apu.clone(),
        reading("amdgpu-pci-0300/temp1_input", "edge", 50.0),
        reading("amdgpu-pci-0300/temp2_input", "junction", 55.0),
    ];
    assert_eq!(
        Preset::GpuTemp.detect_sensor(&radeon, true),
        Ok(sensor("amdgpu-pci-0300/temp1_input"))
    );
    // NVIDIA's driver has no hwmon chip; nvidia-smi beats the integrated GPU.
    let nvidia = Preset::GpuTemp
        .detect_sensor(std::slice::from_ref(&apu), true)
        .unwrap();
    assert!(
        nvidia
            .to_string()
            .starts_with("command `nvidia-smi --query-gpu=temperature.gpu"),
        "{nvidia}"
    );
    assert_eq!(
        Preset::GpuTemp.detect_sensor(&[apu], false),
        Ok(sensor("amdgpu-pci-7400/temp1_input"))
    );
}

#[test]
fn water_cooling_and_drives_are_found_by_label_or_driver() {
    let loop_ = [
        reading("d5next-hid-3-5/temp1_input", "Coolant temp", 31.0),
        reading("d5next-hid-3-5/fan1_input", "Pump speed", 2800.0),
        reading("highflownext-hid-3-6/fan1_input", "Flow [dL/h]", 1200.0),
        reading("nct6687-isa-0a20/fan1_input", "CPU Fan", 900.0),
    ];
    assert_eq!(
        Preset::CoolantTemp.detect_sensor(&loop_, false),
        Ok(sensor("d5next-hid-3-5/temp1_input"))
    );
    assert_eq!(
        Preset::PumpSpeed.detect_sensor(&loop_, false),
        Ok(sensor("d5next-hid-3-5/fan1_input"))
    );
    assert_eq!(
        Preset::CoolantFlow.detect_sensor(&loop_, false),
        Ok(sensor("highflownext-hid-3-6/fan1_input"))
    );
    // Of two pump headers, the one turning; with both turning, the user picks.
    let headers = [
        reading("nct6687-isa-0a20/fan2_input", "Pump Fan", 0.0),
        reading("nct6687-isa-0a20/fan9_input", "Pump Fan #2", 3314.0),
    ];
    assert_eq!(
        Preset::PumpSpeed.detect_sensor(&headers, false),
        Ok(sensor("nct6687-isa-0a20/fan9_input"))
    );
    let both = [
        reading("nct6687-isa-0a20/fan2_input", "Pump Fan", 2000.0),
        reading("nct6687-isa-0a20/fan9_input", "Pump Fan #2", 3314.0),
    ];
    assert!(Preset::PumpSpeed.detect_sensor(&both, false).is_err());
    let drive = [
        reading("nvme-pci-0200/temp1_input", "Composite", 38.0),
        reading("nvme-pci-0200/temp2_input", "Sensor 1", 37.0),
    ];
    assert_eq!(
        Preset::DriveTemp.detect_sensor(&drive, false),
        Ok(sensor("nvme-pci-0200/temp1_input"))
    );
    let error = Preset::FanSpeed.detect_sensor(&loop_, false).unwrap_err();
    assert!(error.contains("set `sensor`"), "{error}");
}

#[test]
fn the_default_route_names_the_interface() {
    let header = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n";
    let routes = format!(
        "{header}wlan0\t00000000\t0100A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0\neth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\neth0\t0000A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n"
    );
    assert_eq!(default_interface(&routes).unwrap().as_str(), "eth0");
    let stats = FakeNet {
        routes: routes.clone(),
        ..FakeNet::default()
    };
    assert_eq!(
        Preset::NetOut.detect_interface(&stats),
        Ok(Input::Network(Network {
            interface: Interface::try_from_str("eth0").unwrap(),
            direction: Direction::Transmit,
            sum: true,
        }))
    );
    let tie = format!(
        "{header}wlan0\t00000000\t0100A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\neth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n"
    );
    let error = default_interface(&tie).unwrap_err();
    assert!(error.contains("eth0, wlan0"), "{error}");
    // A route that is down does not count.
    let down = format!(
        "{header}eth0\t00000000\t0101A8C0\t0002\t0\t0\t100\t00000000\t0\t0\t0\n"
    );
    assert!(default_interface(&down).is_err());
}

#[test]
fn counters_give_megabits_per_second_between_reads() {
    let stats = FakeNet::default();
    stats.set("wlan0", 0, 1000);
    let out = Network {
        interface: Interface::try_from_str("wlan0").unwrap(),
        direction: Direction::Transmit,
        sum: true,
    };
    let missing = Network {
        interface: Interface::try_from_str("eth9").unwrap(),
        direction: Direction::Receive,
        sum: true,
    };
    let mut counters = Counters::new(Box::new(stats.clone()));
    // The first read waits for a second one, so it already has a rate.
    let rates = counters.rates(&BTreeSet::from([
        &out,
        &missing,
    ]));
    assert_eq!(rates[&out], Ok(SensorValue::try_make(0.0).unwrap()));
    assert!(rates[&missing].as_ref().unwrap_err().contains("eth9"));

    stats.set("wlan0", 0, 1001000);
    std::thread::sleep(Duration::from_millis(100));
    let rate = counters.rates(&BTreeSet::from([&out]))[&out]
        .as_ref()
        .unwrap()
        .raw();
    // 8 Mbit over at least 0.1 s.
    assert!(rate > 1.0 && rate <= 80.0, "{rate}");

    stats.set("wlan0", 0, 5);
    let restarted = counters.rates(&BTreeSet::from([&out]));
    assert!(restarted[&out].as_ref().unwrap_err().contains("restarted"));
}

#[test]
fn interface_patterns_add_up_what_they_match() {
    let stats = FakeNet::default();
    stats.set("enp3s0", 1_000_000, 0);
    stats.set("enp4s0", 2_000_000, 0);
    stats.set("wlan0", 9_000_000, 0);
    let pattern = |sum| Network {
        interface: Interface::try_from_str("enp*").unwrap(),
        direction: Direction::Receive,
        sum,
    };
    let (summed, single) = (pattern(true), pattern(false));
    let mut counters = Counters::new(Box::new(stats.clone()));
    let first = counters.rates(&BTreeSet::from([
        &summed,
        &single,
    ]));
    assert_eq!(first[&summed], Ok(SensorValue::try_make(0.0).unwrap()));
    // Without summing, more than one match is refused, naming them.
    let refused = first[&single].as_ref().unwrap_err();
    assert!(
        refused.contains("enp3s0, enp4s0")
            && refused.contains("sum_interfaces"),
        "{refused}"
    );
    // Both grow; an interface that appears only counts from its next read.
    stats.set("enp3s0", 2_000_000, 0);
    stats.set("enp4s0", 3_000_000, 0);
    stats.set("enp5s0", 50_000_000, 0);
    std::thread::sleep(Duration::from_millis(100));
    let rate = counters.rates(&BTreeSet::from([&summed]))[&summed]
        .as_ref()
        .unwrap()
        .raw();
    // 16 Mbit over at least 0.1 s, nothing of wlan0 or enp5s0's first count.
    assert!(rate > 1.0 && rate <= 160.0, "{rate}");
    let none = Network {
        interface: Interface::try_from_str("eth*").unwrap(),
        direction: Direction::Receive,
        sum: true,
    };
    let error = counters.rates(&BTreeSet::from([&none]))[&none].clone();
    assert!(
        error
            .unwrap_err()
            .contains("no network interface matches eth*")
    );
}

#[test]
fn cpu_load_is_the_busy_share_of_cpu_time_between_reads() {
    let stats = FakeCpu(Arc::new(Mutex::new(CpuTimes {
        busy: 100,
        total: 1000,
    })));
    let mut load = Load::new(Box::new(stats.clone()));
    assert_eq!(
        load.cpus().unwrap().to_string(),
        "utilisation of all 4 logical CPUs"
    );
    let percent = |load: &mut Load| load.percent().map(|value| value.raw());
    // The first read waits for a second one, here without any CPU time passing.
    assert!(
        percent(&mut load)
            .unwrap_err()
            .contains("no CPU time passed")
    );
    stats.set(400, 1400);
    assert_eq!(percent(&mut load), Ok(75.0));
    // No time passed yet: the last value stands.
    assert_eq!(percent(&mut load), Ok(75.0));
    stats.set(410, 1300);
    assert!(percent(&mut load).unwrap_err().contains("went back"));
    stats.set(420, 1400);
    assert_eq!(percent(&mut load), Ok(10.0));
}

#[test]
fn a_preset_dial_takes_the_preset_settings_and_writes_only_its_own() {
    let config = dial("preset = \"cpu-temp\"\n");
    let binding = &config.dials[0];
    assert_eq!(binding.preset, Some(Preset::CpuTemp));
    assert_eq!(
        binding.input,
        Some((
            Input::Detected(Preset::CpuTemp),
            ScaleSetting::Fixed(Preset::CpuTemp.scale())
        ))
    );
    assert_eq!(
        binding.backlight,
        Backlight::Inherit,
        "presets set no backlight"
    );
    let face = binding.face.as_ref().unwrap();
    assert_eq!(
        (face.template(), &**face.title(), &**face.unit()),
        (Template::Blank, "CPU TEMP", "°C")
    );
    let text = config.to_toml().unwrap();
    assert!(
        text.ends_with(&format!(
            "[[dial]]\nuid = \"{UID}\"\npreset = \"cpu-temp\"\n"
        )),
        "{text}"
    );

    // Overrides replace single values and are all that is written.
    let config = dial(
        "preset = \"cpu-temp\"\nsensor = \"zenpower-pci-00c3/temp1_input\"\nmax = 100.0\nbacklight = \"none\"\nface = { title = \"RYZEN\" }\n",
    );
    let binding = &config.dials[0];
    let (input, setting) = binding.input.clone().unwrap();
    assert_eq!(input, sensor("zenpower-pci-00c3/temp1_input"));
    let ScaleSetting::Fixed(scale) = setting
    else {
        panic!("a preset dial has a fixed range")
    };
    assert_eq!((scale.min().raw(), scale.max().raw()), (30.0, 100.0));
    assert_eq!(binding.backlight, Backlight::None);
    let face = binding.face.as_ref().unwrap();
    assert_eq!(
        (face.template(), &**face.title()),
        (Template::Blank, "RYZEN")
    );
    let text = config.to_toml().unwrap();
    for line in [
        "sensor = \"zenpower-pci-00c3/temp1_input\"",
        "max = 100.0",
        "backlight = \"none\"",
        "title = \"RYZEN\"",
    ] {
        assert!(text.contains(line), "{line} missing from {text}");
    }
    assert!(
        !text.contains("min =") && !text.contains("template"),
        "{text}"
    );

    let bare =
        dial("preset = \"net-out\"\ninterface = \"wlan0\"\nface = \"none\"\n");
    assert_eq!(
        bare.dials[0].input.as_ref().unwrap().0,
        Input::Network(Network {
            interface: Interface::try_from_str("wlan0").unwrap(),
            direction: Direction::Transmit,
            sum: true,
        })
    );
    assert_eq!(bare.dials[0].face, None);
    let text = bare.to_toml().unwrap();
    assert!(
        text.contains("interface = \"wlan0\"")
            && text.contains("face = \"none\""),
        "{text}"
    );
}

#[test]
fn every_preset_builds_and_round_trips() {
    for preset in Preset::value_variants() {
        let body = match preset.needs() {
            Needs::Nothing => format!(
                "preset = \"{}\"\nsensor = \"nct6687-isa-0a20/fan1_input\"\n",
                preset.name()
            ),
            _ => format!("preset = \"{}\"\n", preset.name()),
        };
        let config = dial(&body);
        assert_eq!(Config::parse(&config.to_toml().unwrap()).unwrap(), config);
    }
}

#[test]
fn preset_dials_reject_what_does_not_fit() {
    let error = |body: &str| {
        Config::parse(&format!(
            "version = 1\n[[dial]]\nuid = \"{UID}\"\n{body}"
        ))
        .unwrap_err()
        .message
    };
    assert!(
        error("preset = \"fan-speed\"\n")
            .contains("cannot tell which fan speed sensor"),
    );
    assert!(
        error("preset = \"cpu-temp\"\ninterface = \"eth0\"\n")
            .contains("interface needs preset net-in or net-out")
    );
    assert!(
        error("interface = \"eth0\"\n")
            .contains("interface needs preset net-in or net-out")
    );
    assert!(
        error("preset = \"net-in\"\ninterface = \"eth0\"\nsensor = \"k10temp-pci-00c3/temp1_input\"\n")
            .contains("interface cannot be combined")
    );
    assert!(
        error("preset = \"cpu-temp\"\nvalue = 5\n")
            .contains("value cannot be combined with a preset")
    );
    assert!(
        error("preset = \"net-in\"\ninterface = \"a\\tb\"\n")
            .contains("interface"),
        "no host takes a control character in an interface name"
    );
    assert!(error("preset = \"cpu-temp\"\nmin = 90.0\n").contains("differ"));
    assert!(error("preset = \"cpu-temp\"\nface = \"off\"\n").contains("none"));
}
