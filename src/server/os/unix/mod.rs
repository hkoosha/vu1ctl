//! The capabilities Linux and macOS share, implemented for this OS's `Host`:
//! POSIX files, signals, `poll`-based stdin, AF_UNIX sockets and XDG
//! directories.
mod dirs;
mod fs;
mod signals;
mod socket;
mod stdin;
