//! `vu1ctl`: the client commands, sensor streaming and demo show of the single
//! `vu1ctl` binary, the daemon runtime, RPC and client in [`server`], and the
//! hub serial layer in [`serial`].
pub mod args;
pub mod completion;
pub mod delivery;
pub mod demo;
pub mod install;
pub mod log_file;
pub mod os;
pub mod persist;
pub mod process;
pub mod sensors;
pub mod serial;
pub mod server;
pub mod zip;
