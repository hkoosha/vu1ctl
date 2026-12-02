//! Presets: ready-made dial settings for common PC sensors. A preset gives a
//! dial its input (found on this machine where that can be done reliably), its
//! range, its face, its auto-range start margin and ceiling, and for some
//! inputs auto-range itself; the backlight is left to `default_backlight`. The
//! dial's own keys in `vu1.toml` override any of them.
use std::collections::BTreeSet;

use serde::{
    Deserialize,
    Serialize,
};

use super::binding::{
    Scale,
    SensorValue,
    sensor_value,
};
use super::face::{
    FaceText,
    Template,
};
use super::input::{
    External,
    Input,
};
use super::network::{
    Direction,
    Network,
};
use super::range::{
    AutoRange,
    Span,
    WindowMillis,
    span,
    window_millis,
};
use super::reading::{
    Quantity,
    Reading,
};
use crate::os::NetStats;

#[derive(
    clap::ValueEnum,
    Serialize,
    Deserialize,
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
)]
#[serde(rename_all = "kebab-case")]
pub enum Preset {
    /// CPU package temperature: k10temp, zenpower, coretemp (Linux, or Windows through PawnIO), cpu_thermal, soc_thermal; LibreHardwareMonitor CPU Package or Core (Tctl/Tdie); SMC CPU proximity/die keys
    CpuTemp,
    /// CPU utilisation in percent, of all logical CPUs together: /proc/stat, Mach host statistics or GetSystemTimes
    CpuLoad,
    /// GPU temperature: amdgpu, nouveau, radeon, xe, the WDDM driver's own (Windows), LibreHardwareMonitor GPU Core, or nvidia-smi for NVIDIA's driver
    GpuTemp,
    /// Water-cooling coolant temperature: a temperature labelled coolant, liquid or water
    CoolantTemp,
    /// Water-cooling flow: a fan-type reading labelled flow (aquacomputer: dL/h)
    CoolantFlow,
    /// Water-cooling pump speed: a fan-type reading labelled pump
    PumpSpeed,
    /// A fan's speed; needs `sensor`
    FanSpeed,
    /// Drive temperature: NVMe Composite or drivetemp (Linux or Windows), or a LibreHardwareMonitor drive temperature
    DriveTemp,
    /// Any temperature; needs `sensor`
    Temperature,
    /// Received network throughput in Mbit/s; the interface of the default route unless `interface` is set
    NetIn,
    /// Transmitted network throughput in Mbit/s; the interface of the default route unless `interface` is set
    NetOut,
}

/// What a preset needs to find its input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Needs {
    /// The sensor source's readings.
    Readings,
    /// The routing table.
    Routes,
    /// The CPU time counters.
    Cpu,
    /// Nothing can find it: the dial must name its input.
    Nothing,
}

