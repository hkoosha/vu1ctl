//! macOS host: every capability comes from the shared Unix implementation
//! (`os/unix`), with XDG directories rather than `~/Library` (a CLI and
//! daemon, not an app bundle; launchd plists name their paths anyway).

/// Every capability of this crate on macOS.
#[derive(Clone, Copy, Debug, Default)]
pub struct Host;
