//! CPU times from the Mach host's `HOST_CPU_LOAD_INFO`, in scheduler ticks
//! summed over every logical CPU.
use std::num::NonZeroU32;

use mach2::kern_return::KERN_SUCCESS;
use mach2::mach_port::mach_port_deallocate;
use mach2::port::{
    MACH_PORT_NULL,
    mach_port_t,
};
use mach2::traps::mach_task_self;

use crate::os::CpuStats;
use crate::sensors::cpu::CpuTimes;

unsafe extern "C" {
    /// A send right to the host port; `libc`'s binding is deprecated.
    fn mach_host_self() -> mach_port_t;
}

/// The host port, and the 32-bit tick counters last read, which wrap: they
/// are summed into 64-bit times.
#[derive(Debug)]
pub(super) struct MachHost {
    host: mach_port_t,
    last: Option<[u32; libc::CPU_STATE_MAX as usize]>,
    times: CpuTimes,
}
impl MachHost {
    pub(super) fn new() -> Self {
        Self {
            // SAFETY: no arguments; the right is released on drop.
            host: unsafe { mach_host_self() },
            last: None,
            times: CpuTimes { busy: 0, total: 0 },
        }
    }
}
impl Drop for MachHost {
    fn drop(&mut self) {
        if self.host != MACH_PORT_NULL {
            // SAFETY: `host` is a right this task holds.
            unsafe { mach_port_deallocate(mach_task_self(), self.host) };
        }
    }
}
impl CpuStats for MachHost {
    fn times(&mut self) -> Result<CpuTimes, String> {
        let mut info = libc::host_cpu_load_info {
            cpu_ticks: [0; libc::CPU_STATE_MAX as usize],
        };
        let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
        // SAFETY: `info` has room for `count` integers.
        let status = unsafe {
            libc::host_statistics(
                self.host,
                libc::HOST_CPU_LOAD_INFO,
                (&raw mut info).cast(),
                &mut count,
            )
        };
        if status != KERN_SUCCESS {
            return Err(format!(
                "host_statistics(HOST_CPU_LOAD_INFO) failed: kern_return {status}"
            ));
        }
        let ticks = info.cpu_ticks;
        let before = self.last.replace(ticks).unwrap_or([0; 4]);
        let delta = |state: libc::c_int| {
            u64::from(
                ticks[state as usize].wrapping_sub(before[state as usize]),
            )
        };
        let busy = delta(libc::CPU_STATE_USER)
            + delta(libc::CPU_STATE_SYSTEM)
            + delta(libc::CPU_STATE_NICE);
        self.times.busy += busy;
        self.times.total += busy + delta(libc::CPU_STATE_IDLE);
        Ok(self.times)
    }
    fn count(&self) -> Result<NonZeroU32, String> {
        // SAFETY: no pointers involved.
        let online = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
        u32::try_from(online)
            .ok()
            .and_then(NonZeroU32::new)
            .ok_or_else(|| {
                format!("sysconf(_SC_NPROCESSORS_ONLN) gave {online}")
            })
    }
}
