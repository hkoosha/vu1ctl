//! The `windows` source: CPU temperature and power through PawnIO, GPUs
//! through D3DKMT, drive temperatures and ACPI thermal zones, mapped by
//! `crate::sensors::windows`. `sample` reads only the chips asked for.
use std::collections::{
    BTreeMap,
    BTreeSet,
};

use super::super::SensorBackend;
use super::disk::Drives;
use super::gpu::Gpus;
use super::pawnio::Cpu;
use super::thermal::Zones;
use crate::control::error::CommandError;
use crate::sensors::binding::SensorValue;
use crate::sensors::reading::{
    Reading,
    SensorId,
};
use crate::sensors::windows::{
    self,
    ACPI_CHIP,
    Channel,
};

#[derive(Debug)]
pub(super) struct Native {
    /// None when no PawnIO module reads this CPU.
    cpu: Option<Cpu>,
    gpus: Gpus,
    drives: Drives,
    zones: Zones,
}
impl Native {
    pub(super) fn new() -> Self {
        Self {
            cpu: Cpu::new(),
            gpus: Gpus::default(),
            drives: Drives::default(),
            zones: Zones::default(),
        }
    }
    /// The channels of the chips `wanted` accepts; `refresh` looks for GPUs
    /// and drives again.
    fn channels(
        &mut self,
        wanted: &dyn Fn(&str) -> bool,
        refresh: bool,
    ) -> Vec<Channel> {
        let mut channels = match &mut self.cpu {
            Some(cpu) => cpu.channels(wanted),
            None => Vec::new(),
        };
        channels.extend(self.gpus.channels(wanted, refresh));
        channels.extend(self.drives.channels(wanted, refresh));
        if wanted(ACPI_CHIP) {
            channels.extend(self.zones.channels());
        }
        channels
    }
}
impl SensorBackend for Native {
    fn list(&mut self) -> Result<Vec<Reading>, CommandError> {
        let readings = windows::readings(&self.channels(&|_| true, true));
        if readings.is_empty() {
            return Err(CommandError::new(
                "sensor_source",
                "Windows reports no GPU, drive or ACPI thermal zone sensors, and no CPU sensors through PawnIO (https://pawnio.eu)",
            ));
        }
        Ok(readings)
    }
    fn sample(
        &mut self,
        ids: &BTreeSet<SensorId>,
    ) -> Result<BTreeMap<SensorId, Option<SensorValue>>, CommandError> {
        let chips: BTreeSet<&str> =
            ids.iter().map(|id| id.chip().as_str()).collect();
        let channels = self.channels(&|chip| chips.contains(chip), false);
        Ok(windows::sample(&channels, ids))
    }
}
