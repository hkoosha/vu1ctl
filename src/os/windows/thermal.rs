//! ACPI thermal zones from the `Thermal Zone Information` performance
//! counters, which any user may read (their WMI class needs an
//! administrator), added by their English name so a localized Windows finds
//! them too.
use std::ffi::OsStr;
use std::{
    fmt,
    ptr,
};

use windows_sys::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA,
    PDH_CSTATUS_VALID_DATA,
    PDH_FMT_COUNTERVALUE_ITEM_W,
    PDH_FMT_DOUBLE,
    PDH_HCOUNTER,
    PDH_HQUERY,
    PDH_MORE_DATA,
    PdhAddEnglishCounterW,
    PdhCloseQuery,
    PdhCollectQueryData,
    PdhGetFormattedCounterArrayW,
    PdhOpenQueryW,
};

use super::wide;
use crate::sensors::windows::Channel;

/// Every zone's temperature, in K.
const COUNTER: &str = r"\Thermal Zone Information(*)\Temperature";

/// An open query with the temperature counter, closed on drop.
struct Query {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
}
impl Query {
    fn open() -> Result<Self, u32> {
        let mut query = ptr::null_mut();
        // SAFETY: a real-time query (no log file) and an out pointer.
        let status = unsafe { PdhOpenQueryW(ptr::null(), 0, &mut query) };
        if status != 0 {
            return Err(status);
        }
        // Owned from here: closed on any return.
        let mut opened = Self {
            query,
            counter: ptr::null_mut(),
        };
        let path = wide(OsStr::new(COUNTER));
        // SAFETY: an open query, a NUL-terminated path and an out pointer.
        let status = unsafe {
            PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut opened.counter)
        };
        if status != 0 {
            return Err(status);
        }
        Ok(opened)
    }
    /// Each zone's name and temperature in K, if it has one.
    fn read(&self) -> Vec<(String, Option<f64>)> {
        // SAFETY: an open query.
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return Vec::new();
        }
        let (mut size, mut count) = (0u32, 0u32);
        // SAFETY: a size query on a counter of this query.
        let status = unsafe {
            PdhGetFormattedCounterArrayW(
                self.counter,
                PDH_FMT_DOUBLE,
                &mut size,
                &mut count,
                ptr::null_mut(),
            )
        };
        if status != PDH_MORE_DATA {
            return Vec::new();
        }
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let items = buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        // SAFETY: `buffer` holds `size` bytes, 8-aligned.
        if unsafe {
            PdhGetFormattedCounterArrayW(
                self.counter,
                PDH_FMT_DOUBLE,
                &mut size,
                &mut count,
                items,
            )
        } != 0
        {
            return Vec::new();
        }
        (0..count as usize)
            .map(|index| {
                // SAFETY: the buffer holds `count` items, whose names point
                // to NUL-terminated strings within it.
                let (item, name) = unsafe {
                    let item = items.add(index).read();
                    let mut length = 0;
                    while *item.szName.add(length) != 0 {
                        length += 1;
                    }
                    let name = String::from_utf16_lossy(
                        std::slice::from_raw_parts(item.szName, length),
                    );
                    (item, name)
                };
                let valid = matches!(
                    item.FmtValue.CStatus,
                    PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA
                );
                // SAFETY: PDH_FMT_DOUBLE fills the double, and any bits are
                // a valid f64.
                let kelvin = valid
                    .then_some(unsafe { item.FmtValue.Anonymous.doubleValue });
                (name, kelvin)
            })
            .collect()
    }
}
impl Drop for Query {
    fn drop(&mut self) {
        // SAFETY: opened in `open`, closed once, its counter with it.
        unsafe { PdhCloseQuery(self.query) };
    }
}
impl fmt::Debug for Query {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        f.write_str("Query")
    }
}
// SAFETY: PDH queries may be used and closed from any thread.
unsafe impl Send for Query {}

/// The thermal zones' query, opened on first use; a machine without the
/// counter is not asked again.
#[derive(Debug, Default)]
pub(super) struct Zones {
    query: Option<Result<Query, u32>>,
}
impl Zones {
    /// A channel per zone, numbered in name order.
    pub(super) fn channels(&mut self) -> Vec<Channel> {
        let query = self.query.get_or_insert_with(|| {
            Query::open().inspect_err(|status| {
                tracing::debug!(
                    "no ACPI thermal zone counters: PDH status {status:#010x}"
                );
            })
        });
        let Ok(query) = query
        else {
            return Vec::new();
        };
        let mut zones = query.read();
        zones.retain(|(name, _)| name != "_Total");
        zones.sort_by(|(a, _), (b, _)| a.cmp(b));
        zones
            .iter()
            .zip(1..)
            .map(|((name, kelvin), number)| {
                Channel::thermal_zone(number, name, *kelvin)
            })
            .collect()
    }
}
