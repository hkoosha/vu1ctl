//! Network throughput: an interface's byte counter, as the OS reports it,
//! turned into a rate between two reads, and the interface of the default
//! route.
use std::collections::{
    BTreeMap,
    BTreeSet,
};
use std::time::Instant;
use std::{
    fmt,
    thread,
};

use super::PRIME;
use super::binding::SensorValue;
use crate::os::{
    HardwareSensors,
    NetStats,
};

/// A network interface name as this OS accepts it: on Linux and macOS the
/// kernel's rule (1..=15 bytes, not `.` or `..`, without `/`, `:` or
/// whitespace), on Windows the interface alias.
#[typekin::text(valid = valid_interface, error = InterfaceError, with = serde)]
pub struct Interface(String);
fn valid_interface(name: &str) -> bool {
    crate::os::host().valid_interface(name)
}

/// Which way the traffic flows, seen from this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Direction {
    /// Bytes received.
    Receive,
    /// Bytes transmitted.
    Transmit,
}

/// Throughput of one interface in one direction, in Mbit/s.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Network {
    pub interface: Interface,
    pub direction: Direction,
}
impl fmt::Display for Network {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        let direction = match self.direction {
            Direction::Receive => "receive",
            Direction::Transmit => "transmit",
        };
        write!(
            f,
            "{direction} rate of interface {}",
            self.interface.as_str()
        )
    }
}

/// The last counter value of each interface read, to rate the next one against.
#[derive(Debug)]
pub struct Counters {
    stats: Box<dyn NetStats>,
    last: BTreeMap<Network, (Instant, u64)>,
}
impl Counters {
    pub fn new(stats: Box<dyn NetStats>) -> Self {
        Self {
            stats,
            last: BTreeMap::new(),
        }
    }
    /// Where the counters come from, also asked for the default route.
    pub fn stats(&self) -> &dyn NetStats {
        &*self.stats
    }
    fn read(
        &self,
        network: &Network,
    ) -> Result<u64, String> {
        let (received, transmitted) =
            self.stats.counters(&network.interface)?;
        Ok(match network.direction {
            Direction::Receive => received,
            Direction::Transmit => transmitted,
        })
    }
    /// Forgets the counters of networks not in `networks` and reads those of
    /// networks read for the first time; whether it read any.
    pub fn prime(
        &mut self,
        networks: &BTreeSet<&Network>,
    ) -> bool {
        self.last.retain(|network, _| networks.contains(network));
        let mut primed = false;
        for network in networks {
            if !self.last.contains_key(*network)
                && let Ok(bytes) = self.read(network)
            {
                self.last
                    .insert((*network).clone(), (Instant::now(), bytes));
                primed = true;
            }
        }
        primed
    }
    /// Mbit/s since each network's previous read. Networks read for the first
    /// time are read twice, `PRIME` apart; counters of networks not asked for
    /// are forgotten.
    pub fn rates(
        &mut self,
        networks: &BTreeSet<&Network>,
    ) -> BTreeMap<Network, Result<SensorValue, String>> {
        if self.prime(networks) {
            thread::sleep(PRIME);
        }
        networks
            .iter()
            .map(|network| {
                let rate = match self.read(network) {
                    Err(error) => {
                        self.last.remove(*network);
                        Err(error)
                    }
                    Ok(bytes) => {
                        let now = Instant::now();
                        match self.last.insert((*network).clone(), (now, bytes)) {
                            Some((at, before)) if bytes >= before => {
                                let seconds =
                                    now.duration_since(at).as_secs_f64();
                                let mbits = (bytes - before) as f64 * 8.0
                                    / 1e6
                                    / seconds;
                                SensorValue::try_make(mbits).map_err(|_| {
                                    format!("{network}: no rate over {seconds} s")
                                })
                            }
                            Some(_) => Err(format!(
                                "{network}: the byte counter restarted; the rate resumes next tick"
                            )),
                            None => Err(format!(
                                "{network}: no earlier count to rate against"
                            )),
                        }
                    }
                };
                ((*network).clone(), rate)
            })
            .collect()
    }
}

/// The interface of the IPv4 default route in `/proc/net/route` text: the up
/// route to 0.0.0.0/0 with the lowest metric, as the kernel picks it.
pub fn default_interface(routes: &str) -> Result<Interface, String> {
    const RTF_UP: u32 = 0x1;
    let mut best: Option<(u32, BTreeSet<&str>)> = None;
    for line in routes.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [
            interface,
            destination,
            _,
            flags,
            _,
            _,
            metric,
            mask,
            ..,
        ] = fields[..]
        else {
            continue;
        };
        let up = u32::from_str_radix(flags, 16).is_ok_and(|f| f & RTF_UP != 0);
        if !up || destination != "00000000" || mask != "00000000" {
            continue;
        }
        let Ok(metric) = metric.parse::<u32>()
        else {
            continue;
        };
        match &mut best {
            Some((lowest, names)) if metric == *lowest => {
                names.insert(interface);
            }
            Some((lowest, _)) if metric > *lowest => {}
            _ => best = Some((metric, BTreeSet::from([interface]))),
        }
    }
    let names = best.map(|(_, names)| names).unwrap_or_default();
    let mut iter = names.iter();
    match (iter.next(), iter.next()) {
        (None, _) => Err("no IPv4 default route; set `interface`".to_owned()),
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
