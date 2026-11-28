//! `vu1ctl install`/`uninstall` on macOS: the LaunchDaemon `com.vu1`, which
//! runs `vu1ctl sensors run` directly on the hub's serial port (no daemon)
//! with its configuration from `/Library/Application Support/vu1`.
//!
//! Only files are written; launchd is not touched. The plist is `Disabled`
//! until `launchctl enable` overrides that, names `vu1ctl` without a
//! directory (found on the `PATH` it sets) and runs it as `nobody`: macOS
//! serial devices are open to every user. Only root can change the
//! configuration: whoever can could have the job execute commands.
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
};
use crate::server::rpc::RpcError;

const CONFIG_DIR: &str = "/Library/Application Support/vu1";
const SENSORS_CONFIG: &str = "/Library/Application Support/vu1/vu1.toml";
const LABEL: &str = "com.vu1";
const PLIST: &str = "/Library/LaunchDaemons/com.vu1.plist";
const LOG: &str = "/Library/Logs/vu1.log";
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

pub(super) fn install(options: &Options) -> Result<Value, RpcError> {
    require_machine_scope(options)?;
    let hub_args = hub_args(options)?;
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
            format!("Installed {PLIST}: it runs `{}` directly on the hub (no daemon) as nobody, logging to {LOG}, and expects `{PROGRAM}` in {PATH} when it starts.", arguments.join(" ")),
            format!("Its configuration is {SENSORS_CONFIG}, which only root can change."),
            format!("The job is disabled; loading it is up to you: `launchctl enable system/{LABEL}` and `launchctl bootstrap system {PLIST}`."),
        ],
    }))
}

pub(super) fn uninstall() -> Result<Value, RpcError> {
    let removed = remove(Path::new(PLIST))?;
    Ok(json!({
        "services": [{
            "name": LABEL,
            "state": if removed { format!("removed {PLIST}") } else { "not installed".to_owned() },
        }],
        "notes": [
            format!("A loaded {LABEL} keeps running until `launchctl bootout system/{LABEL}`."),
            format!("{CONFIG_DIR} was kept."),
        ],
    }))
}
