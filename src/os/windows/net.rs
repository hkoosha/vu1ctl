//! Network counters and the default route through the IP Helper API:
//! interfaces are named by alias (`Ethernet`, `Wi-Fi 2`).
use std::collections::{
    BTreeMap,
    BTreeSet,
};
use std::{
    ptr,
    slice,
};

use windows_sys::Win32::Foundation::NO_ERROR;
use windows_sys::Win32::NetworkManagement::IpHelper::{
    ConvertInterfaceLuidToAlias,
    FreeMibTable,
    GetIfTable2,
    GetIpForwardTable2,
    GetIpInterfaceEntry,
    InitializeIpInterfaceEntry,
    MIB_IF_ROW2,
    MIB_IF_TABLE2,
    MIB_IPFORWARD_ROW2,
    MIB_IPFORWARD_TABLE2,
    MIB_IPINTERFACE_ROW,
};
use windows_sys::Win32::NetworkManagement::Ndis::NET_LUID_LH;
use windows_sys::Win32::Networking::WinSock::AF_INET;

use super::super::NetStats;
use crate::sensors::network::Interface;

/// Room for the longest alias and its terminating NUL.
const ALIAS_UNITS: usize = super::MAX_ALIAS + 1;
/// `MIB_IF_ROW2`'s FilterInterface flag, in `InterfaceAndOperStatusFlags`.
const FILTER: u8 = 1 << 1;

/// Counters from `GetIfTable2`, the default route from `GetIpForwardTable2`.
#[derive(Debug)]
pub(super) struct IpHelper;

impl NetStats for IpHelper {
    /// `InOctets` and `OutOctets` of the interface whose alias is
    /// `interface`, compared case-insensitively as Windows does.
    fn counters(
        &self,
        interface: &Interface,
    ) -> Result<(u64, u64), String> {
        let wanted = interface.as_str();
        let table = IfTable::get()?;
        let rows = table.rows();
        let row = rows
            .iter()
            .find(|row| alias(&row.Alias).as_deref() == Some(wanted))
            .or_else(|| {
                let folded = wanted.to_lowercase();
                rows.iter().find(|row| {
                    alias(&row.Alias)
                        .is_some_and(|a| a.to_lowercase() == folded)
                })
            })
            .ok_or_else(|| format!("no network interface named {wanted:?}"))?;
        Ok((row.InOctets, row.OutOctets))
    }
    /// Every interface by alias, without the filter interfaces stacked on
    /// an adapter, which repeat its counts.
    fn all_counters(&self) -> Result<BTreeMap<Interface, (u64, u64)>, String> {
        let table = IfTable::get()?;
        Ok(table
            .rows()
            .iter()
            .filter(|row| {
                row.InterfaceAndOperStatusFlags._bitfield & FILTER == 0
            })
            .filter_map(|row| {
                let interface =
                    Interface::try_from_str(&alias(&row.Alias)?).ok()?;
                Some((interface, (row.InOctets, row.OutOctets)))
            })
            .collect())
    }
    /// The interface of the `0.0.0.0/0` route with the lowest route plus
    /// interface metric, as Windows chooses it.
    fn default_route(&self) -> Result<Interface, String> {
        let table = ForwardTable::get()?;
        let mut best: Option<(u64, BTreeSet<u64>)> = None;
        for row in table.rows() {
            // SAFETY: an AF_INET table holds IPv4 prefixes only.
            let destination = unsafe {
                row.DestinationPrefix.Prefix.Ipv4.sin_addr.S_un.S_addr
            };
            if row.DestinationPrefix.PrefixLength != 0 || destination != 0 {
                continue;
            }
            let Some(interface_metric) = interface_metric(row.InterfaceLuid)
            else {
                continue;
            };
            let metric = u64::from(row.Metric) + u64::from(interface_metric);
            // SAFETY: every NET_LUID_LH is a valid u64.
            let luid = unsafe { row.InterfaceLuid.Value };
            match &mut best {
                Some((lowest, luids)) if metric == *lowest => {
                    luids.insert(luid);
                }
                Some((lowest, _)) if metric > *lowest => {}
                _ => best = Some((metric, BTreeSet::from([luid]))),
            }
        }
        let luids = best.map(|(_, luids)| luids).unwrap_or_default();
        let names = luids
            .into_iter()
            .map(luid_alias)
            .collect::<Result<Vec<_>, _>>()?;
        match names.as_slice() {
            [] => Err("no IPv4 default route; set `interface`".to_owned()),
            [name] => Interface::try_from_str(name).map_err(|_| {
                format!(
                    "the default route's interface {name:?} is not a valid name"
                )
            }),
            _ => Err(format!(
                "default routes through {} share the lowest metric; set `interface` to one of them",
                names.join(", ")
            )),
        }
    }
}

