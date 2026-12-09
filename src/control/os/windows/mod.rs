//! Windows host: protected-DACL private files, Known Folders, a console
//! control handler and a cancellable stdin reader thread.
mod dirs;
mod fs;
mod signals;
mod stdin;

/// Every capability of this crate on Windows.
#[derive(Clone, Copy, Debug, Default)]
pub struct Host;
