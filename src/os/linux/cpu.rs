//! CPU times from `/proc/stat`, in `USER_HZ` ticks.
use std::fs;
use std::num::NonZeroU32;

use crate::os::CpuStats;
use crate::sensors::cpu::CpuTimes;

/// The kernel's CPU time counters.
const STAT: &str = "/proc/stat";

#[derive(Debug)]
pub(super) struct ProcStat;
fn read() -> Result<String, String> {
    fs::read_to_string(STAT).map_err(|error| format!("{STAT}: {error}"))
}
impl CpuStats for ProcStat {
    fn times(&mut self) -> Result<CpuTimes, String> {
        times(&read()?).ok_or_else(|| format!("{STAT}: no valid `cpu` line"))
    }
    fn count(&self) -> Result<NonZeroU32, String> {
        count(&read()?).ok_or_else(|| format!("{STAT}: no `cpuN` lines"))
    }
}

/// The `cpu` line's `user nice system idle iowait irq softirq steal`; guest
/// time is already part of user and nice. Idle and iowait are not busy.
fn times(stat: &str) -> Option<CpuTimes> {
    let mut fields = stat
        .lines()
        .find_map(|line| line.strip_prefix("cpu "))?
        .split_whitespace()
        .take(8)
        .map(str::parse::<u64>);
    let mut total = 0u64;
    let mut idle = 0u64;
    for index in 0..8 {
        // Kernels before 2.6.11 stop early; what is missing counts as 0.
        let value = match fields.next() {
            Some(field) => field.ok()?,
            None if index >= 4 => 0,
            None => return None,
        };
        total = total.checked_add(value)?;
        if matches!(index, 3 | 4) {
            idle += value;
        }
    }
    Some(CpuTimes {
        busy: total - idle,
        total,
    })
}

/// One `cpuN` line per online logical CPU.
fn count(stat: &str) -> Option<NonZeroU32> {
    let lines = stat
        .lines()
        .filter(|line| {
            line.strip_prefix("cpu").is_some_and(|rest| {
                rest.starts_with(|c: char| c.is_ascii_digit())
            })
        })
        .count();
    NonZeroU32::new(u32::try_from(lines).ok()?)
}

#[cfg(test)]
mod tests {
    use super::{
        count,
        times,
    };
    use crate::sensors::cpu::CpuTimes;

    const SAMPLE: &str = "cpu  4705 356 584 3699 23 0 23 7 11 13\ncpu0 1393 32 263 1798 8 0 15 3 5 6\ncpu1 3312 324 321 1901 15 0 8 4 6 7\nintr 114930548 113199788 3 0 5\nctxt 1990473\n";

    #[test]
    fn busy_is_everything_but_idle_and_iowait() {
        let total = 4705 + 356 + 584 + 3699 + 23 + 23 + 7;
        assert_eq!(
            times(SAMPLE),
            Some(CpuTimes {
                busy: total - 3699 - 23,
                total,
            })
        );
        assert_eq!(count(SAMPLE).map(|count| count.get()), Some(2));
        assert_eq!(times("cpu  1 2 3\n"), None);
        assert_eq!(times("cpu  1 2 x 4\n"), None);
        assert_eq!(times("intr 1\n"), None);
    }
}
