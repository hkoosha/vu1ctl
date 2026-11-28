//! `vu1ctl install`/`uninstall` on Linux: the systemd unit `vu1.service`,
//! which runs `vu1ctl sensors run` directly on the hub's serial port (no
//! daemon) with its configuration from `/etc/vu1/vu1.toml`.
//!
//! Only files are written; systemd is not touched. The unit names `vu1ctl`
//! without a directory, so systemd finds it on its executable search path at
//! start. It runs as a transient account (`DynamicUser=`) that joins only
//! the serial port's group, without any capability, for itself or anything
//! it starts, in a sandbox. Only root can change the configuration: whoever
//! can could have the service execute commands.
use std::ffi::CStr;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use serde_json::{
    Value,
    json,
};

use crate::install;
use crate::install::Options;
use crate::os::unix::install::{
    PROGRAM,
    directory,
    ensure_file,
    hub_args,
    put,
    remove,
    require_machine_scope,
    storage,
};
use crate::server::rpc::RpcError;
use crate::server::target::Target;

const CONFIG_DIR: &str = "/etc/vu1";
const SENSORS_CONFIG: &str = "/etc/vu1/vu1.toml";
const UNIT: &str = "/etc/systemd/system/vu1.service";

/// `word` as one `ExecStart=` argument: `%` and `$` escaped from expansion,
/// quoted when it holds anything but plain path characters.
fn exec_word(word: &str) -> String {
    let escaped = word.replace('%', "%%").replace('$', "$$");
    if escaped
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/_.:+,=@%$-".contains(&b))
    {
        escaped
    }
    else {
        format!("\"{}\"", escaped.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

fn unit(
    command: &str,
    serial_group: &str,
) -> String {
    format!(
        "\
# Created by `vu1ctl install`; running it again overwrites this file.
[Unit]
Description=VU1 dials showing hardware sensors
After=local-fs.target

[Service]
Type=exec
# Found on systemd's executable search path, e.g. /usr/local/bin/vu1ctl.
ExecStart={command}
# A transient account that may open the serial port through its group.
DynamicUser=yes
SupplementaryGroups={serial_group}
UMask=0077
Restart=on-failure
RestartSec=5
TimeoutStopSec=20
# No capabilities, for the service and anything it starts.
CapabilityBoundingSet=
AmbientCapabilities=
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectKernelLogs=yes
ProtectControlGroups=yes
ProtectHostname=yes
RestrictNamespaces=yes
RestrictRealtime=yes
RestrictSUIDSGID=yes
LockPersonality=yes
SystemCallArchitectures=native
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK
# No ProtectClock=: it would close device access for commands in vu1.toml.

[Install]
WantedBy=multi-user.target
"
    )
}

/// The group that may read and write `device`: the one the service joins.
fn device_group(device: &str) -> Result<String, RpcError> {
    let metadata =
        fs::metadata(device).map_err(|e| storage(Path::new(device), e))?;
    if metadata.gid() == 0 || metadata.mode() & 0o060 != 0o060 {
        return Err(RpcError::new(
            "service",
            format!(
                "{device} is not read-write for a group other than root; give it one (a udev rule) and run install again"
            ),
        ));
    }
    // SAFETY: `getgrgid` returns null or a record that stays valid until the
    // next group lookup; the name is copied out before any other call.
    let name = unsafe {
        let entry = libc::getgrgid(metadata.gid());
        (!entry.is_null()).then(|| {
            CStr::from_ptr((*entry).gr_name)
                .to_string_lossy()
                .into_owned()
        })
    };
    name.ok_or_else(|| {
        RpcError::new(
            "service",
            format!("{device}: group {} has no name", metadata.gid()),
        )
    })
}

pub(super) fn install(options: &Options) -> Result<Value, RpcError> {
    require_machine_scope(options)?;
    // Everything that can fail without side effects comes first.
    let hub_args = hub_args(options)?;
    let device = match &options.serial_port {
        Some(port) => port.clone(),
        None => match Target::auto_serial() {
            Ok(Target::Serial(identity)) => identity.name().as_str().to_owned(),
            Ok(_) => unreachable!("auto_serial selects a serial target"),
            Err(error) => {
                return Err(RpcError::new(
                    error.code,
                    format!(
                        "{}: connect the hub, or pass --serial-port, so install can find the group that may open it",
                        error.message
                    ),
                ));
            }
        },
    };
    let serial_group = device_group(&device)?;
    let command = std::iter::once(PROGRAM)
        .chain(hub_args.iter().map(String::as_str))
        .chain([
            "sensors",
            "--config",
            SENSORS_CONFIG,
            "run",
        ])
        .map(exec_word)
        .collect::<Vec<_>>()
        .join(" ");

    directory(Path::new(CONFIG_DIR), 0o755)?;
    let created: Vec<_> =
        ensure_file(Path::new(SENSORS_CONFIG), install::SENSORS_CONFIG, 0o644)?
            .then_some(SENSORS_CONFIG)
            .into_iter()
            .collect();
    put(Path::new(UNIT), &unit(&command, &serial_group), 0o644)?;

    Ok(json!({
        "sensors_config": SENSORS_CONFIG,
        "created": created,
        "services": [{"name": "vu1", "state": format!("installed {UNIT}")}],
        "notes": [
            format!("Installed {UNIT}: it runs `{command}` directly on the hub (no daemon) as a transient account in group {serial_group}, and expects `{PROGRAM}` on systemd's executable search path (e.g. /usr/local/bin) when it starts."),
            format!("Its configuration is {SENSORS_CONFIG}, which only root can change; `vu1ctl sensors --config {SENSORS_CONFIG} preset` (or `bind`) edits it and the running service picks that up."),
            "Run `systemctl daemon-reload` before the unit can be used; enabling and starting it are up to you (`systemctl enable --now vu1.service`).".to_owned(),
        ],
    }))
}

pub(super) fn uninstall() -> Result<Value, RpcError> {
    let removed = remove(Path::new(UNIT))?;
    Ok(json!({
        "services": [{
            "name": "vu1",
            "state": if removed { format!("removed {UNIT}") } else { "not installed".to_owned() },
        }],
        "notes": [
            "Run `systemctl daemon-reload`; a vu1.service still running keeps running until stopped (`systemctl disable --now vu1.service` before uninstalling avoids that).",
            format!("{CONFIG_DIR} was kept."),
        ],
    }))
}
