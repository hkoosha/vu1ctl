//! CPU times from `GetSystemTimes`, in 100 ns units summed over every
//! logical CPU.
use std::io;
use std::num::NonZeroU32;

use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::Threading::{
    ALL_PROCESSOR_GROUPS,
    GetActiveProcessorCount,
    GetSystemTimes,
};

use super::super::CpuStats;
use crate::sensors::cpu::CpuTimes;

#[derive(Debug)]
pub(super) struct SystemTimes;

impl CpuStats for SystemTimes {
    /// Kernel time includes idle time.
    fn times(&mut self) -> Result<CpuTimes, String> {
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut idle, mut kernel, mut user) = (zero, zero, zero);
        // SAFETY: three writable FILETIMEs.
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return Err(format!(
                "GetSystemTimes failed: {}",
                io::Error::last_os_error()
            ));
        }
        let ticks = |time: FILETIME| {
            u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)
        };
        let total = ticks(kernel) + ticks(user);
        Ok(CpuTimes {
            busy: total.saturating_sub(ticks(idle)),
            total,
        })
    }
    fn count(&self) -> Result<NonZeroU32, String> {
        // SAFETY: no pointers involved.
        let count = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) };
        NonZeroU32::new(count).ok_or_else(|| {
            format!(
                "GetActiveProcessorCount failed: {}",
                io::Error::last_os_error()
            )
        })
    }
}
