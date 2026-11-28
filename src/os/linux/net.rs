//! Network counters from sysfs and the default route from `/proc/net/route`.
use std::fs;
use std::path::PathBuf;

use crate::os::NetStats;
use crate::sensors::network::{
    Interface,
    default_interface,
};

/// The kernel's IPv4 routing table.
const ROUTES: &str = "/proc/net/route";

/// Interface byte counters under `<sysfs_root>/class/net`.
#[derive(Debug)]
pub(super) struct Sysfs {
    root: PathBuf,
}
impl Sysfs {
    pub(super) fn new(sysfs_root: PathBuf) -> Self {
        Self {
            root: sysfs_root.join("class/net"),
        }
    }
    fn read(
        &self,
        interface: &Interface,
        counter: &str,
    ) -> Result<u64, String> {
        let path = self
            .root
            .join(interface.as_str())
            .join("statistics")
            .join(counter);
        let text = fs::read_to_string(&path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        text.trim().parse().map_err(|_| {
            format!("{}: `{}` is not a byte count", path.display(), text.trim())
        })
    }
}
impl NetStats for Sysfs {
    fn counters(
        &self,
        interface: &Interface,
    ) -> Result<(u64, u64), String> {
        Ok((
            self.read(interface, "rx_bytes")?,
            self.read(interface, "tx_bytes")?,
        ))
    }
    fn default_route(&self) -> Result<Interface, String> {
        let routes = fs::read_to_string(ROUTES)
            .map_err(|error| format!("{ROUTES}: {error}"))?;
        default_interface(&routes)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::Sysfs;
    use crate::os::NetStats;
    use crate::sensors::network::Interface;

    #[test]
    fn counters_are_read_from_sysfs_statistics() {
        let root = std::env::temp_dir()
            .join(format!("vu1ctl-net-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let statistics = root.join("class/net/wlan0/statistics");
        fs::create_dir_all(&statistics).unwrap();
        fs::write(statistics.join("rx_bytes"), "2000\n").unwrap();
        fs::write(statistics.join("tx_bytes"), "1000\n").unwrap();
        let stats = Sysfs::new(root.clone());
        let wlan0 = Interface::try_from_str("wlan0").unwrap();
        assert_eq!(stats.counters(&wlan0), Ok((2000, 1000)));

        let missing = stats
            .counters(&Interface::try_from_str("eth9").unwrap())
            .unwrap_err();
        assert!(missing.contains("eth9"), "{missing}");

        fs::write(statistics.join("tx_bytes"), "many\n").unwrap();
        let garbage = stats.counters(&wlan0).unwrap_err();
        assert!(
            garbage.contains("tx_bytes")
                && garbage.contains("`many` is not a byte count"),
            "{garbage}"
        );
        let _ = fs::remove_dir_all(&root);
    }
}
