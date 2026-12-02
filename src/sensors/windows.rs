//! The `windows` source's portable half: what the Windows host reads, decoded
//! and mapped to `CHIP/SUBFEATURE` readings. Chips take the names of the Linux
//! drivers that read the same registers or report the same values, with the
//! bus part naming the Windows interface, so presets find them the same way:
//!
//! - `coretemp-pawnio-<package>/temp1_input` `Package id <package>`: an Intel
//!   package's digital thermal sensor, through PawnIO's IntelMSR module;
//! - `k10temp-pawnio-0/temp1_input` `Tctl`, and `temp2_input` `Tdie` on the
//!   Zen 1 parts whose Tctl carries an offset: an AMD Zen CPU's control
//!   temperature, through PawnIO's AMDFamily17 module;
//! - `rapl-pawnio-<package>/power1_input` `Package`: a package's power from
//!   its RAPL energy counter between two reads, through PawnIO;
//! - `d3dkmt-pci-<BBDF>/temp1_input` and `fan1_input`, labelled with the
//!   adapter's name: a GPU's temperature and fan speed as its WDDM 2.4+
//!   driver reports them to Task Manager;
//! - `nvme-disk-<n>/temp<i+1>_input` `Composite` (i = 0) or `Sensor <i>`, and
//!   `drivetemp-disk-<n>/temp<i+1>_input` labelled with the model for other
//!   drives: `\\.\PhysicalDrive<n>`'s temperatures;
//! - `acpitz-acpi-0/temp<n>_input` labelled with the zone: the firmware's ACPI
//!   thermal zones, numbered in name order. They are rarely the CPU die, so no
//!   preset reads them.
//!
//! Readings whose value could not be read, or is implausible, are listed
//! without a value: PawnIO's CPU readings are listed whenever PawnIO is
//! installed, even when this process may not open it.
use std::collections::{
    BTreeMap,
    BTreeSet,
};
use std::ops::RangeInclusive;
use std::time::{
    Duration,
    Instant,
};

use super::binding::SensorValue;
use super::reading::{
    ChipName,
    Reading,
    SensorId,
    Subfeature,
    SubfeatureName,
    describe,
};

/// The chip of every ACPI thermal zone.
pub const ACPI_CHIP: &str = "acpitz-acpi-0";
/// Temperatures any of these sensors reports, in °C; anything else is a
/// sentinel or a misread.
const TEMPERATURES: RangeInclusive<f64> = -40.0..=150.0;
/// Fan speeds in RPM; a stopped fan reads 0.
const FAN_SPEEDS: RangeInclusive<f64> = 0.0..=20_000.0;
/// Package power in W.
const POWERS: RangeInclusive<f64> = 0.0..=2_000.0;
/// TjMax when IA32_TEMPERATURE_TARGET reports none, as Linux coretemp.
const DEFAULT_TJMAX: f64 = 100.0;
/// How long a RAPL energy count gives a power with the next: at AMD's 15 µJ
/// per count a 32-bit counter wraps after 65 s at 1 kW.
const ENERGY_STALE: Duration = Duration::from_secs(60);
/// Zen 1 parts whose Tctl is offset from the die temperature, by brand
/// string, as Linux k10temp's `tctl_offset_table`.
const TCTL_OFFSETS: &[(&str, f64)] = &[
    ("AMD Ryzen 5 1600X", 20.0),
    ("AMD Ryzen 7 1700X", 20.0),
    ("AMD Ryzen 7 1800X", 20.0),
    ("AMD Ryzen 7 2700X", 10.0),
    // 19{00,20,50}X
    ("AMD Ryzen Threadripper 19", 27.0),
    // 29{20,50,70,90}[W]X
    ("AMD Ryzen Threadripper 29", 27.0),
];

/// An Intel package's temperature in °C: TjMax (IA32_TEMPERATURE_TARGET bits
/// 23:16, 100 °C when 0) less the digital readout of IA32_PACKAGE_THERM_STATUS
/// (bits 22:16).
pub fn coretemp(
    target: u64,
    status: u64,
) -> f64 {
    let tjmax = match (target >> 16) & 0xff {
        0 => DEFAULT_TJMAX,
        tjmax => tjmax as f64,
    };
    tjmax - ((status >> 16) & 0x7f) as f64
}

/// An AMD Zen CPU's Tctl in °C from THM_TCON_CUR_TMP (SMN 0x59800): bits 31:21
/// in 1/8 °C, 49 °C lower when the range select bit 19 is set or both TJ select
/// bits 17:16 are, as Linux k10temp.
pub fn tctl(register: u32) -> f64 {
    let temperature = f64::from(register >> 21) * 0.125;
    if register & 1 << 19 != 0 || (register >> 16) & 3 == 3 {
        temperature - 49.0
    }
    else {
        temperature
    }
}

