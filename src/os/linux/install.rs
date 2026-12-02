//! `vu1ctl install`/`uninstall`/`service` on Linux: the systemd unit
//! `vu1.service`, which runs `vu1ctl sensors run` directly on the hub's
//! serial port (no daemon) with its configuration from `/etc/vu1/vu1.toml`.
//!
//! `install` only writes files; `service` runs `systemctl`. The unit names
//! `vu1ctl` without a directory, so systemd finds it on its executable search
//! path at start. It runs as a transient account (`DynamicUser=`) that joins
//! only the serial port's group, without any capability, for itself or
//! anything it starts, in a sandbox. Only root can change the configuration:
//! whoever can could have the service execute commands.
use std::collections::BTreeMap;
use std::ffi::CStr;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Command;

use serde_json::{
    Value,
    json,
};

use crate::install;
use crate::install::{
    Options,
    ServiceAction,
};
use crate::os::unix::install::{
    PROGRAM,
    directory,
    ensure_file,
    hub_args,
    put,
    query,
    remove,
    require_installed,
    require_machine_scope,
    run,
    storage,
    succeeded,
};
use crate::server::rpc::RpcError;
use crate::server::target::Target;

const CONFIG_DIR: &str = "/etc/vu1";
const SENSORS_CONFIG: &str = "/etc/vu1/vu1.toml";
const UNIT: &str = "/etc/systemd/system/vu1.service";
const SERVICE: &str = "vu1.service";

/// `word` as one `ExecStart=` argument: `%` and `$` escaped from expansion,
/// quoted when it is empty or holds anything but plain path characters.
fn exec_word(word: &str) -> String {
    let escaped = word.replace('%', "%%").replace('$', "$$");
    if !escaped.is_empty()
        && escaped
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
    install::check_sensors_config(Path::new(SENSORS_CONFIG))?;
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
    let command = exec_line(hub_args.iter().map(String::as_str).chain([
        "sensors",
        "--config",
        SENSORS_CONFIG,
        "run",
    ]));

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
            "Start it with `vu1ctl service start` and have it start at boot with `vu1ctl service enable`, as root.".to_owned(),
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
            "A running vu1.service keeps running until stopped: `vu1ctl service stop` and `vu1ctl service disable` before uninstalling avoid that. Run `systemctl daemon-reload` afterwards.",
            format!("{CONFIG_DIR} was kept."),
        ],
    }))
}