/// One step of a search: readings it accepts, or NVIDIA's `nvidia-smi`. The
/// first step that finds anything decides.
enum Tier {
    /// Accepts a reading, given all readings (to look at the reading's chip).
    Sensor(fn(&Reading, &[Reading]) -> bool),
    /// Accepts the `smc` reading of this SMC key.
    Smc(&'static str),
    NvidiaSmi,
}
impl Tier {
    fn accepts(
        &self,
        reading: &Reading,
        all: &[Reading],
    ) -> bool {
        match self {
            Self::Sensor(test) => test(reading, all),
            Self::Smc(key) => smc_key(reading) == Some(*key),
            Self::NvidiaSmi => false,
        }
    }
}

/// The chip's driver: its name up to the bus part, e.g. `k10temp`.
fn driver(reading: &Reading) -> &str {
    reading.id.chip().split('-').next().unwrap_or_default()
}
fn subfeature(reading: &Reading) -> &str {
    reading.id.subfeature().as_str()
}
fn labelled(
    reading: &Reading,
    label: &str,
) -> bool {
    reading.label.eq_ignore_ascii_case(label)
}
fn label_has(
    reading: &Reading,
    words: &[&str],
) -> bool {
    let label = reading.label.to_ascii_lowercase();
    words.iter().any(|word| label.contains(word))
}
/// For a LibreHardwareMonitor chip (`lhm-<hardware>-…`), whether its hardware
/// kind is one of `kinds`, e.g. `amdcpu` of `lhm-amdcpu-0`.
fn lhm(
    reading: &Reading,
    kinds: &[&str],
) -> bool {
    let mut parts = reading.id.chip().split('-');
    parts.next() == Some("lhm")
        && parts.next().is_some_and(|kind| kinds.contains(&kind))
}
/// The key of an `smc` reading: its label up to the description.
fn smc_key(reading: &Reading) -> Option<&str> {
    (reading.id.chip().as_str() == "smc")
        .then(|| reading.label.split(' ').next().unwrap_or_default())
}

const CPU_TEMP: &[Tier] = &[
    // Tdie first: Tctl carries an offset on some Zen 1 parts.
    Tier::Sensor(|r, _| driver(r) == "k10temp" && labelled(r, "Tdie")),
    Tier::Sensor(|r, _| driver(r) == "k10temp" && labelled(r, "Tctl")),
    Tier::Sensor(|r, _| driver(r) == "zenpower" && labelled(r, "Tdie")),
    Tier::Sensor(|r, _| driver(r) == "zenpower" && labelled(r, "Tctl")),
    Tier::Sensor(|r, _| {
        driver(r) == "coretemp" && r.label.starts_with("Package id")
    }),
    Tier::Sensor(|r, _| {
        driver(r) == "coretemp" && r.label.starts_with("Physical id")
    }),
    Tier::Sensor(|r, _| driver(r) == "cpu_thermal"),
    Tier::Sensor(|r, _| driver(r) == "soc_thermal"),
    Tier::Sensor(|r, _| {
        lhm(
            r,
            &[
                "amdcpu",
                "intelcpu",
            ],
        ) && labelled(r, "CPU Package")
    }),
    Tier::Sensor(|r, _| lhm(r, &["amdcpu"]) && labelled(r, "Core (Tctl/Tdie)")),
    // Intel Macs: CPU proximity, else die.
    Tier::Smc("TC0P"),
    Tier::Smc("TC0D"),
    // Apple Silicon: one performance core's die, in the order the chip
    // generations name them (M1/M2 `Tp…`, M3 `Tf…`).
    Tier::Smc("Tp01"),
    Tier::Smc("Tp05"),
    Tier::Smc("Tp09"),
    Tier::Smc("Tp0D"),
    Tier::Smc("Tp0T"),
    Tier::Smc("Tp0H"),
    Tier::Smc("Tp0L"),
    Tier::Smc("Tp0P"),
    Tier::Smc("Tp0X"),
    Tier::Smc("Tp0b"),
    Tier::Smc("Tp1h"),
    Tier::Smc("Tp1t"),
    Tier::Smc("Tf04"),
    Tier::Smc("Tf09"),
    Tier::Smc("Tf0A"),
    Tier::Smc("Tf0B"),
    Tier::Smc("Tf0D"),
    Tier::Smc("Tf0E"),
];
const GPU_TEMP: &[Tier] = &[
    // A discrete Radeon reports a junction temperature; an APU's graphics does not.
    Tier::Sensor(|r, all| {
        driver(r) == "amdgpu"
            && labelled(r, "edge")
            && all.iter().any(|other| {
                other.id.chip() == r.id.chip() && labelled(other, "junction")
            })
    }),
    Tier::Sensor(|r, _| {
        driver(r) == "nouveau" && subfeature(r) == "temp1_input"
    }),
    Tier::Sensor(|r, _| {
        r.id.chip().starts_with("lhm-gpu-nvidia-") && labelled(r, "GPU Core")
    }),
    // Windows: what the WDDM driver reports, whatever the vendor.
    Tier::Sensor(|r, _| driver(r) == "d3dkmt"),
    // NVIDIA's driver has no hwmon chip; it goes before integrated graphics.
    Tier::NvidiaSmi,
    Tier::Sensor(|r, _| {
        driver(r) == "radeon" && subfeature(r) == "temp1_input"
    }),
    Tier::Sensor(|r, _| driver(r) == "amdgpu" && labelled(r, "edge")),
    Tier::Sensor(|r, _| driver(r) == "xe" && labelled(r, "pkg")),
    Tier::Sensor(|r, _| lhm(r, &["gpu"]) && labelled(r, "GPU Core")),
];
const COOLANT_TEMP: &[Tier] = &[
    Tier::Sensor(|r, _| {
        label_has(
            r,
            &[
                "coolant",
                "liquid",
                "water",
            ],
        )
    }),
];
const COOLANT_FLOW: &[Tier] = &[Tier::Sensor(|r, _| label_has(r, &["flow"]))];
const PUMP_SPEED: &[Tier] = &[Tier::Sensor(|r, _| label_has(r, &["pump"]))];
const DRIVE_TEMP: &[Tier] = &[
    Tier::Sensor(|r, all| {
        (driver(r) == "nvme" && labelled(r, "Composite"))
            || (driver(r) == "drivetemp" && subfeature(r) == "temp1_input")
            || (lhm(r, &["nvme"])
                && (labelled(r, "Composite Temperature")
                    || (labelled(r, "Temperature")
                        && !all.iter().any(|other| {
                            other.id.chip() == r.id.chip()
                                && labelled(other, "Composite Temperature")
                        }))))
            || (lhm(
                r,
                &[
                    "hdd",
                    "ssd",
                ],
            ) && labelled(r, "Temperature"))
    }),
];

/// `nvidia-smi` printing the first GPU's temperature as a bare number.
fn nvidia_smi_temperature() -> Input {
    Input::External(
        External::command(
            [
                "nvidia-smi",
                "--query-gpu=temperature.gpu",
                "--format=csv,noheader,nounits",
                "--id=0",
            ]
            .map(str::to_owned)
            .to_vec(),
            None,
        )
        .expect("the command names a program"),
    )
}

impl Preset {
    pub fn name(self) -> &'static str {
        match self {
            Self::CpuTemp => "cpu-temp",
            Self::CpuLoad => "cpu-load",
            Self::GpuTemp => "gpu-temp",
            Self::CoolantTemp => "coolant-temp",
            Self::CoolantFlow => "coolant-flow",
            Self::PumpSpeed => "pump-speed",
            Self::FanSpeed => "fan-speed",
            Self::DriveTemp => "drive-temp",
            Self::Temperature => "temperature",
            Self::NetIn => "net-in",
            Self::NetOut => "net-out",
        }
    }
    /// What the preset reads, for messages.
    pub fn what(self) -> &'static str {
        match self {
            Self::CpuTemp => "CPU temperature sensor",
            Self::CpuLoad => "CPU utilisation",
            Self::GpuTemp => "GPU temperature sensor",
            Self::CoolantTemp => "coolant temperature sensor",
            Self::CoolantFlow => "coolant flow sensor",
            Self::PumpSpeed => "pump speed sensor",
            Self::FanSpeed => "fan speed sensor",
            Self::DriveTemp => "drive temperature sensor",
            Self::Temperature => "temperature sensor",
            Self::NetIn => "network interface (receive)",
            Self::NetOut => "network interface (transmit)",
        }
    }
    pub fn needs(self) -> Needs {
        match self {
            Self::FanSpeed | Self::Temperature => Needs::Nothing,
            Self::NetIn | Self::NetOut => Needs::Routes,
            Self::CpuLoad => Needs::Cpu,
            _ => Needs::Readings,
        }
    }
    /// The traffic a network preset measures.
    pub fn direction(self) -> Option<Direction> {
        match self {
            Self::NetIn => Some(Direction::Receive),
            Self::NetOut => Some(Direction::Transmit),
            _ => None,
        }
    }
    /// The input of a dial that names none: found when first read, or none when
    /// it cannot be found and the dial must name it.
    pub fn input(self) -> Option<Input> {
        (self.needs() != Needs::Nothing).then_some(Input::Detected(self))
    }
    /// Why the input was not found, or cannot be.
    pub fn missing(self) -> String {
        let key = if self.direction().is_some() {
            "interface"
        }
        else {
            "sensor"
        };
        let looked = match self {
            Self::CpuTemp => {
                "looked for k10temp and zenpower Tdie/Tctl, coretemp package (on Windows through PawnIO), cpu_thermal and soc_thermal temperatures, LibreHardwareMonitor CPU Package and Core (Tctl/Tdie), and SMC CPU proximity/die keys"
            }
            Self::GpuTemp => {
                "looked for amdgpu, nouveau, radeon and xe temperatures, Windows WDDM (D3DKMT) GPU temperatures, LibreHardwareMonitor GPU Core and for nvidia-smi on PATH"
            }
            Self::CoolantTemp => {
                "looked for temperatures labelled coolant, liquid or water"
            }
            Self::CoolantFlow => "looked for fan-type readings labelled flow",
            Self::PumpSpeed => "looked for fan-type readings labelled pump",
            Self::DriveTemp => {
                "looked for NVMe Composite and drivetemp temperatures and LibreHardwareMonitor drive temperatures"
            }
            Self::FanSpeed | Self::Temperature => {
                return format!(
                    "preset {} cannot tell which {} to read; set `sensor`",
                    self.name(),
                    self.what()
                );
            }
            Self::CpuLoad => {
                return "the CPU time counters could not be read".into();
            }
            Self::NetIn | Self::NetOut => "looked for the IPv4 default route",
        };
        format!("no {} found ({looked}); set `{key}`", self.what())
    }
    fn quantity(self) -> Quantity {
        match self {
            Self::CoolantFlow | Self::PumpSpeed | Self::FanSpeed => {
                Quantity::Rpm
            }
            _ => Quantity::Temperature,
        }
    }
    fn tiers(self) -> &'static [Tier] {
        match self {
            Self::CpuTemp => CPU_TEMP,
            Self::GpuTemp => GPU_TEMP,
            Self::CoolantTemp => COOLANT_TEMP,
            Self::CoolantFlow => COOLANT_FLOW,
            Self::PumpSpeed => PUMP_SPEED,
            Self::DriveTemp => DRIVE_TEMP,
            Self::FanSpeed
            | Self::Temperature
            | Self::NetIn
            | Self::NetOut
            | Self::CpuLoad => &[],
        }
    }
    /// Whether detection may pick a command (`nvidia-smi`) as the input.
    pub fn may_run_command(self) -> bool {
        self.tiers()
            .iter()
            .any(|tier| matches!(tier, Tier::NvidiaSmi))
    }
    /// The sensor among `readings` the preset reads: the first search step that
    /// accepts any measurement decides, and must accept exactly one sensor. Of
    /// several fan-type sensors, the only one turning wins: an unconnected
    /// header reads 0 RPM. `nvidia_smi` tells whether `nvidia-smi` is on PATH.
    pub fn detect_sensor(
        self,
        readings: &[Reading],
        nvidia_smi: bool,
    ) -> Result<Input, String> {
        for tier in self.tiers() {
            if let Tier::NvidiaSmi = tier {
                if nvidia_smi {
                    return Ok(nvidia_smi_temperature());
                }
                continue;
            }
            let accepted: Vec<&Reading> = readings
                .iter()
                .filter(|reading| {
                    reading.measurement
                        && reading.quantity == self.quantity()
                        && tier.accepts(reading, readings)
                })
                .collect();
            let mut found: BTreeSet<_> =
                accepted.iter().map(|reading| &reading.id).collect();
            if found.len() > 1 && self.quantity() == Quantity::Rpm {
                let turning: BTreeSet<_> = accepted
                    .iter()
                    .filter(|reading| {
                        reading.value.is_some_and(|value| value > 0.0)
                    })
                    .map(|reading| &reading.id)
                    .collect();
                if turning.len() == 1 {
                    found = turning;
                }
            }
            let mut ids = found.iter();
            match (ids.next(), ids.next()) {
                (None, _) => {}
                (Some(id), None) => return Ok(Input::Sensor((*id).clone())),
                (Some(_), Some(_)) => {
                    return Err(format!(
                        "found several {}s: {}; set `sensor` to one of them",
                        self.what(),
                        found
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
            }
        }
        Err(self.missing())
    }
    /// The interface of the default route `stats` reports.
    pub fn detect_interface(
        self,
        stats: &dyn NetStats,
    ) -> Result<Input, String> {
        let direction = self.direction().ok_or_else(|| self.missing())?;
        let interface = stats.default_route()?;
        Ok(Input::Network(Network {
            interface,
            direction,
            sum: true,
        }))
    }
    /// The range: min reads as 0 %, max as 100 %. Each spans a multiple of 4,
    /// so the numbers on the 25 %, 50 % and 75 % ticks are whole, except
    /// the network rates' 0–2 Mbit/s, labelled 0.5, 1 and 1.5.
    pub fn scale(self) -> Scale {
        let (min, max) = match self {
            Self::CpuTemp | Self::GpuTemp => {
                (sensor_value!(30.0), sensor_value!(90.0))
            }
            Self::CoolantTemp => (sensor_value!(24.0), sensor_value!(48.0)),
            Self::CoolantFlow => (sensor_value!(0.0), sensor_value!(2400.0)),
            Self::PumpSpeed => (sensor_value!(0.0), sensor_value!(4800.0)),
            Self::FanSpeed => (sensor_value!(0.0), sensor_value!(2000.0)),
            Self::DriveTemp | Self::Temperature => {
                (sensor_value!(20.0), sensor_value!(80.0))
            }
            Self::CpuLoad => (sensor_value!(0.0), sensor_value!(100.0)),
            Self::NetIn | Self::NetOut => {
                (sensor_value!(0.0), sensor_value!(2.0))
            }
        };
        Scale::new(min, max).expect("preset bounds differ")
    }
    /// With auto-range, the margin around the first reading the range starts
    /// with, unless the dial sets `start_around`.
    pub fn start_around(self) -> Span {
        match self {
            Self::CpuTemp
            | Self::GpuTemp
            | Self::CoolantTemp
            | Self::DriveTemp
            | Self::Temperature => span!(5.0),
            Self::NetIn | Self::NetOut => span!(0.5),
            Self::CpuLoad => span!(4.0),
            Self::PumpSpeed | Self::FanSpeed => span!(400.0),
            Self::CoolantFlow => span!(200.0),
        }
    }
    /// With auto-range, the highest its readings go, which no range passes,
    /// unless the dial sets `ceiling`.
    pub fn ceiling(self) -> Option<SensorValue> {
        matches!(self, Self::CpuLoad).then_some(sensor_value!(100.0))
    }
    /// Auto-range settings the preset turns on unless the dial gives its own
    /// or `auto_range = "none"`, each widening within 3 s of a jump and
    /// zooming back a minute later: CPU temperature to no less than 30 °C
    /// across, CPU load to no less than 0–20 %, network rates to no less than
    /// 0–2 Mbit/s.
    pub fn auto_range(self) -> Option<AutoRange> {
        const WINDOW: WindowMillis = window_millis!(60_000);
        const SETTLE: WindowMillis = window_millis!(3_000);
        let min_zoom = match self {
            Self::CpuTemp => span!(30.0),
            Self::CpuLoad => span!(20.0),
            Self::NetIn | Self::NetOut => span!(2.0),
            _ => return None,
        };
        Some(
            AutoRange::new(WINDOW, SETTLE, min_zoom)
                .expect("preset settle times are within their windows"),
        )
    }
    /// The preset's face: a blank face with drawn title and unit text.
    pub fn face(self) -> (Template, FaceText, FaceText) {
        let (title, unit) = match self {
            Self::CpuTemp => ("CPU TEMP", "°C"),
            Self::CpuLoad => ("CPU LOAD", "%"),
            Self::GpuTemp => ("GPU TEMP", "°C"),
            Self::CoolantTemp => ("COOLANT", "°C"),
            Self::CoolantFlow => ("FLOW", "DL/H"),
            Self::PumpSpeed => ("PUMP SPEED", "RPM"),
            Self::FanSpeed => ("FAN SPEED", "RPM"),
            Self::DriveTemp => ("DRIVE TEMP", "°C"),
            Self::Temperature => ("", "°C"),
            Self::NetIn => ("NET IN", "MBIT/S"),
            Self::NetOut => ("NET OUT", "MBIT/S"),
        };
        (Template::Blank, text(title), text(unit))
    }
    /// The stock face with an icon, for presets that have one: its own title
    /// and unit artwork, the pump's title aside.
    pub fn icon_face(self) -> Option<(Template, FaceText, FaceText)> {
        let (template, title) = match self {
            Self::CpuTemp => (Template::CpuTemp, ""),
            Self::CpuLoad => (Template::CpuLoad, ""),
            Self::GpuTemp => (Template::GpuTemp, ""),
            Self::PumpSpeed => (Template::FanSpeed, "PUMP SPEED"),
            Self::FanSpeed => (Template::FanSpeed, ""),
            _ => return None,
        };
        Some((template, text(title), FaceText::default()))
    }
}

fn text(text: &str) -> FaceText {
    FaceText::try_from_str(text).expect("preset text is drawable")
}
