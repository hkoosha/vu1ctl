use std::fs;
use std::path::{
    MAIN_SEPARATOR,
    Path,
    PathBuf,
};

use crate::serial::os::{
    PortIdentity,
    SerialPorts,
};
use crate::server::os::{
    self,
    LocalSockets,
};
use crate::server::rpc::RpcError;

/// TCP/UDP port of a server target; port 0 never names a server.
#[typekin::nominal(domain = 1.., with = [from_str, display, self_friend_rel])]
pub struct Port(u16);
pub const DEFAULT_PORT: Port = port!(5340);
fn is_hostname(host: &str) -> bool {
    host.len() <= 253
        && host.is_ascii()
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}
fn is_host(host: &str) -> bool {
    host.parse::<std::net::IpAddr>().is_ok() || is_hostname(host)
}
/// Server host: an IP address (IPv6 without brackets) or a DNS hostname of
/// 1–63-byte ASCII letter/digit/'-' labels, at most 253 bytes.
#[typekin::text(valid = is_host)]
pub struct Host(String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Tcp { host: Host, port: Port },
    Http { host: Host, port: Port, tls: bool },
    Udp { host: Host, port: Port },
    Unix(PathBuf),
    Serial(PortIdentity),
}

impl Target {
    pub fn parse(value: Option<&str>) -> Result<Self, RpcError> {
        let Some(value) = value
        else {
            return Ok(Self::Tcp {
                host: parse_host("localhost")?,
                port: DEFAULT_PORT,
            });
        };
        if value.is_empty() || value.trim() != value {
            return Err(RpcError::validation(
                "target is empty or contains surrounding whitespace",
            ));
        }
        if let Some((scheme, authority)) = value.split_once("://") {
            let (host, port) = parse_address(authority)?;
            return match scheme {
                "http" => Ok(Self::Http {
                    host,
                    port,
                    tls: false,
                }),
                "https" => Ok(Self::Http {
                    host,
                    port,
                    tls: true,
                }),
                "udp" => Ok(Self::Udp { host, port }),
                _ => Err(RpcError::validation("unsupported target scheme")),
            };
        }
        if let Some(target) = parse_local(value)? {
            return Ok(target);
        }
        let (host, port) = parse_address(value)?;
        Ok(Self::Tcp { host, port })
    }

    /// `--auto-serial`, or `auto_serial = true` in vu1.toml's `[daemon]` for commands
    /// given no target: the only USB discovery the CLI performs, never a
    /// fallback for a failed target.
    pub fn auto_serial() -> Result<Self, RpcError> {
        let port = crate::serial::transport::find_hub_port()
            .map_err(crate::server::service::hardware)?;
        identify(&port).map(Self::Serial)
    }

    pub fn revalidate(&self) -> Result<(), RpcError> {
        let same = match self {
            Self::Unix(path) => {
                os::host().socket_at(path).map_err(stat_error)?.as_ref()
                    == Some(path)
            }
            Self::Serial(identity) => identify(identity.name())? == *identity,
            _ => true,
        };
        if same {
            Ok(())
        }
        else {
            Err(RpcError::validation(
                "target identity changed since classification",
            ))
        }
    }
}

fn parse_address(authority: &str) -> Result<(Host, Port), RpcError> {
    if authority.is_empty()
        || authority.chars().any(|c| {
            c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#' | '@')
        })
    {
        return Err(RpcError::validation(
            "expected a hostname or IP address with an optional port, without a URI path",
        ));
    }
    if authority.parse::<std::net::Ipv6Addr>().is_ok() {
        return Ok((parse_host(authority)?, DEFAULT_PORT));
    }
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (host, suffix) = rest
            .split_once(']')
            .ok_or_else(|| RpcError::validation("unterminated IPv6 address"))?;
        host.parse::<std::net::Ipv6Addr>()
            .map_err(|_| RpcError::validation("invalid IPv6 address"))?;
        let port = if suffix.is_empty() {
            DEFAULT_PORT
        }
        else {
            parse_port(suffix.strip_prefix(':').ok_or_else(|| {
                RpcError::validation("unexpected characters after IPv6 address")
            })?)?
        };
        (host, port)
    }
    else {
        if authority.contains('[')
            || authority.contains(']')
            || authority.matches(':').count() > 1
        {
            return Err(RpcError::validation(
                "invalid IPv6 address; bracket IPv6 when specifying a port",
            ));
        }
        match authority.split_once(':') {
            Some((host, port)) => (host, parse_port(port)?),
            None => (authority, DEFAULT_PORT),
        }
    };
    Ok((parse_host(host)?, port))
}
fn parse_host(host: &str) -> Result<Host, RpcError> {
    Host::try_from_str(host)
        .map_err(|()| RpcError::validation("invalid hostname"))
}
fn parse_port(value: &str) -> Result<Port, RpcError> {
    // `u16::from_str` also accepts a leading '+'.
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(RpcError::validation(
            "port must be an integer in 1..65535",
        ));
    }
    value
        .parse()
        .map_err(|()| RpcError::validation("port must be in 1..65535"))
}

fn stat_error(error: std::io::Error) -> RpcError {
    RpcError::new("target_stat", error.to_string())
}
/// Text that can only mean a filesystem path, never a hostname: absolute,
/// relative to `.`, or with a path separator.
fn path_shaped(value: &str) -> bool {
    Path::new(value).is_absolute()
        || value.starts_with('.')
        || value.contains('/')
        || value.contains(MAIN_SEPARATOR)
}
/// A local socket or serial port named by `value`, `None` when `value` names
/// neither and is no path either (a hostname then). An existing filesystem
/// entry, even a dangling symlink, is always a path.
fn parse_local(value: &str) -> Result<Option<Target>, RpcError> {
    let path = Path::new(value);
    let serial = crate::serial::os::host();
    if let Some(name) = serial.parse_name(value) {
        if let Some(socket) = os::host().socket_at(path).map_err(stat_error)? {
            return Ok(Some(Target::Unix(socket)));
        }
        return identify(&name).map(|identity| Some(Target::Serial(identity)));
    }
    // Text that is no valid file name here (Windows: `host:port`) is no path.
    let exists = match fs::symlink_metadata(path) {
        Ok(_) => true,
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                || !path_shaped(value) =>
        {
            false
        }
        Err(error) => return Err(stat_error(error)),
    };
    if !exists && !path_shaped(value) {
        return Ok(None);
    }
    if let Some(socket) = os::host().socket_at(path).map_err(stat_error)? {
        return Ok(Some(Target::Unix(socket)));
    }
    // A relative path names the port by its absolute form.
    let absolute = std::path::absolute(path).map_err(stat_error)?;
    match absolute.to_str().and_then(|text| serial.parse_name(text)) {
        Some(name) => {
            identify(&name).map(|identity| Some(Target::Serial(identity)))
        }
        None if !exists => {
            Err(RpcError::validation("target path does not exist"))
        }
        None => Err(RpcError::validation(format!(
            "path is not a local socket or a serial port (expected {})",
            serial.name_hint()
        ))),
    }
}
/// `name` proven to be a serial port, with errors in target terms.
fn identify(
    name: &crate::serial::transport::SerialPortPath
) -> Result<PortIdentity, RpcError> {
    crate::serial::os::host()
        .identify(name)
        .map_err(|error| match error {
            crate::serial::Error::InvalidInput(message) => {
                RpcError::validation(message)
            }
            crate::serial::Error::PortBusy(_) => {
                RpcError::new("port_busy", error.to_string())
            }
            error => RpcError::new("target_stat", error.to_string()),
        })
}
