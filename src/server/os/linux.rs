//! Linux host: every capability comes from the shared Unix implementation
//! (`os/unix`), with XDG directories.

/// Every capability of this crate on Linux.
#[derive(Clone, Copy, Debug, Default)]
pub struct Host;
impl Host {
    /// Machine-wide configuration, where `install` puts it.
    pub(super) const MACHINE_CONFIG_DIR: &str = "/etc/vu1";
}
