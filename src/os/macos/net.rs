//! Network counters and the default route from the routing socket's sysctl
//! tables: 64-bit `if_data64` counters (`getifaddrs` has 32-bit ones that
//! wrap) and the IPv4 routing table.
use std::collections::{
    BTreeMap,
    BTreeSet,
};
use std::ffi::{
    CStr,
    CString,
    c_char,
    c_int,
};
use std::{
    io,
    iter,
    mem,
    ptr,
};

use crate::os::NetStats;
use crate::sensors::network::Interface;

/// Interface counters and routes as the kernel reports them.
#[derive(Debug)]
pub(super) struct RoutingSocket;

impl NetStats for RoutingSocket {
    fn counters(
        &self,
        interface: &Interface,
    ) -> Result<(u64, u64), String> {
        let name = interface.as_str();
        let index = CString::new(name)
            .ok()
            // SAFETY: `name` is NUL-terminated.
            .map(|name| unsafe { libc::if_nametoindex(name.as_ptr()) })
            .filter(|index| *index != 0)
            .ok_or_else(|| format!("{name}: no such interface"))?;
        let table = sysctl([
            libc::CTL_NET,
            libc::PF_ROUTE,
            0,
            0,
            libc::NET_RT_IFLIST2,
            0,
        ])
        .map_err(|e| format!("{name}: cannot read the interface list: {e}"))?;
        interface_counters(&table, index)
            .ok_or_else(|| format!("{name}: no such interface"))
    }

    fn all_counters(&self) -> Result<BTreeMap<Interface, (u64, u64)>, String> {
        let table = sysctl([
            libc::CTL_NET,
            libc::PF_ROUTE,
            0,
            0,
            libc::NET_RT_IFLIST2,
            0,
        ])
        .map_err(|e| format!("cannot read the interface list: {e}"))?;
        Ok(messages(&table)
            .filter(|(kind, _)| *kind == libc::RTM_IFINFO2)
            .filter_map(|(_, message)| header::<libc::if_msghdr2>(message))
            .filter_map(|info| {
                let name = interface_name(info.ifm_index)?;
                let interface = Interface::try_from_str(&name).ok()?;
                let data = info.ifm_data;
                Some((interface, (data.ifi_ibytes, data.ifi_obytes)))
            })
            .collect())
    }

    fn default_route(&self) -> Result<Interface, String> {
        let table = sysctl([
            libc::CTL_NET,
            libc::PF_ROUTE,
            0,
            libc::AF_INET,
            libc::NET_RT_DUMP,
            0,
        ])
        .map_err(|e| format!("cannot read the routing table: {e}"))?;
        let names: BTreeSet<String> = default_routes(&table)
            .into_iter()
            .map(|index| {
                interface_name(index)
                    .ok_or_else(|| format!("no interface has index {index}"))
            })
            .collect::<Result<_, _>>()?;
        let mut iter = names.iter();
        match (iter.next(), iter.next()) {
            (None, _) => {
                Err("no IPv4 default route; set `interface`".to_owned())
            }
            (Some(name), None) => Interface::try_from_str(name).map_err(|_| {
                format!(
                    "the default route's interface {name:?} is not a valid name"
                )
            }),
            (Some(_), Some(_)) => Err(format!(
                "default routes through {} share the lowest metric; set `interface` to one of them",
                names.into_iter().collect::<Vec<_>>().join(", ")
            )),
        }
    }
}

/// A routing-socket sysctl table: retries while it grows between sizing it
/// and reading it.
fn sysctl(mut mib: [c_int; 6]) -> io::Result<Vec<u8>> {
    const ATTEMPTS: usize = 8;
    for _ in 0..ATTEMPTS {
        let mut size = 0;
        // SAFETY: `mib` has 6 entries; a null buffer asks for the size only.
        let sized = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                6,
                ptr::null_mut(),
                &mut size,
                ptr::null_mut(),
                0,
            )
        };
        if sized != 0 {
            return Err(io::Error::last_os_error());
        }
        size += size / 8 + 1024;
        let mut table = vec![0u8; size];
        // SAFETY: `table` has `size` writable bytes.
        let read = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                6,
                table.as_mut_ptr().cast(),
                &mut size,
                ptr::null_mut(),
                0,
            )
        };
        if read == 0 {
            table.truncate(size);
            return Ok(table);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ENOMEM) {
            return Err(error);
        }
    }
    Err(io::Error::other(format!(
        "the table kept growing over {ATTEMPTS} attempts"
    )))
}

/// The messages of a routing-socket table, each `(type, bytes)`: every one
/// starts with its `u16` length, version and type; other versions are
/// skipped. Stops at a truncated message.
fn messages(table: &[u8]) -> impl Iterator<Item = (c_int, &[u8])> {
    let mut rest = table;
    iter::from_fn(move || {
        loop {
            let length: [u8; 2] = rest.get(..2)?.try_into().ok()?;
            let length = usize::from(u16::from_ne_bytes(length));
            if length < 4 || length > rest.len() {
                return None;
            }
            let (message, tail) = rest.split_at(length);
            rest = tail;
            if c_int::from(message[2]) == libc::RTM_VERSION {
                return Some((c_int::from(message[3]), message));
            }
        }
    })
}