/// `ExecStart=` of `PROGRAM arguments`.
fn exec_line<'a>(arguments: impl IntoIterator<Item = &'a str>) -> String {
    std::iter::once(PROGRAM)
        .chain(arguments)
        .map(exec_word)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The words of an `ExecStart=` command line, undoing `exec_word`: double or
/// single quotes group, a backslash escapes the next character, `%%` and `$$`
/// stand for `%` and `$`. `None` for an unterminated quote or escape.
fn exec_words(line: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut chars = line.chars().peekable();
    loop {
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        if chars.peek().is_none() {
            return Some(words);
        }
        let mut word = String::new();
        let mut quote = None;
        while let Some(c) = chars.next() {
            match (quote, c) {
                (None, c) if c.is_whitespace() => break,
                (None, '"' | '\'') => quote = Some(c),
                (Some(open), c) if c == open => quote = None,
                (_, '\\') => word.push(chars.next()?),
                (_, '%' | '$') => {
                    chars.next_if_eq(&c);
                    word.push(c);
                }
                (_, c) => word.push(c),
            }
        }
        if quote.is_some() {
            return None;
        }
        words.push(word);
    }
}

fn read_unit() -> Result<String, RpcError> {
    require_installed(Path::new(UNIT))?;
    fs::read_to_string(UNIT).map_err(|e| storage(Path::new(UNIT), e))
}

/// The words of the unit's first `ExecStart=`.
fn exec_start(unit: &str) -> Result<Vec<String>, RpcError> {
    let line = unit
        .lines()
        .find_map(|line| line.strip_prefix("ExecStart="))
        .ok_or_else(|| {
            RpcError::new("service", format!("{UNIT} has no ExecStart="))
        })?;
    exec_words(line).ok_or_else(|| {
        RpcError::new(
            "service",
            format!("{UNIT}: ExecStart= ends inside a quote or escape"),
        )
    })
}

/// What `systemctl show` says about the unit.
fn properties() -> Result<BTreeMap<String, String>, RpcError> {
    Ok(query(
        "systemctl",
        &[
            "show",
            SERVICE,
            "--property=ActiveState,SubState,UnitFileState,NeedDaemonReload",
        ],
    )?
    .lines()
    .filter_map(|line| line.split_once('='))
    .map(|(key, value)| (key.to_owned(), value.to_owned()))
    .collect())
}

pub(super) fn status() -> Result<Value, RpcError> {
    let command = exec_start(&read_unit()?)?;
    let properties = properties()?;
    let property =
        |key: &str| properties.get(key).map_or("unknown", String::as_str);
    Ok(json!({
        "services": [{
            "name": "vu1",
            "state": format!("{} ({})", property("ActiveState"), property("SubState")),
            "enabled": property("UnitFileState") == "enabled",
            "command": command,
            "definition": UNIT,
        }],
    }))
}

pub(super) fn control(action: ServiceAction) -> Result<Value, RpcError> {
    require_installed(Path::new(UNIT))?;
    // A unit written since systemd last read it applies once it reloads.
    if properties()?
        .get("NeedDaemonReload")
        .is_some_and(|value| value == "yes")
    {
        run("systemctl", &["daemon-reload"])?;
    }
    let verb = match action {
        ServiceAction::Start => "start",
        ServiceAction::Stop => "stop",
        ServiceAction::Restart => "restart",
        ServiceAction::Enable => "enable",
        ServiceAction::Disable => "disable",
    };
    run(
        "systemctl",
        &[
            verb,
            SERVICE,
        ],
    )?;
    status()
}

/// The journal of the unit, which also holds what systemd says about it.
pub(super) fn logs(
    lines: Option<usize>,
    follow: bool,
) -> Result<(), RpcError> {
    let lines = format!(
        "--lines={}",
        lines.map_or_else(|| "all".to_owned(), |lines| lines.to_string())
    );
    let mut arguments = vec![
        "--unit",
        SERVICE,
        "--no-pager",
        lines.as_str(),
    ];
    if follow {
        arguments.push("--follow");
    }
    // A closed stdout (SIGPIPE) ends it as success.
    let status = Command::new("journalctl")
        .args(&arguments)
        .status()
        .map_err(|e| RpcError::new("service", format!("journalctl: {e}")))?;
    if status.signal() == Some(libc::SIGPIPE) {
        return Ok(());
    }
    succeeded("journalctl", &arguments, status)
}

pub(super) fn set_arguments(arguments: &[String]) -> Result<Value, RpcError> {
    let unit = read_unit()?;
    let line = format!(
        "ExecStart={}",
        exec_line(arguments.iter().map(String::as_str))
    );
    let mut replaced = false;
    let mut text = String::with_capacity(unit.len() + line.len());
    for current in unit.lines() {
        if !replaced && current.starts_with("ExecStart=") {
            replaced = true;
            text.push_str(&line);
        }
        else {
            text.push_str(current);
        }
        text.push('\n');
    }
    if !replaced {
        return Err(RpcError::new(
            "service",
            format!("{UNIT} has no ExecStart="),
        ));
    }
    put(Path::new(UNIT), &text, 0o644)?;
    run("systemctl", &["daemon-reload"])?;
    let mut report = status()?;
    report["notes"] = json!([
        "A running service keeps its old arguments until `vu1ctl service restart`."
    ]);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::{
        exec_line,
        exec_words,
    };

    #[test]
    fn exec_start_words_round_trip_through_systemd_quoting() {
        let arguments = [
            "--target",
            "/dev/serial/by-id/usb-FTDI_FT231X_USB_UART_D30A-if00-port0",
            "--log-file",
            "/var/log/vu1 sensors.log",
            r#"say "hi" \ 100% $HOME"#,
            "",
        ];
        let mut expected = vec!["vu1ctl"];
        expected.extend(arguments);
        assert_eq!(exec_words(&exec_line(arguments)).unwrap(), expected);
        assert_eq!(
            exec_words(r#"vu1ctl 'a b' "c\"d""#).unwrap(),
            [
                "vu1ctl",
                "a b",
                r#"c"d"#
            ]
        );
        assert_eq!(exec_words(r#"vu1ctl "open"#), None);
    }
}