/// How far Tctl reads above the die temperature on a family 17h CPU with this
/// brand string; None on every part whose Tctl is the die temperature.
pub fn tctl_offset(
    family: u32,
    brand: &str,
) -> Option<f64> {
    if family != 0x17 {
        return None;
    }
    TCTL_OFFSETS
        .iter()
        .find(|(model, _)| brand.contains(model))
        .map(|(_, offset)| *offset)
}

/// Joules per count of a RAPL energy counter: 1/2^ESU, ESU being bits 12:8 of
/// the power unit register (Intel MSR_RAPL_POWER_UNIT, AMD MSR_PWR_UNIT).
pub fn energy_unit(power_unit: u64) -> f64 {
    1.0 / f64::from(1u32 << ((power_unit >> 8) & 0x1f))
}

/// Power from a 32-bit energy counter, between reads.
#[derive(Clone, Copy, Debug, Default)]
pub struct Energy {
    last: Option<(u32, Instant)>,
}
impl Energy {
    /// Whether a count was recorded since the last `forget`, recently enough
    /// to give a power at `now`.
    pub fn primed(
        &self,
        now: Instant,
    ) -> bool {
        self.last.is_some_and(|(_, then)| {
            now.saturating_duration_since(then) < ENERGY_STALE
        })
    }
    /// Records `count`, read at `at`, and gives the power since the previous
    /// count in W, or None for a first count: the first ever, or one more than
    /// `ENERGY_STALE` after the previous, which the counter may have wrapped
    /// around more than once since.
    pub fn power(
        &mut self,
        count: u32,
        at: Instant,
        unit: f64,
    ) -> Option<f64> {
        let (previous, then) = self.last.replace((count, at))?;
        let elapsed = at.checked_duration_since(then)?;
        (!elapsed.is_zero() && elapsed < ENERGY_STALE).then(|| {
            f64::from(count.wrapping_sub(previous)) * unit
                / elapsed.as_secs_f64()
        })
    }
    /// Drops the recorded count after a failed read: the next count is a first
    /// one again.
    pub fn forget(&mut self) {
        self.last = None;
    }
}

/// A PCI function's address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PciAddress {
    pub bus: u32,
    pub device: u32,
    pub function: u32,
}

/// The chip of an Intel package's temperature.
pub fn coretemp_chip(package: u32) -> String {
    format!("coretemp-pawnio-{package}")
}
/// The chip of an AMD CPU's temperatures.
pub fn k10temp_chip() -> String {
    "k10temp-pawnio-0".to_owned()
}
/// The chip of a package's power.
pub fn rapl_chip(package: u32) -> String {
    format!("rapl-pawnio-{package}")
}
/// The chip of a GPU: its PCI address as Linux numbers it
/// (`bus << 8 | device << 3 | function`, four hex digits).
pub fn gpu_chip(address: PciAddress) -> String {
    format!(
        "d3dkmt-pci-{:04x}",
        address.bus << 8 | address.device << 3 | address.function
    )
}
/// The chip of `\\.\PhysicalDrive<number>`.
pub fn drive_chip(
    number: u32,
    nvme: bool,
) -> String {
    let driver = if nvme { "nvme" } else { "drivetemp" };
    format!("{driver}-disk-{number}")
}

/// What a channel measures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Temperature,
    Fan,
    Power,
}
impl Kind {
    fn subfeature(
        self,
        number: u32,
    ) -> String {
        match self {
            Self::Temperature => format!("temp{number}_input"),
            Self::Fan => format!("fan{number}_input"),
            Self::Power => format!("power{number}_input"),
        }
    }
    fn plausible(
        self,
        value: f64,
    ) -> bool {
        match self {
            Self::Temperature => TEMPERATURES.contains(&value),
            Self::Fan => FAN_SPEEDS.contains(&value),
            Self::Power => POWERS.contains(&value),
        }
    }
}