/// A NUL-terminated alias, or None when it is not valid UTF-16.
fn alias(units: &[u16]) -> Option<String> {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16(&units[..end]).ok()
}

/// The IPv4 metric of interface `luid`, or None when it has no connected
/// IPv4 interface.
fn interface_metric(luid: NET_LUID_LH) -> Option<u32> {
    let mut row = MIB_IPINTERFACE_ROW::default();
    // SAFETY: `row` is a valid MIB_IPINTERFACE_ROW to initialize.
    unsafe { InitializeIpInterfaceEntry(&mut row) };
    row.Family = AF_INET;
    row.InterfaceLuid = luid;
    // SAFETY: `row` is initialized with the family and LUID to look up.
    let found = unsafe { GetIpInterfaceEntry(&mut row) } == NO_ERROR;
    (found && row.Connected != 0).then_some(row.Metric)
}

/// The alias of the interface with this LUID value.
fn luid_alias(value: u64) -> Result<String, String> {
    let luid = NET_LUID_LH { Value: value };
    let mut units = [0u16; ALIAS_UNITS];
    // SAFETY: `units` has room for `ALIAS_UNITS` characters, the length
    // passed, and `luid` outlives the call.
    let status = unsafe {
        ConvertInterfaceLuidToAlias(&luid, units.as_mut_ptr(), units.len())
    };
    if status != NO_ERROR {
        return Err(format!(
            "cannot name the default route's interface: {}",
            std::io::Error::from_raw_os_error(status as i32)
        ));
    }
    alias(&units).ok_or_else(|| {
        "the default route's interface alias is not valid UTF-16".to_owned()
    })
}

/// `GetIfTable2`'s table, freed on drop.
struct IfTable(*mut MIB_IF_TABLE2);
impl IfTable {
    fn get() -> Result<Self, String> {
        let mut table = ptr::null_mut();
        // SAFETY: `table` receives a table this type frees.
        let status = unsafe { GetIfTable2(&mut table) };
        if status != NO_ERROR {
            return Err(format!(
                "cannot list network interfaces: {}",
                std::io::Error::from_raw_os_error(status as i32)
            ));
        }
        Ok(Self(table))
    }
    fn rows(&self) -> &[MIB_IF_ROW2] {
        // SAFETY: the table holds `NumEntries` rows from `Table` on, alive
        // until drop.
        unsafe {
            slice::from_raw_parts(
                (&raw const (*self.0).Table).cast::<MIB_IF_ROW2>(),
                (*self.0).NumEntries as usize,
            )
        }
    }
}
impl Drop for IfTable {
    fn drop(&mut self) {
        // SAFETY: the table came from GetIfTable2 and is freed once.
        unsafe { FreeMibTable(self.0.cast()) };
    }
}

/// `GetIpForwardTable2(AF_INET)`'s table, freed on drop.
struct ForwardTable(*mut MIB_IPFORWARD_TABLE2);
impl ForwardTable {
    fn get() -> Result<Self, String> {
        let mut table = ptr::null_mut();
        // SAFETY: `table` receives a table this type frees.
        let status = unsafe { GetIpForwardTable2(AF_INET, &mut table) };
        if status != NO_ERROR {
            return Err(format!(
                "cannot read the IPv4 routing table: {}",
                std::io::Error::from_raw_os_error(status as i32)
            ));
        }
        Ok(Self(table))
    }
    fn rows(&self) -> &[MIB_IPFORWARD_ROW2] {
        // SAFETY: the table holds `NumEntries` rows from `Table` on, alive
        // until drop.
        unsafe {
            slice::from_raw_parts(
                (&raw const (*self.0).Table).cast::<MIB_IPFORWARD_ROW2>(),
                (*self.0).NumEntries as usize,
            )
        }
    }
}
impl Drop for ForwardTable {
    fn drop(&mut self) {
        // SAFETY: the table came from GetIpForwardTable2 and is freed once.
        unsafe { FreeMibTable(self.0.cast()) };
    }
}
