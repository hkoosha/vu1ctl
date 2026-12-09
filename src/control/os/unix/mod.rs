//! The capabilities Linux and macOS share, implemented for this OS's `Host`:
//! POSIX files, signals, `poll`-based stdin and XDG directories.
mod dirs;
mod fs;
mod signals;
mod stdin;
