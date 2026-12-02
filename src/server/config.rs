#![allow(
    clippy::manual_range_contains,
    reason = "typekin's duration serde modules check their domain bounds by hand"
)]

use std::io;
use std::net::SocketAddr;
use std::path::{
    Path,
    PathBuf,
};
use std::time::Duration;

use serde::{
    Deserialize,
    Serialize,
};

use crate::serial::controller::{
    ControllerConfig,
    QueueCapacity,
    RetainedResults,
};
use crate::serial::os::SerialPorts;
use crate::serial::transport::SerialPortPath;
use crate::server::os::{
    self,
    LocalSockets,
    UserDirs,
};
use crate::server::rpc::RpcError;
use crate::server::store::{
    StoreCapacity,
    store_capacity,
};

/// A configured duration: whole milliseconds, 1 ms to 5 minutes. Fields keep
/// a plain `Duration` and read and write it through `config_millis_serde`.
#[typekin::duration(
    unit = millis,
    domain = 1..=300_000,
    error = ConfigMillisError,
    with = serde,
)]
pub struct ConfigMillis(Duration);
/// Concurrent TCP/Unix connections served.
#[typekin::limit(domain = 1..=1024, error = ConnectionLimitError, with = serde)]
pub struct ConnectionLimit(usize);
/// Open stream sessions.
#[typekin::limit(domain = 1..=4096, error = SessionLimitError, with = serde)]
pub struct SessionLimit(usize);
/// Bytes of HTTP request line and headers read per request.
#[typekin::limit(
    domain = 1024..=65_536,
    error = HeaderLimitError,
    with = serde,
)]
pub struct HeaderLimit(usize);
/// Bytes of HTTP request body accepted.
#[typekin::limit(
    domain = 1024..=8_388_608,
    error = BodyLimitError,
    with = serde,
)]
pub struct BodyLimit(usize);
/// Serial-owner command queue size; within the controller's `QueueCapacity`.
#[typekin::limit(domain = 1..=1024, error = SerialCapacityError, with = serde)]
pub struct SerialCapacity(usize);
/// Finished delivery results kept for lookup; within the controller's
/// `RetainedResults`.
#[typekin::limit(
    domain = 1..=65_536,
    error = DeliveryRetentionError,
    with = serde,
)]
pub struct DeliveryRetention(usize);
/// Runs after `parsed` admitted `value` as a `SocketAddr`.
fn has_port(value: &str) -> bool {
    value
        .parse::<SocketAddr>()
        .is_ok_and(|address| address.port() != 0)
}
/// Listener address: an IP address and a nonzero port.
#[typekin::text(
    parsed = SocketAddr,
    valid = has_port,
    error = BindAddressError,
    with = serde,
)]
pub struct BindAddress(String);

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub tcp_bind: BindAddress,
    pub udp_bind: Option<BindAddress>,
    pub unix_socket: Option<PathBuf>,
    /// Unset until configured; `validate` rejects a config without one.
    pub serial_port: Option<SerialPortPath>,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    pub allow_remote_udp: bool,
    pub max_connections: ConnectionLimit,
    pub max_sessions: SessionLimit,
    #[serde(rename = "io_timeout_ms", with = "config_millis_serde")]
    pub io_timeout: Duration,
    #[serde(rename = "idle_timeout_ms", with = "config_millis_serde")]
    pub idle_timeout: Duration,
    #[serde(rename = "keepalive_ms", with = "config_millis_serde")]
    pub keepalive_interval: Duration,
    #[serde(rename = "delivery_timeout_ms", with = "config_millis_serde")]
    pub delivery_timeout: Duration,
    pub max_header_bytes: HeaderLimit,
    pub max_body_bytes: BodyLimit,
    #[serde(rename = "update_interval_ms", with = "config_millis_serde")]
    pub update_interval: Duration,
    #[serde(rename = "serial_reply_timeout_ms", with = "config_millis_serde")]
    pub serial_reply_timeout: Duration,
    #[serde(
        rename = "serial_command_reply_timeout_ms",
        with = "config_millis_serde"
    )]
    pub serial_command_reply_timeout: Duration,
    #[serde(
        rename = "serial_operation_timeout_ms",
        with = "config_millis_serde"
    )]
    pub serial_operation_timeout: Duration,
    #[serde(rename = "serial_write_timeout_ms", with = "config_millis_serde")]
    pub serial_write_timeout: Duration,
    #[serde(rename = "retry_initial_ms", with = "config_millis_serde")]
    pub retry_initial: Duration,
    #[serde(rename = "retry_max_ms", with = "config_millis_serde")]
    pub retry_max: Duration,
    pub serial_capacity: SerialCapacity,
    pub delivery_result_capacity: DeliveryRetention,
    pub store_capacity: StoreCapacity,
    #[serde(rename = "store_timeout_ms", with = "config_millis_serde")]
    pub store_timeout: Duration,
    /// Provision at startup so dials that lost their bus address come back online.
    pub startup_provision: bool,
    #[serde(rename = "startup_timeout_ms", with = "config_millis_serde")]
    pub startup_timeout: Duration,
    #[serde(rename = "shutdown_timeout_ms", with = "config_millis_serde")]
    pub shutdown_timeout: Duration,
    /// CLI only: commands given neither `--target` nor `--auto-serial` use
    /// the single attached hub directly, as with `--auto-serial`. The daemon
    /// ignores it.
    pub auto_serial: bool,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            tcp_bind: BindAddress::try_from_str("127.0.0.1:5340")
                .expect("the default TCP bind is a loopback address and port"),
            udp_bind: None,
            unix_socket: None,
            serial_port: None,
            tls_cert: None,
            tls_key: None,
            allow_remote_udp: false,
            max_connections: connection_limit!(32),
            max_sessions: session_limit!(64),
            io_timeout: Duration::from_secs(1),
            idle_timeout: Duration::from_secs(30),
            keepalive_interval: Duration::from_secs(5),
            delivery_timeout: Duration::from_secs(10),
            max_header_bytes: header_limit!(16_384),
            max_body_bytes: body_limit!(8_388_608),
            update_interval: Duration::from_millis(200),
            serial_reply_timeout: Duration::from_millis(500),
            serial_command_reply_timeout: Duration::from_secs(5),
            serial_operation_timeout: Duration::from_secs(10),
            store_capacity: store_capacity!(32),
            store_timeout: Duration::from_secs(10),
            serial_write_timeout: Duration::from_secs(1),
            retry_initial: Duration::from_secs(1),
            retry_max: Duration::from_secs(30),
            serial_capacity: serial_capacity!(64),
            delivery_result_capacity: delivery_retention!(1024),
            startup_provision: true,
            startup_timeout: Duration::from_secs(120),
            shutdown_timeout: Duration::from_secs(15),
            auto_serial: false,
        }
    }
}
fn invalid(message: impl Into<String>) -> RpcError {
    RpcError {
        code: "configuration".into(),
        message: message.into(),
        details: None,
    }
}
impl Config {
    /// The `[daemon]` table of the `vu1.toml` at `path`, validated for the
    /// daemon: the defaults where it leaves keys out, but it must name
    /// `serial_port`.
    pub fn load(path: &Path) -> Result<Self, RpcError> {
        if !path.is_absolute() {
            return Err(invalid("config path must be absolute"));
        }
        let config = Self::parse_file(path)?;
        config.validate().map_err(|e| {
            invalid(format!("{}: [daemon] {}", path.display(), e.message))
        })?;
        Ok(config)
    }
    /// Whether CLI commands given no target default to `--auto-serial`: the
    /// `[daemon]` `auto_serial` of the `vu1.toml` at `path`, false when there
    /// is no file. Only the table's syntax and values are checked, not what
    /// the daemon needs (`serial_port`): a CLI without a daemon has none.
    pub fn auto_serial_default(path: &Path) -> Result<bool, RpcError> {
        match std::fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            _ => Ok(Self::parse_file(path)?.auto_serial),
        }
    }
    fn parse_file(path: &Path) -> Result<Self, RpcError> {
        let bytes = crate::server::store::read_bounded(
            path,
            crate::sensors::config::MAX_FILE_BYTES,
        )
        .map_err(|error| invalid(error.message))?;
        let source = std::str::from_utf8(&bytes)
            .map_err(|e| invalid(format!("{}: {e}", path.display())))?;
        Self::parse(source)
            .map_err(|e| invalid(format!("{}: {}", path.display(), e.message)))
    }
    /// The settings of the `[daemon]` table of vu1.toml text, its syntax and
    /// values checked (errors show the line); the defaults without one. The
    /// rest of the file is left to the sensors configuration.
    pub fn parse(text: &str) -> Result<Self, RpcError> {
        #[derive(Deserialize)]
        struct File {
            #[serde(default)]
            daemon: Config,
        }
        toml::from_str::<File>(text)
            .map(|file| file.daemon)
            .map_err(|e| invalid(e.to_string().trim_end().to_owned()))
    }
    /// The configured serial device, as this OS names serial ports (an
    /// absolute device path on Unix, `COMn` on Windows).
    pub fn serial_device(&self) -> Result<SerialPortPath, RpcError> {
        let serial = crate::serial::os::host();
        self.serial_port
            .as_ref()
            .and_then(|port| serial.parse_name(port.as_str()))
            .ok_or_else(|| {
                invalid(format!("serial_port must be {}", serial.name_hint()))
            })
    }
    pub fn validate(&self) -> Result<(), RpcError> {
        let tcp = self.tcp_bind.parsed();
        let udp = self.udp_bind.as_ref().unwrap_or(&self.tcp_bind).parsed();
        self.serial_device()?;
        if self.unix_socket.is_some()
            && let Some(reason) = os::host().unsupported()
        {
            return Err(invalid(format!("unix_socket: {reason}")));
        }
        if self.tls_cert.is_some() != self.tls_key.is_some() {
            return Err(invalid(
                "tls_cert and tls_key must be configured together",
            ));
        }
        if self.tls_cert.is_some() && !cfg!(feature = "tls") {
            return Err(invalid(
                "TLS configuration requires building vu1-server with --features tls",
            ));
        }
        if !tcp.ip().is_loopback() && self.tls_cert.is_none() {
            return Err(invalid(
                "non-loopback TCP binding requires TLS and --features tls",
            ));
        }
        if !udp.ip().is_loopback() && !self.allow_remote_udp {
            return Err(invalid(
                "non-loopback UDP requires allow_remote_udp = true; UDP is unauthenticated and unencrypted",
            ));
        }
        for path in [
            &self.unix_socket,
            &self.tls_cert,
            &self.tls_key,
        ]
        .into_iter()
        .flatten()
        {
            if !path.is_absolute() {
                return Err(invalid(format!(
                    "{} must be an absolute path",
                    path.display()
                )));
            }
        }
        // Loading already bounds these; a `Config` built in code is not.
        for (name, duration) in [
            ("io_timeout_ms", self.io_timeout),
            ("idle_timeout_ms", self.idle_timeout),
            ("keepalive_ms", self.keepalive_interval),
            ("delivery_timeout_ms", self.delivery_timeout),
            ("update_interval_ms", self.update_interval),
            ("serial_reply_timeout_ms", self.serial_reply_timeout),
            (
                "serial_command_reply_timeout_ms",
                self.serial_command_reply_timeout,
            ),
            ("serial_operation_timeout_ms", self.serial_operation_timeout),
            ("serial_write_timeout_ms", self.serial_write_timeout),
            ("retry_initial_ms", self.retry_initial),
            ("retry_max_ms", self.retry_max),
            ("store_timeout_ms", self.store_timeout),
            ("startup_timeout_ms", self.startup_timeout),
            ("shutdown_timeout_ms", self.shutdown_timeout),
        ] {
            ConfigMillis::try_make(duration)
                .map_err(|e| invalid(format!("{name}: {e}")))?;
        }
        if self.retry_max < self.retry_initial {
            return Err(invalid(
                "retry_max_ms must be at least retry_initial_ms",
            ));
        }
        if self.keepalive_interval >= self.idle_timeout {
            return Err(invalid(
                "keepalive_ms must be less than idle_timeout_ms",
            ));
        }
        Ok(())
    }
    pub fn controller_config(&self) -> Result<ControllerConfig, RpcError> {
        // Both server ranges lie inside the controller's, so neither fails.
        let capacity = QueueCapacity::try_make(self.serial_capacity.raw())
            .map_err(|e| invalid(format!("serial_capacity: {e}")))?;
        let retained_results =
            RetainedResults::try_make(self.delivery_result_capacity.raw())
                .map_err(|e| {
                    invalid(format!("delivery_result_capacity: {e}"))
                })?;
        Ok(ControllerConfig {
            update_interval: self.update_interval,
            reply_timeout: self.serial_reply_timeout,
            command_reply_timeout: self.serial_command_reply_timeout,
            operation_timeout: self.serial_operation_timeout,
            write_timeout: self.serial_write_timeout,
            retry_initial: self.retry_initial,
            retry_max: self.retry_max,
            capacity,
            retained_results,
            ..Default::default()
        })
    }
}
/// The per-user `vu1` configuration directory (`UserDirs::config_dir`).
pub fn default_config_dir() -> Result<PathBuf, RpcError> {
    os::host().config_dir().map_err(invalid)
}
/// Configuration file `name`: in the user's configuration directory when it
/// exists there, else in the machine-wide one (`/etc/vu1` on Linux).
pub fn default_file(name: &str) -> Result<PathBuf, RpcError> {
    let host = os::host();
    let machine = host.machine_config_dir().map_err(invalid)?;
    Ok(user_or_machine(host.config_dir().ok(), machine, name))
}
/// `user/name` when that exists (even as a dangling symlink, which then
/// fails to read), else `machine/name`.
fn user_or_machine(
    user: Option<PathBuf>,
    machine: PathBuf,
    name: &str,
) -> PathBuf {
    user.map(|dir| dir.join(name))
        .filter(|path| std::fs::symlink_metadata(path).is_ok())
        .unwrap_or_else(|| machine.join(name))
}
pub fn default_state_dir() -> Result<PathBuf, RpcError> {
    os::host().state_dir().map_err(invalid)
}

#[cfg(test)]
mod tests {
    use super::user_or_machine;

    #[test]
    fn the_file_comes_from_the_user_directory_only_when_it_exists_there() {
        let root = std::env::temp_dir()
            .join(format!("vu1-config-dirs-{}", std::process::id()));
        let (user, machine) = (root.join("user"), root.join("machine"));
        std::fs::create_dir_all(&user).unwrap();
        let resolve =
            || user_or_machine(Some(user.clone()), machine.clone(), "vu1.toml");
        assert_eq!(resolve(), machine.join("vu1.toml"));
        std::fs::write(user.join("vu1.toml"), "").unwrap();
        assert_eq!(resolve(), user.join("vu1.toml"));
        assert_eq!(
            user_or_machine(None, machine.clone(), "vu1.toml"),
            machine.join("vu1.toml")
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