/// One sensor the host found, with its value in °C, RPM or W if read.
#[derive(Clone, Debug, PartialEq)]
pub struct Channel {
    chip: String,
    kind: Kind,
    number: u32,
    label: String,
    value: Option<f64>,
}
impl Channel {
    pub fn chip(&self) -> &str {
        &self.chip
    }
    /// An Intel package's temperature.
    pub fn coretemp(
        package: u32,
        celsius: Option<f64>,
    ) -> Self {
        Self {
            chip: coretemp_chip(package),
            kind: Kind::Temperature,
            number: 1,
            label: format!("Package id {package}"),
            value: celsius,
        }
    }
    /// An AMD CPU's Tctl.
    pub fn tctl(celsius: Option<f64>) -> Self {
        Self {
            chip: k10temp_chip(),
            kind: Kind::Temperature,
            number: 1,
            label: "Tctl".to_owned(),
            value: celsius,
        }
    }
    /// An AMD CPU's die temperature, where it differs from Tctl.
    pub fn tdie(celsius: Option<f64>) -> Self {
        Self {
            chip: k10temp_chip(),
            kind: Kind::Temperature,
            number: 2,
            label: "Tdie".to_owned(),
            value: celsius,
        }
    }
    /// A package's power.
    pub fn package_power(
        package: u32,
        watts: Option<f64>,
    ) -> Self {
        Self {
            chip: rapl_chip(package),
            kind: Kind::Power,
            number: 1,
            label: "Package".to_owned(),
            value: watts,
        }
    }
    /// A GPU's temperature from `D3DKMT_ADAPTER_PERFDATA`'s deci-°C, where 0
    /// means none was reported.
    pub fn gpu_temperature(
        address: PciAddress,
        name: &str,
        deci_celsius: Option<u32>,
    ) -> Self {
        Self {
            chip: gpu_chip(address),
            kind: Kind::Temperature,
            number: 1,
            label: adapter_label(name),
            value: deci_celsius
                .filter(|&raw| raw != 0)
                .map(|raw| f64::from(raw) / 10.0),
        }
    }
    /// A GPU's fan speed.
    pub fn gpu_fan(
        address: PciAddress,
        name: &str,
        rpm: Option<u32>,
    ) -> Self {
        Self {
            chip: gpu_chip(address),
            kind: Kind::Fan,
            number: 1,
            label: adapter_label(name),
            value: rpm.map(f64::from),
        }
    }
    /// A drive's temperature `index` (`STORAGE_TEMPERATURE_INFO::Index`).
    pub fn drive_temperature(
        number: u32,
        nvme: bool,
        model: &str,
        index: u16,
        celsius: Option<i16>,
    ) -> Self {
        let model = model.trim();
        let label = match (nvme, index) {
            (true, 0) => "Composite".to_owned(),
            (false, 0) if !model.is_empty() => model.to_owned(),
            (false, 0) => "Temperature".to_owned(),
            (_, index) => format!("Sensor {index}"),
        };
        Self {
            chip: drive_chip(number, nvme),
            kind: Kind::Temperature,
            number: u32::from(index) + 1,
            label,
            value: celsius.map(f64::from),
        }
    }
    /// ACPI thermal zone `number` (from 1), named `name`, in K.
    pub fn thermal_zone(
        number: u32,
        name: &str,
        kelvin: Option<f64>,
    ) -> Self {
        Self {
            chip: ACPI_CHIP.to_owned(),
            kind: Kind::Temperature,
            number,
            label: name.to_owned(),
            value: kelvin.map(|kelvin| kelvin - 273.15),
        }
    }
    /// Its id, libsensors description and plausible value; None when the
    /// chip makes no valid name.
    fn resolve(&self) -> Option<(SensorId, Subfeature, Option<SensorValue>)> {
        let chip = ChipName::try_from_str(&self.chip).ok()?;
        let (name, recognized) =
            SubfeatureName::recognized(self.kind.subfeature(self.number))?;
        let subfeature = describe(&name, recognized);
        let value = self
            .value
            .filter(|value| self.kind.plausible(*value))
            .and_then(|value| SensorValue::try_make(value).ok());
        Some((SensorId::from_parts(chip, name), subfeature, value))
    }
}

fn adapter_label(name: &str) -> String {
    match name.trim() {
        "" => "GPU".to_owned(),
        name => name.to_owned(),
    }
}

/// Every channel as a reading, in order; unread and implausible values are
/// None.
pub fn readings(channels: &[Channel]) -> Vec<Reading> {
    channels
        .iter()
        .filter_map(|channel| {
            let (id, subfeature, value) = channel.resolve()?;
            Some(Reading::new(id, channel.label.clone(), value, &subfeature))
        })
        .collect()
}

/// The values of the requested ids among `channels`. Absent key = id not
/// found; None = unread, implausible, or the id occurs more than once.
pub fn sample(
    channels: &[Channel],
    ids: &BTreeSet<SensorId>,
) -> BTreeMap<SensorId, Option<SensorValue>> {
    let mut values = BTreeMap::new();
    for (id, _, value) in channels.iter().filter_map(Channel::resolve) {
        if ids.contains(&id) {
            values
                .entry(id)
                .and_modify(|value| *value = None)
                .or_insert(value);
        }
    }
    values
}