/// A message's fixed header `T`, when the message is long enough for it.
fn header<T: Copy>(message: &[u8]) -> Option<T> {
    // SAFETY: `message` has at least `size_of::<T>()` bytes, and `T` is one of
    // libc's plain-old-data message headers, valid for any bit pattern.
    (message.len() >= mem::size_of::<T>())
        .then(|| unsafe { ptr::read_unaligned(message.as_ptr().cast::<T>()) })
}

/// Bytes `(received, transmitted)` of interface `index` in a
/// `NET_RT_IFLIST2` table.
fn interface_counters(
    table: &[u8],
    index: u32,
) -> Option<(u64, u64)> {
    messages(table)
        .filter(|(kind, _)| *kind == libc::RTM_IFINFO2)
        .filter_map(|(_, message)| header::<libc::if_msghdr2>(message))
        .find(|info| u32::from(info.ifm_index) == index)
        .map(|info| {
            let data = info.ifm_data;
            (data.ifi_ibytes, data.ifi_obytes)
        })
}

/// The interface indexes of the up, unscoped IPv4 default routes with the
/// lowest hop count in a `NET_RT_DUMP` table. Scoped routes (`RTF_IFSCOPE`)
/// only serve sockets bound to their interface and do not count.
fn default_routes(table: &[u8]) -> BTreeSet<u16> {
    let mut best: Option<(u32, BTreeSet<u16>)> = None;
    for (kind, message) in messages(table) {
        if kind != libc::RTM_GET {
            continue;
        }
        let Some(route) = header::<libc::rt_msghdr>(message)
        else {
            continue;
        };
        let flags = route.rtm_flags;
        if flags & libc::RTF_UP == 0
            || flags & (libc::RTF_HOST | libc::RTF_IFSCOPE) != 0
        {
            continue;
        }
        let addresses = &message[mem::size_of::<libc::rt_msghdr>()..];
        let Some((destination, netmask)) =
            destination(addresses, route.rtm_addrs)
        else {
            continue;
        };
        if destination != Some([0; 4]) || netmask.is_some_and(|m| m != [0; 4]) {
            continue;
        }
        let hops = route.rtm_rmx.rmx_hopcount;
        match &mut best {
            Some((lowest, indexes)) if hops == *lowest => {
                indexes.insert(route.rtm_index);
            }
            Some((lowest, _)) if hops > *lowest => {}
            _ => best = Some((hops, BTreeSet::from([route.rtm_index]))),
        }
    }
    best.map(|(_, indexes)| indexes).unwrap_or_default()
}

/// An IPv4 route's destination and netmask, each `None` when absent.
type Destination = (Option<[u8; 4]>, Option<[u8; 4]>);

/// The IPv4 destination and netmask among a route's socket addresses, which
/// follow its header in `RTA_*` bit order, each padded to 4 bytes (a zero
/// length takes 4). An address is `None` when absent or not IPv4; a netmask
/// shorter than a `sockaddr_in` has zero bytes past its length. `None` when
/// the addresses are truncated.
fn destination(
    mut addresses: &[u8],
    present: c_int,
) -> Option<Destination> {
    let mut destination = None;
    let mut netmask = None;
    for bit in 0..libc::RTAX_MAX {
        let flag = 1 << bit;
        if present & flag == 0 {
            continue;
        }
        let length = usize::from(*addresses.first()?);
        let padded = if length == 0 {
            4
        }
        else {
            length.next_multiple_of(4)
        };
        let address = addresses.get(..padded)?;
        addresses = &addresses[padded..];
        let mut bytes = [0u8; 8];
        let copied = length.min(bytes.len());
        bytes[..copied].copy_from_slice(&address[..copied]);
        let ipv4: [u8; 4] = bytes[4..].try_into().expect("4 of 8 bytes");
        if flag == libc::RTA_DST {
            destination =
                (c_int::from(bytes[1]) == libc::AF_INET).then_some(ipv4);
        }
        else if flag == libc::RTA_NETMASK {
            netmask = Some(ipv4);
        }
    }
    Some((destination, netmask))
}

/// The name of interface `index`.
fn interface_name(index: u16) -> Option<String> {
    let mut name = [0 as c_char; libc::IF_NAMESIZE];
    // SAFETY: `name` has IF_NAMESIZE bytes, as if_indextoname requires.
    let found =
        unsafe { libc::if_indextoname(index.into(), name.as_mut_ptr()) };
    if found.is_null() {
        return None;
    }
    // SAFETY: on success the buffer holds a NUL-terminated name.
    let name = unsafe { CStr::from_ptr(name.as_ptr()) };
    Some(name.to_string_lossy().into_owned())
}
