//! The Linux host: the shared Unix code plus lm-sensors, hwmon, sysfs
//! network counters, `/proc/stat` CPU times and the systemd installer.
mod cpu;
mod hwmon;
mod install;
mod lmsensors;
mod net;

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
    unix,
};
use crate::control::error::CommandError;
use crate::control::os::Stop;
use crate::install::{
    Options,
    ServiceAction,
};
use crate::sensors::config::{
    Config,
    SourceKey,
    SourceKind,
    unavailable,
};

pub struct Host;

impl Processes for Host {
    fn spawn_tree(
        &self,
        command: Command,
    ) -> io::Result<Spawned> {
        unix::spawn_tree(command)
    }
    fn find_executable(
        &self,
        name: &str,
    ) -> Option<PathBuf> {
        unix::find_executable(name)
    }
}

impl HardwareSensors for Host {
    fn sources(&self) -> &'static [SourceKind] {
        &[
            SourceKind::Sensors,
            SourceKind::Hwmon,
        ]
    }
    fn accepts(
        &self,
        key: SourceKey,
    ) -> bool {
        matches!(key, SourceKey::SensorsCommand | SourceKey::SysfsRoot)
    }
    fn backend(
        &self,
        kind: SourceKind,
        config: &Config,
    ) -> Result<Box<dyn SensorBackend>, CommandError> {
        match kind {
            SourceKind::Sensors => Ok(Box::new(lmsensors::SensorsCommand {
                program: config.sensors_command.clone(),
                timeout: config.command_timeout(),
            })),
            SourceKind::Hwmon => {
                Ok(Box::new(hwmon::Hwmon::new(config.sysfs_root.clone())))
            }
            SourceKind::Smc | SourceKind::Windows | SourceKind::Lhm => {
                Err(CommandError::validation(unavailable(kind)))
            }
        }
    }
    fn net_stats(
        &self,
        config: &Config,
    ) -> Box<dyn NetStats> {
        Box::new(net::Sysfs::new(config.sysfs_root.clone()))
    }
    fn cpu_stats(&self) -> Box<dyn CpuStats> {
        Box::new(cpu::ProcStat)
    }
    fn valid_interface(
        &self,
        name: &str,
    ) -> bool {
        unix::valid_interface(name)
    }
}

impl ServiceHost for Host {
    fn run(
        &self,
        _name: &str,
        _stop: &Stop,
        _stop_wait: Duration,
        body: Box<dyn FnOnce() -> u8 + Send>,
    ) -> Result<u8, CommandError> {
        unix::run_service(body)
    }
}

impl ServiceInstaller for Host {
    fn install(
        &self,
        options: &Options,
    ) -> Result<Value, CommandError> {
        install::install(options)
    }
    fn uninstall(&self) -> Result<Value, CommandError> {
        install::uninstall()
    }
    fn status(&self) -> Result<Value, CommandError> {
        install::status()
    }
    fn control(
        &self,
        action: ServiceAction,
    ) -> Result<Value, CommandError> {
        install::control(action)
    }
    fn set_arguments(
        &self,
        arguments: &[String],
    ) -> Result<Value, CommandError> {
        install::set_arguments(arguments)
    }
    fn logs(
        &self,
        lines: Option<usize>,
        follow: bool,
    ) -> Result<(), CommandError> {
        install::logs(lines, follow)
    }
    fn service_name(&self) -> Option<&'static str> {
        None
    }
}
