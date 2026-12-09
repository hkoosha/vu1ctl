//! `vu1ctl`: the client commands, sensor streaming and demo show of the single
//! `vu1ctl` binary, the direct hub runtime (requests, file storage and OS
//! boundary) in [`control`], and the hub serial layer in [`serial`].
pub mod args;
pub mod completion;
pub mod control;
pub mod demo;
pub mod install;
pub mod log_file;
pub mod os;
pub mod persist;
pub mod process;
pub mod sensors;
pub mod serial;
pub mod zip;
