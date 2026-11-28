//! CPU utilisation: the time every logical CPU together spent busy, as the OS
//! counts it, turned into a percentage of the time that passed between two
//! reads. 100 % is every logical CPU busy, whatever their number.
use std::num::NonZeroU32;
use std::{
    fmt,
    thread,
};

use super::PRIME;
use super::binding::SensorValue;
use crate::os::CpuStats;

/// Time all logical CPUs together spent so far, in the OS's own unit: busy
/// (anything but idle and waiting for I/O) and in total.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuTimes {
    pub busy: u64,
    pub total: u64,
}

/// The utilisation of all logical CPUs together, in percent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Cpus {
    /// The logical CPUs online when the input was found.
    pub count: NonZeroU32,
}
impl fmt::Display for Cpus {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        match self.count.get() {
            1 => write!(f, "utilisation of the logical CPU"),
            count => write!(f, "utilisation of all {count} logical CPUs"),
        }
    }
}

/// The CPU times last read, to measure the next ones against.
#[derive(Debug)]
pub struct Load {
    stats: Box<dyn CpuStats>,
    last: Option<CpuTimes>,
    /// The last percentage, repeated while no CPU time passes between reads.
    percent: Option<SensorValue>,
}
impl Load {
    pub fn new(stats: Box<dyn CpuStats>) -> Self {
        Self {
            stats,
            last: None,
            percent: None,
        }
    }
    /// The CPUs the utilisation covers, once their times can be read.
    pub fn cpus(&mut self) -> Result<Cpus, String> {
        self.stats.times()?;
        Ok(Cpus {
            count: self.stats.count()?,
        })
    }
    /// Reads the times when there is no earlier read to measure against;
    /// whether it did.
    pub fn prime(&mut self) -> bool {
        if self.last.is_none()
            && let Ok(times) = self.stats.times()
        {
            self.last = Some(times);
            return true;
        }
        false
    }
    /// Drops the last read, so the next measurement does not average over the
    /// time no dial read the load.
    pub fn forget(&mut self) {
        self.last = None;
        self.percent = None;
    }
    /// Percent busy since the previous read. Without one, the times are read
    /// twice, `PRIME` apart.
    pub fn percent(&mut self) -> Result<SensorValue, String> {
        if self.prime() {
            thread::sleep(PRIME);
        }
        let now = match self.stats.times() {
            Ok(times) => times,
            Err(error) => {
                self.forget();
                return Err(error);
            }
        };
        let Some(before) = self.last
        else {
            return Err("no earlier CPU times to measure against".into());
        };
        if now.total == before.total {
            // Too soon for the OS's clock tick: nothing to measure yet.
            return self.percent.ok_or_else(|| {
                "no CPU time passed since the last read".into()
            });
        }
        self.last = Some(now);
        if now.total < before.total || now.busy < before.busy {
            self.percent = None;
            return Err(
                "the CPU time counters went back; the load resumes next tick"
                    .into(),
            );
        }
        let busy = (now.busy - before.busy) as f64;
        let total = (now.total - before.total) as f64;
        let percent = SensorValue::try_make((100.0 * busy / total).min(100.0))
            .map_err(|_| format!("no load over {total} units of CPU time"))?;
        self.percent = Some(percent);
        Ok(percent)
    }
}
