//! `vu1ctl install`/`uninstall`/`service` on macOS: the LaunchDaemon
//! `com.vu1`, which runs `vu1ctl sensors run` directly on the hub's serial
//! port with its configuration from
//! `/Library/Application Support/vu1`.
//!
//! `install` only writes files; `service` runs `launchctl`. The plist is
//! `Disabled` until `launchctl enable` overrides that, names `vu1ctl` without
//! a directory (found on the `PATH` it sets) and runs it as `nobody`: macOS
//! serial devices are open to every user. Only root can change the
//! configuration: whoever can could have the job execute commands.
use std::path::Path;

use serde_json::{
    Value,
    json,
};

use crate::control::error::CommandError;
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
};

const CONFIG_DIR: &str = "/Library/Application Support/vu1";
const SENSORS_CONFIG: &str = "/Library/Application Support/vu1/vu1.toml";
const LABEL: &str = "com.vu1";
/// The job in launchd's system domain.
const TARGET: &str = "system/com.vu1";
const PLIST: &str = "/Library/LaunchDaemons/com.vu1.plist";
pub(super) const LOG: &str = "/Library/Logs/vu1.log";
/// Where launchd looks for `vu1ctl`: Intel and Apple Silicon Homebrew too.
const PATH: &str =
    "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin";

fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn plist(arguments: &[&str]) -> String {
    let arguments: String = arguments
        .iter()
        .map(|argument| format!("\t\t<string>{}</string>\n", xml(argument)))
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- Created by `vu1ctl install`; running it again overwrites this file. -->
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{LABEL}</string>
	<key>Disabled</key>
	<true/>
	<key>ProgramArguments</key>
	<array>
{arguments}	</array>
	<key>EnvironmentVariables</key>
	<dict>
		<key>PATH</key>
		<string>{PATH}</string>
	</dict>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<dict>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>ThrottleInterval</key>
	<integer>5</integer>
	<key>ExitTimeOut</key>
	<integer>20</integer>
	<key>Umask</key>
	<integer>63</integer>
	<key>StandardOutPath</key>
	<string>{LOG}</string>
	<key>StandardErrorPath</key>
	<string>{LOG}</string>
	<key>UserName</key>
	<string>nobody</string>
	<key>GroupName</key>
	<string>nobody</string>
</dict>
</plist>
"#
    )
}

pub(super) fn install(options: &Options) -> Result<Value, CommandError> {
    require_machine_scope(options)?;
    let hub_args = hub_args(options)?;
    install::check_sensors_config(Path::new(SENSORS_CONFIG))?;
    let arguments: Vec<&str> = std::iter::once(PROGRAM)
        .chain(hub_args.iter().map(String::as_str))
        .chain([
            "sensors",
            "--config",
            SENSORS_CONFIG,
            "run",
        ])
        .collect();

    directory(Path::new(CONFIG_DIR), 0o755)?;
    let created: Vec<_> =
        ensure_file(Path::new(SENSORS_CONFIG), install::SENSORS_CONFIG, 0o644)?
            .then_some(SENSORS_CONFIG)
            .into_iter()
            .collect();
    put(Path::new(PLIST), &plist(&arguments), 0o644)?;

    Ok(json!({
        "sensors_config": SENSORS_CONFIG,
        "created": created,
        "services": [{"name": LABEL, "state": format!("installed {PLIST}")}],
        "notes": [
            format!("Installed {PLIST}: it runs `{}` directly on the hub as nobody, logging to {LOG}, and expects `{PROGRAM}` in {PATH} when it starts.", arguments.join(" ")),
            format!("Its configuration is {SENSORS_CONFIG}, which only root can change."),
            "The job is disabled; `vu1ctl service enable` lets it start at boot and `vu1ctl service start` loads it now, as root.".to_owned(),
        ],
    }))
}

pub(super) fn uninstall() -> Result<Value, CommandError> {
    let removed = remove(Path::new(PLIST))?;
    Ok(json!({
        "services": [{
            "name": LABEL,
            "state": if removed { format!("removed {PLIST}") } else { "not installed".to_owned() },
        }],
        "notes": [
            format!("A loaded {LABEL} keeps running until `launchctl bootout {TARGET}`."),
            format!("{CONFIG_DIR} was kept."),
        ],
    }))
}

/// Whether launchd has the job loaded.
fn loaded() -> bool {
    query(
        "launchctl",
        &[
            "print",
            TARGET,
        ],
    )
    .is_ok()
}

pub(super) fn status() -> Result<Value, CommandError> {
    require_installed(Path::new(PLIST))?;
    let command: Vec<String> = serde_json::from_str(&query(
        "plutil",
        &[
            "-extract",
            "ProgramArguments",
            "json",
            "-o",
            "-",
            PLIST,
        ],
    )?)
    .map_err(|e| {
        CommandError::new("service", format!("{PLIST}: ProgramArguments: {e}"))
    })?;
    let state = match query(
        "launchctl",
        &[
            "print",
            TARGET,
        ],
    ) {
        Ok(text) => text
            .lines()
            .find_map(|line| line.trim().strip_prefix("state = "))
            .unwrap_or("loaded")
            .to_owned(),
        Err(_) => "not loaded".to_owned(),
    };
    // `"com.vu1" => enabled` (`=> false` before macOS 13); without an
    // override the plist's `Disabled` holds.
    let key = format!("\"{LABEL}\"");
    let enabled = query(
        "launchctl",
        &[
            "print-disabled",
            "system",
        ],
    )?
    .lines()
    .find(|line| line.contains(&key))
    .is_some_and(|line| {
        let value = line.trim_end();
        value.ends_with("enabled") || value.ends_with("false")
    });
    Ok(json!({
        "services": [{
            "name": LABEL,
            "state": state,
            "enabled": enabled,
            "command": command,
            "definition": PLIST,
        }],
    }))
}

pub(super) fn control(action: ServiceAction) -> Result<Value, CommandError> {
    require_installed(Path::new(PLIST))?;
    let bootstrap = [
        "bootstrap",
        "system",
        PLIST,
    ];
    let bootout = [
        "bootout",
        TARGET,
    ];
    match action {
        ServiceAction::Start if loaded() => {
            run(
                "launchctl",
                &[
                    "kickstart",
                    TARGET,
                ],
            )?;
        }
        ServiceAction::Start => run("launchctl", &bootstrap)?,
        ServiceAction::Stop => {
            if loaded() {
                run("launchctl", &bootout)?;
            }
        }
        // Unloading and loading again rereads the plist, so edits apply.
        ServiceAction::Restart => {
            if loaded() {
                run("launchctl", &bootout)?;
            }
            run("launchctl", &bootstrap)?;
        }
        ServiceAction::Enable => run(
            "launchctl",
            &[
                "enable",
                TARGET,
            ],
        )?,
        ServiceAction::Disable => run(
            "launchctl",
            &[
                "disable",
                TARGET,
            ],
        )?,
    }
    status()
}

/// Rewrites the plist as `install` does, with `arguments` after `PROGRAM`.
pub(super) fn set_arguments(
    arguments: &[String]
) -> Result<Value, CommandError> {
    require_installed(Path::new(PLIST))?;
    let command: Vec<&str> = std::iter::once(PROGRAM)
        .chain(arguments.iter().map(String::as_str))
        .collect();
    put(Path::new(PLIST), &plist(&command), 0o644)?;
    let mut report = status()?;
    report["notes"] = json!([
        "A loaded job keeps its old arguments until `vu1ctl service restart`."
    ]);
    Ok(report)
}
