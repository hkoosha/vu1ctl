//! Network throughput: an interface's byte counter, or the sum of those of
//! the interfaces a pattern with `*` matches, as the OS reports it, turned
//! into a rate between two reads, and the interface of the default route.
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
use super::matching::{
    glob_matches,
    is_glob,
};
use crate::os::{
    HardwareSensors,
    NetStats,
};

/// A network interface name as this OS accepts it: on Linux and macOS the
/// kernel's rule (1..=15 bytes, not `.` or `..`, without `/`, `:` or
/// whitespace), on Windows the interface alias. In a dial's `interface`, `*`
/// stands for any run of characters.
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

/// Throughput in one direction, in Mbit/s, of an interface, or of the ones
/// a pattern with `*` matches: one, or with `sum` all of them added up.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Network {
    pub interface: Interface,
    pub direction: Direction,
    /// Whether several interfaces a pattern matches are added up rather than
    /// refused.
    pub sum: bool,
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
        let name = self.interface.as_str();
        if is_glob(name) {
            write!(f, "{direction} rate of interfaces {name}")?;
            if self.sum {
                f.write_str(" (summed)")?;
            }
            Ok(())
        }
        else {
            write!(f, "{direction} rate of interface {name}")
        }
    }
}

/// The last counts of each network read, by interface, to rate the next ones
/// against.
#[derive(Debug)]
pub struct Counters {
    stats: Box<dyn NetStats>,
    last: BTreeMap<Network, (Instant, BTreeMap<Interface, u64>)>,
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
    /// The network's count in its direction, by interface: its interface's,
    /// or those of the interfaces its pattern matches.
    fn read(
        &self,
        network: &Network,
    ) -> Result<BTreeMap<Interface, u64>, String> {
        let pick = |(received, transmitted): (u64, u64)| match network.direction
        {
            Direction::Receive => received,
            Direction::Transmit => transmitted,
        };
        let pattern = network.interface.as_str();
        if !is_glob(pattern) {
            let counters = self.stats.counters(&network.interface)?;
            return Ok(BTreeMap::from([
                (network.interface.clone(), pick(counters)),
            ]));
        }
        let matching: BTreeMap<Interface, u64> = self
            .stats
            .all_counters()?
            .into_iter()
            .filter(|(name, _)| glob_matches(pattern, name.as_str()))
            .map(|(name, counters)| (name, pick(counters)))
            .collect();
        match matching.len() {
            0 => Err(format!("no network interface matches {pattern}")),
            1 => Ok(matching),
            _ if network.sum => Ok(matching),
            _ => Err(format!(
                "interfaces {} match {pattern}; set sum_interfaces = true to add them up, or name one",
                matching
                    .keys()
                    .map(Interface::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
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
                && let Ok(counts) = self.read(network)
            {
                self.last
                    .insert((*network).clone(), (Instant::now(), counts));
                primed = true;
            }
        }
        primed
    }
    /// Mbit/s since each network's previous read, over the interfaces read
    /// both times. Networks read for the first time are read twice, `PRIME`
    /// apart; counters of networks not asked for are forgotten.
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
                    Ok(counts) => {
                        let now = Instant::now();
                        let rate = match self.last.get(*network) {
                            Some((at, before)) => {
                                rate(network, &counts, before, now - *at)
                            }
                            None => Err(format!(
                                "{network}: no earlier count to rate against"
                            )),
                        };
                        self.last.insert((*network).clone(), (now, counts));
                        rate
                    }
                };
                ((*network).clone(), rate)
            })
            .collect()
    }
}

/// Mbit/s over `elapsed` from the `before` counts to `counts`, of the
/// interfaces in both: one that appeared since counts from the next read.
fn rate(
    network: &Network,
    counts: &BTreeMap<Interface, u64>,
    before: &BTreeMap<Interface, u64>,
    elapsed: std::time::Duration,
) -> Result<SensorValue, String> {
    let mut bytes = 0u64;
    let mut compared = false;
    for (interface, count) in counts {
        let Some(earlier) = before.get(interface)
        else {
            continue;
        };
        if count < earlier {
            return Err(format!(
                "{network}: the byte counter of {} restarted; the rate resumes next tick",
                interface.as_str()
            ));
        }
        bytes = bytes.saturating_add(count - earlier);
        compared = true;
    }
    if !compared {
        return Err(format!("{network}: no earlier count to rate against"));
    }
    let seconds = elapsed.as_secs_f64();
    let mbits = bytes as f64 * 8.0 / 1e6 / seconds;
    SensorValue::try_make(mbits)
        .map_err(|_| format!("{network}: no rate over {seconds} s"))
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
