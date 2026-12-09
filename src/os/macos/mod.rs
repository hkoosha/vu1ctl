//! The macOS host: Unix process groups, AppleSMC sensors, routing-socket
//! network counters, Mach host CPU times and the launchd installer.
mod cpu;
mod install;
mod net;
mod smc;

use std::io;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use serde_json::Value;

use super::{
    CpuStats,
    HardwareSensors,
    NetStats,
    Processes,
    SensorBackend,
    ServiceHost,
    ServiceInstaller,
    Spawned,
};
use crate::control::os::Stop;
use crate::control::rpc::RpcError;
use crate::install::{
    Options,
    ServiceAction,
};
use crate::sensors::config::{
    Config,
    SourceKey,
    SourceKind,
};

/// Every capability of this crate on macOS.
#[derive(Clone, Copy, Debug, Default)]
pub struct Host;

impl Processes for Host {
    fn spawn_tree(
        &self,
        command: Command,
    ) -> io::Result<Spawned> {
        super::unix::spawn_tree(command)
    }
    fn find_executable(
        &self,
        name: &str,
    ) -> Option<PathBuf> {
        super::unix::find_executable(name)
    }
}

impl HardwareSensors for Host {
    fn sources(&self) -> &'static [SourceKind] {
        &[SourceKind::Smc]
    }
    fn accepts(
        &self,
        _key: SourceKey,
    ) -> bool {
        false
    }
    fn backend(
        &self,
        kind: SourceKind,
        _config: &Config,
    ) -> Result<Box<dyn SensorBackend>, RpcError> {
        match kind {
            SourceKind::Smc => Ok(Box::new(smc::Smc::default())),
            _ => Err(RpcError::new(
                "sensor_source",
                "macOS offers only the `smc` sensor source",
            )),
        }
    }
    fn net_stats(
        &self,
        _config: &Config,
    ) -> Box<dyn NetStats> {
        Box::new(net::RoutingSocket)
    }
    fn cpu_stats(&self) -> Box<dyn CpuStats> {
        Box::new(cpu::MachHost::new())
    }
    fn valid_interface(
        &self,
        name: &str,
    ) -> bool {
        super::unix::valid_interface(name)
    }
}

impl ServiceHost for Host {
    fn run(
        &self,
        _name: &str,
        _stop: &Stop,
        _stop_wait: Duration,
        body: Box<dyn FnOnce() -> u8 + Send>,
    ) -> Result<u8, RpcError> {
        super::unix::run_service(body)
    }
}

impl ServiceInstaller for Host {
    fn install(
        &self,
        options: &Options,
    ) -> Result<Value, RpcError> {
        install::install(options)
    }
    fn uninstall(&self) -> Result<Value, RpcError> {
        install::uninstall()
    }
    fn status(&self) -> Result<Value, RpcError> {
        install::status()
    }
    fn control(
        &self,
        action: ServiceAction,
    ) -> Result<Value, RpcError> {
        install::control(action)
    }
    fn set_arguments(
        &self,
        arguments: &[String],
    ) -> Result<Value, RpcError> {
        install::set_arguments(arguments)
    }
    fn logs(
        &self,
        lines: Option<usize>,
        follow: bool,
    ) -> Result<(), RpcError> {
        crate::log_file::print(
            std::path::Path::new(install::LOG),
            lines,
            follow,
        )
    }
    fn service_name(&self) -> Option<&'static str> {
        None
    }
}
