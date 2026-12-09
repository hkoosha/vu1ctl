#![cfg(unix)]
mod ctl_support;

use std::io::Write;
use std::process::{
    Command,
    Stdio,
};

use ctl_support::{
    Daemon,
    Hub,
    TempDir,
    UID,
};

fn cli(
    target: &str,
    arguments: &[&str],
    input: Option<&[u8]>,
) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_vu1ctl"))
        .args([
            "--json",
            "--target",
            target,
        ])
        .args(arguments)
        .stdin(if input.is_some() {
            Stdio::piped()
        }
        else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(bytes) = input {
        child.stdin.take().unwrap().write_all(bytes).unwrap();
    }
    child.wait_with_output().unwrap()
}
fn ok(
    target: &str,
    arguments: &[&str],
) -> serde_json::Value {
    let output = cli(target, arguments, None);
    assert!(
        output.status.success(),
        "{arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "{arguments:?}: invalid JSON ({error}): {}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}
#[test]
fn daemon_cli_and_direct_mode_use_same_real_tty_protocol() {
    let hub = Hub::new();
    let directory = TempDir::new();
    let socket = directory.0.join("vu1.sock");
    let state = directory.0.join("state");
    let config = |address: &str| {
        let path = directory.0.join("vu1.toml");
        std::fs::write(&path, format!(
            "version = 1\n\n[daemon]\nserial_port = {:?}\ntcp_bind = {address:?}\nunix_socket = {:?}\nupdate_interval_ms = 1\nserial_operation_timeout_ms = 2000\nshutdown_timeout_ms = 2000\n",
            hub.path.to_str().unwrap(), socket.to_str().unwrap()
        )).unwrap();
        path
    };
    let mut daemon = Daemon::start(config, &state);
    let address = daemon.address.clone();
    let unix = socket.to_str().unwrap();
    let http = format!("http://{address}");
    assert!(
        ok(
            unix,
            &[
                "dial",
                "list"
            ]
        )
        .to_string()
        .contains(UID)
    );
    assert!(
        ok(
            &http,
            &[
                "dial",
                "show",
                UID
            ]
        )
        .to_string()
        .contains(UID)
    );
    ok(
        unix,
        &[
            "dial",
            "name",
            UID,
            "CPU Load",
        ],
    );
    ok(
        &address,
        &[
            "dial",
            "reload",
            UID,
        ],
    );
    ok(
        unix,
        &[
            "dial",
            "set",
            UID,
            "50",
            "--wait",
        ],
    );
    ok(
        unix,
        &[
            "dial",
            "backlight",
            UID,
            "--red",
            "255",
            "--green",
            "128",
            "--blue",
            "0",
            "--wait",
        ],
    );
    ok(
        unix,
        &[
            "dial",
            "identify",
            UID,
            "red",
        ],
    );
    ok(
        unix,
        &[
            "dial",
            "behavior",
            UID,
            "responsive",
        ],
    );
    ok(
        unix,
        &[
            "dial",
            "easing",
            "get",
            UID,
        ],
    );
    ok(
        unix,
        &[
            "dial",
            "easing",
            "set",
            UID,
            "needle",
            "--step",
            "5",
            "--period-ms",
            "50",
        ],
    );
    ok(
        unix,
        &[
            "dial",
            "raw",
            UID,
            "65535",
        ],
    );
    ok(
        unix,
        &[
            "dial",
            "calibrate",
            UID,
            "--half",
            "32768",
        ],
    );
    ok(
        unix,
        &[
            "dial",
            "rx-buffer",
            UID,
        ],
    );

    let image = directory.0.join("face.png");
    let mut pixels = image::RgbImage::from_pixel(
        200,
        144,
        image::Rgb([
            255,
            255,
            255,
        ]),
    );
    pixels.put_pixel(
        0,
        0,
        image::Rgb([
            0,
            0,
            0,
        ]),
    );
    pixels.save(&image).unwrap();
    ok(
        unix,
        &[
            "dial",
            "image",
            "set",
            UID,
            image.to_str().unwrap(),
            "--wait",
        ],
    );
    let crc = ok(
        unix,
        &[
            "dial",
            "image",
            "crc",
            UID,
        ],
    );
    assert!(
        crc.to_string().contains("true"),
        "uploaded source must exist"
    );
    let output = directory.0.join("download.png");
    let downloaded = cli(
        unix,
        &[
            "dial",
            "image",
            "get",
            UID,
            "--output",
            output.to_str().unwrap(),
        ],
        None,
    );
    assert!(
        downloaded.status.success(),
        "{}",
        String::from_utf8_lossy(&downloaded.stderr)
    );
    assert_eq!(
        std::fs::read(&image).unwrap(),
        std::fs::read(&output).unwrap()
    );
    // --global runs a per-dial command for every online dial; files get the UID in their name.
    let named = ok(
        unix,
        &[
            "dial",
            "name",
            "-g",
            "Every Dial",
        ],
    );
    assert_eq!(
        (
            named["global"].as_bool(),
            named["results"][0]["uid"].as_str()
        ),
        (Some(true), Some(UID)),
        "{named}"
    );
    let saved = ok(
        unix,
        &[
            "dial",
            "image",
            "get",
            "--global",
            "--output",
            output.to_str().unwrap(),
        ],
    );
    assert_eq!(
        std::fs::read(&image).unwrap(),
        std::fs::read(directory.0.join(format!("download-{UID}.png"))).unwrap(),
        "{saved}"
    );
    ok(
        unix,
        &[
            "dial",
            "set",
            "-g",
            "60",
            "--wait",
        ],
    );

    let stream = cli(
        unix,
        &[
            "dial",
            "stream",
            UID,
            "--stdin",
        ],
        Some(b"0\n25\n75\n"),
    );
    assert!(
        stream.status.success(),
        "{}",
        String::from_utf8_lossy(&stream.stderr)
    );
    assert!(hub.writes.lock().unwrap().iter().any(
        |(command, payload)| *command == 3
            && payload
                == &[
                    0,
                    75
                ]
    ));
    ok(
        unix,
        &[
            "hub",
            "scan",
        ],
    );
    ok(
        unix,
        &[
            "hub",
            "i2c-scan",
        ],
    );
    ok(
        unix,
        &[
            "hub",
            "provision",
        ],
    );
    ok(
        unix,
        &[
            "hub",
            "power",
            "on",
        ],
    );
    ok(
        unix,
        &[
            "hub",
            "reset",
        ],
    );
    ok(
        unix,
        &[
            "dial",
            "reset",
            UID,
        ],
    );

    let busy = cli(
        hub.path.to_str().unwrap(),
        &[
            "dial",
            "set",
            UID,
            "10",
        ],
        None,
    );
    assert!(
        !busy.status.success(),
        "direct mode must not interfere with daemon ownership"
    );
    let invalid = cli(
        unix,
        &[
            "dial",
            "set",
            UID,
            "101",
        ],
        None,
    );
    assert!(
        !invalid.status.success(),
        "typed validation must reject percent101"
    );
    daemon.stop();
    assert!(
        !socket.exists(),
        "shutdown must remove the owned Unix socket"
    );

    // Persisted metadata survives process restart; no SQL or daemon-local upload path.
    let mut restarted = Daemon::start(config, &state);
    assert!(
        ok(
            &restarted.address,
            &[
                "dial",
                "show",
                UID
            ]
        )
        .to_string()
        .contains("Every Dial"),
        "the name set with --global persists"
    );
    restarted.stop();

    let serial = hub.path.to_str().unwrap();
    let before = hub.writes.lock().unwrap().len();
    ok(
        serial,
        &[
            "dial",
            "list",
        ],
    );
    assert!(
        hub.writes.lock().unwrap()[before..]
            .iter()
            .all(|(command, _)| !matches!(command, 3 | 0x13)),
        "direct discovery must not zero/off unrelated state"
    );
    ok(
        serial,
        &[
            "dial",
            "set",
            UID,
            "100",
        ],
    );
    ok(
        serial,
        &[
            "dial",
            "backlight",
            UID,
            "--red",
            "255",
            "--green",
            "0",
            "--blue",
            "0",
        ],
    );
    let records = hub.writes.lock().unwrap();
    assert!(records.iter().any(|(command, payload)| *command == 3
        && payload
            == &[
                0,
                100
            ]));
    assert!(
        records.iter().any(|(command, payload)| *command == 0x13
            && payload
                == &[
                    0,
                    100,
                    0,
                    0,
                    100
                ]),
        "8-bit full red must be scaled exactly once; the unlit white byte is always 100"
    );
    drop(records);
    let direct_stream = cli(
        serial,
        &[
            "dial",
            "stream",
            UID,
            "--stdin",
        ],
        Some(b"10\n90\n"),
    );
    assert!(
        direct_stream.status.success(),
        "{}",
        String::from_utf8_lossy(&direct_stream.stderr)
    );
    assert!(hub.writes.lock().unwrap().iter().any(
        |(command, payload)| *command == 3
            && payload
                == &[
                    0,
                    90
                ]
    ));
    let unavailable = cli(
        serial,
        &[
            "server",
            "status",
        ],
        None,
    );
    assert!(!unavailable.status.success());
    let unspecified = cli(
        serial,
        &[
            "dial",
            "reset",
            UID,
        ],
        None,
    );
    assert!(
        !unspecified.status.success(),
        "direct software reapplication requires explicit state"
    );
    ok(
        serial,
        &[
            "dial",
            "reset",
            UID,
            "--value",
            "40",
        ],
    );
}

#[test]
fn global_runs_per_dial_commands_on_every_online_dial_over_serial() {
    let hub = Hub::new();
    let serial = hub.path.to_str().unwrap();
    let set = ok(
        serial,
        &[
            "dial",
            "set",
            "-g",
            "70",
        ],
    );
    assert_eq!(
        (set["global"].as_bool(), set["results"][0]["uid"].as_str()),
        (Some(true), Some(UID)),
        "{set}"
    );
    ok(
        serial,
        &[
            "dial",
            "backlight",
            "--global",
            "--red",
            "255",
        ],
    );
    ok(
        serial,
        &[
            "dial",
            "identify",
            "-g",
            "blue",
        ],
    );
    let records = hub.writes.lock().unwrap().clone();
    assert!(records.iter().any(|(command, payload)| *command == 3
        && payload
            == &[
                0,
                70
            ]));
    assert!(records.iter().any(|(command, payload)| *command == 0x13
        && payload
            == &[
                0,
                100,
                0,
                0,
                100
            ]));
    assert!(records.iter().any(|(command, payload)| *command == 0x13
        && payload
            == &[
                0,
                0,
                0,
                100,
                100
            ]));
    for (arguments, why) in [
        (
            vec![
                "dial",
                "set",
                "-g",
            ],
            "no percentage",
        ),
        (
            vec![
                "dial",
                "set",
                UID,
                "-g",
                "50",
            ],
            "a UID and --global",
        ),
        (
            vec![
                "dial",
                "show",
            ],
            "neither a UID nor --global",
        ),
        (
            vec![
                "dial",
                "show",
                UID,
                "--global",
            ],
            "both a UID and --global",
        ),
        (
            vec![
                "dial",
                "set",
                "-g",
                "--stdin",
            ],
            "--global with --stdin",
        ),
    ] {
        assert_eq!(
            cli(serial, &arguments, None).status.code(),
            Some(2),
            "accepted {why}"
        );
    }
    assert_eq!(
        hub.writes.lock().unwrap().len(),
        records.len(),
        "rejected commands never touch the hub"
    );
}

#[test]
fn demo_puts_on_a_show_on_every_dial_and_stops_after_its_duration() {
    let hub = Hub::new();
    let started = std::time::Instant::now();
    // Long enough for the slowest act (a level held up to 4 s) to move the needle after the face upload.
    let result = ok(
        hub.path.to_str().unwrap(),
        &[
            "demo",
            "--duration",
            "6s",
        ],
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(15),
        "the demo stops after its duration"
    );
    assert_eq!(
        (result["stopped"].as_bool(), result["dials"].as_u64()),
        (Some(true), Some(1)),
        "{result}"
    );
    let records = hub.writes.lock().unwrap();
    let needles: std::collections::BTreeSet<_> = records
        .iter()
        .filter(|(command, _)| *command == 0x03)
        .map(|(_, payload)| payload.clone())
        .collect();
    assert!(needles.len() >= 2, "the needle moves: {needles:?}");
    assert!(
        records.iter().any(|(command, _)| *command == 0x13),
        "the backlight is lit"
    );
    assert!(
        records
            .iter()
            .any(|(command, payload)| *command == 0x10 && payload == &[0]),
        "a generated face is shown"
    );
}

#[test]
fn cli_json_validation_and_udp_rejection_have_stable_usage_exit() {
    for arguments in [
        vec![
            "--json",
            "-t",
            "udp://127.0.0.1:5340",
            "dial",
            "image",
            "set",
            UID,
            "/does/not/exist",
        ],
        vec![
            "--json",
            "dial",
            "backlight",
            UID,
            "--red",
            "256",
        ],
        vec![
            "dial",
            "set",
            UID,
            "101",
            "--json",
            "-t",
            "./missing-serial-device",
        ],
        vec![
            "--json",
            "-t",
            "localhost",
            "daemon",
        ],
        // Typed CLI values are refused by clap before any target is contacted:
        // port 1 would otherwise fail with a transport error (exit 3).
        vec![
            "--json",
            "-t",
            "127.0.0.1:1",
            "dial",
            "name",
            UID,
            "x!",
        ],
        vec![
            "--json",
            "-t",
            "127.0.0.1:1",
            "--timeout-ms",
            "0",
            "dial",
            "list",
        ],
        vec![
            "--json",
            "-t",
            "127.0.0.1:1",
            "--timeout-ms",
            "300001",
            "dial",
            "list",
        ],
        vec![
            "--json",
            "-t",
            "127.0.0.1:1",
            "dial",
            "stream",
            UID,
            "--stdin",
            "--delimiter",
            "256",
        ],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_vu1ctl"))
            .args(&arguments)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{arguments:?}");
        assert!(!output.stderr.is_empty());
        let response: serde_json::Value =
            serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(response["error"]["code"], "validation");
    }
}

#[test]
fn rejected_cli_values_name_what_was_expected() {
    for (arguments, why) in [
        (
            vec![
                "dial",
                "set",
                UID,
                "150",
            ],
            "`150` is not a percentage: give a whole number 0–100",
        ),
        (
            vec![
                "dial",
                "reset",
                UID,
                "--value",
                "abc",
            ],
            "`abc` is not a percentage: give a whole number 0–100",
        ),
        (
            vec![
                "dial",
                "set",
                "-g",
                "150",
            ],
            "`150` is neither a dial UID (24 hexadecimal characters) nor a percentage 0–100",
        ),
        (
            vec![
                "dial",
                "show",
                "123",
            ],
            "`123` is not a dial UID: give its 24 hexadecimal characters",
        ),
        (
            vec![
                "dial",
                "raw",
                UID,
                "70000",
            ],
            "`70000` is not a raw position: give a whole number 0–65535",
        ),
        (
            vec![
                "dial",
                "calibrate",
                UID,
                "--half",
                "70000",
            ],
            "`70000` is not a raw position: give a whole number 0–65535",
        ),
        (
            vec![
                "dial",
                "backlight",
                UID,
                "--red",
                "256",
            ],
            "`256` is not a colour channel: give a whole number 0–255",
        ),
        (
            vec![
                "--timeout-ms",
                "0",
                "dial",
                "list",
            ],
            "`0` is not a timeout in milliseconds: give a whole number 1–300000",
        ),
        (
            vec![
                "sensors",
                "backlight",
                UID,
                "--rule",
                "150=red",
            ],
            "`150` is not a percentage: give a whole number 0–100",
        ),
        (
            vec![
                "sensors",
                "auto-range",
                UID,
                "--start-around",
                "0",
            ],
            "`0` is not a width: give a positive number",
        ),
        (
            vec![
                "sensors",
                "bind",
                UID,
                "foo",
                "--min",
                "nan",
                "--max",
                "1",
            ],
            "`nan` is not a reading: give a finite number",
        ),
        (
            vec![
                "sensors",
                "layout",
                UID,
                "--title-top",
                "200",
            ],
            "row 200 is outside 0–143",
        ),
        (
            vec![
                "sensors",
                "settings",
                UID,
                "--source",
                "0",
                "--debug",
                "true",
            ],
            "`0` is not a source: give its number, counting from 1",
        ),
        (
            vec![
                "sensors",
                "settings",
                UID,
                "--poll-interval",
                "500ms",
            ],
            "`500ms` is not a poll interval from 1s to 24h",
        ),
        (
            vec![
                "sensors",
                "settings",
                UID,
                "--delta",
                "150%",
            ],
            "delta 150% must be within 0–100 %",
        ),
        (
            vec![
                "sensors",
                "settings",
                UID,
                "--debug",
                "yes",
            ],
            "`yes` is not true, false or inherit",
        ),
        (
            vec![
                "sensors",
                "source",
                "sink",
                UID,
                "1",
                "--sink",
                "bar",
                "--thickness",
                "41",
            ],
            "`41` is not a thickness: give a whole number 1–40",
        ),
        (
            vec![
                "sensors",
                "name",
                UID,
                "Cpu",
            ],
            "\"Cpu\" is not a dial name",
        ),
        (
            vec![
                "sensors",
                "face",
                "Cpu",
            ],
            "`Cpu` is not a dial: give its name",
        ),
    ] {
        let output = cli("127.0.0.1:1", &arguments, None);
        assert_eq!(output.status.code(), Some(2), "{arguments:?}");
        let response: serde_json::Value =
            serde_json::from_slice(&output.stdout).unwrap();
        let message = response["error"]["message"].as_str().unwrap();
        assert!(message.contains(why), "{arguments:?}: {message}");
    }
}

fn completion_config(
    path: &std::path::Path,
    uids: &[&str],
) {
    let mut text = String::from("version = 1\n");
    for uid in uids {
        text.push_str(&format!(
            "[[dial]]\nname = \"dial_{uid}\"\nuid = \"{uid}\"\n"
        ));
    }
    std::fs::write(path, text).unwrap();
}

fn completion_at(
    shell: &str,
    config_home: &std::path::Path,
    arguments: &[&str],
    index: usize,
) -> Vec<String> {
    let output = Command::new(env!("CARGO_BIN_EXE_vu1ctl"))
        .env("_VU1CTL_COMPLETE", shell)
        .env("_CLAP_COMPLETE_INDEX", index.to_string())
        .env("_CLAP_IFS", "\n")
        .env("XDG_CONFIG_HOME", config_home)
        .env("RUST_LOG", "trace")
        .args([
            "--",
            "vu1ctl",
        ])
        .args(arguments)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{shell} {arguments:?}: {output:?}");
    assert!(
        output.stderr.is_empty(),
        "{shell} {arguments:?}: {output:?}"
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| {
            line.split([
                '\t',
                ':',
            ])
            .next()
            .unwrap()
            .to_owned()
        })
        .collect()
}

fn completion(
    shell: &str,
    config_home: &std::path::Path,
    arguments: &[&str],
) -> Vec<String> {
    completion_at(shell, config_home, arguments, arguments.len())
}

#[test]
fn completion_covers_uid_positions_and_all_shell_protocols() {
    let temp = TempDir::new();
    let directory = temp.0.join("vu1");
    std::fs::create_dir(&directory).unwrap();
    let config = directory.join("vu1.toml");
    completion_config(&config, &[UID]);
    for position in [
        vec!["backlight"],
        vec![
            "dial",
            "show",
        ],
        vec![
            "dial",
            "reload",
        ],
        vec![
            "dial",
            "name",
        ],
        vec![
            "dial",
            "identify",
        ],
        vec![
            "dial",
            "behavior",
        ],
        vec![
            "dial",
            "reset",
        ],
        vec![
            "dial",
            "set",
        ],
        vec![
            "dial",
            "stream",
        ],
        vec![
            "dial",
            "raw",
        ],
        vec![
            "dial",
            "backlight",
        ],
        vec![
            "dial",
            "calibrate",
        ],
        vec![
            "dial",
            "rx-buffer",
        ],
        vec![
            "dial",
            "image",
            "get",
        ],
        vec![
            "dial",
            "image",
            "set",
        ],
        vec![
            "dial",
            "image",
            "crc",
        ],
        vec![
            "dial",
            "easing",
            "get",
        ],
        vec![
            "dial",
            "easing",
            "set",
        ],
        vec![
            "sensors",
            "bind",
        ],
        vec![
            "sensors",
            "unbind",
        ],
        vec![
            "sensors",
            "backlight",
        ],
        vec![
            "sensors",
            "face",
        ],
        vec![
            "sensors",
            "layout",
        ],
        vec![
            "sensors",
            "auto-range",
        ],
        vec![
            "sensors",
            "settings",
        ],
        vec![
            "sensors",
            "name",
        ],
        vec![
            "sensors",
            "source",
            "add",
        ],
        vec![
            "sensors",
            "source",
            "remove",
        ],
        vec![
            "sensors",
            "source",
            "sink",
        ],
        vec![
            "sensors",
            "preview",
        ],
        vec![
            "sensors",
            "preset",
        ],
    ] {
        let mut arguments = position;
        arguments.push("0001");
        assert_eq!(completion("bash", &temp.0, &arguments), [UID]);
    }
    // Entry names complete where a configured dial is named.
    for position in [
        "bind",
        "settings",
        "unbind",
    ] {
        assert_eq!(
            completion(
                "bash",
                &temp.0,
                &[
                    "sensors",
                    position,
                    "dial_"
                ]
            ),
            [format!("dial_{UID}")]
        );
    }
    for shell in [
        "bash",
        "zsh",
        "fish",
        "elvish",
        "powershell",
    ] {
        assert_eq!(
            completion(
                shell,
                &temp.0,
                &[
                    "dial",
                    "show",
                    "0001"
                ]
            ),
            [UID]
        );
        assert_eq!(
            completion(
                shell,
                &temp.0,
                &[
                    "sensors",
                    "layout",
                    "0001"
                ]
            ),
            [UID]
        );
        assert_eq!(
            completion(
                shell,
                &temp.0,
                &[
                    "backlight",
                    "r"
                ]
            ),
            ["red"]
        );
        assert_eq!(
            completion(
                shell,
                &temp.0,
                &[
                    "backlight",
                    UID,
                    "y"
                ]
            ),
            ["yellow"]
        );
        assert_eq!(
            completion(
                shell,
                &temp.0,
                &[
                    "sensors",
                    "backlight",
                    UID,
                    "--fixed",
                    "o"
                ]
            ),
            [
                "off",
                "orange"
            ]
        );
    }
    let added = "0001aabbccddeeff00112233";
    completion_config(
        &config,
        &[
            UID,
            added,
        ],
    );
    assert_eq!(
        completion(
            "bash",
            &temp.0,
            &[
                "dial",
                "set",
                "0001"
            ]
        ),
        [
            UID,
            added
        ]
    );
    assert_eq!(
        completion(
            "bash",
            &temp.0,
            &[
                "dial",
                "show",
                "0001A"
            ]
        ),
        [added]
    );
    // `--global` still accepts a percentage, without suggesting UIDs in its
    // second (percentage-only) position.
    assert!(
        completion(
            "bash",
            &temp.0,
            &[
                "dial",
                "set",
                "-g",
                "50",
                "0"
            ]
        )
        .is_empty()
    );
}

#[test]
fn completion_resolves_overrides_with_scope_and_incomplete_values() {
    let temp = TempDir::new();
    let directory = temp.0.join("vu1");
    std::fs::create_dir(&directory).unwrap();
    completion_config(&directory.join("vu1.toml"), &[UID]);
    let alternate = "0001aabbccddeeff00112233";
    let selected = temp.0.join("selected vu1.toml");
    completion_config(&selected, &[alternate]);
    let selected = selected.to_str().unwrap();
    assert_eq!(
        completion(
            "bash",
            &temp.0,
            &[
                "--sensors-config",
                selected,
                "dial",
                "show",
                "0001"
            ]
        ),
        [alternate]
    );
    assert_eq!(
        completion_at(
            "bash",
            &temp.0,
            &[
                "dial",
                "show",
                "0001",
                "--sensors-config",
                selected
            ],
            3
        ),
        [alternate]
    );
    assert_eq!(
        completion(
            "bash",
            &temp.0,
            &[
                "--sensors-config",
                selected,
                "sensors",
                "layout",
                "0001"
            ]
        ),
        [UID]
    );
    let local = directory.join("vu1.toml");
    let local = local.to_str().unwrap();
    assert_eq!(
        completion(
            "bash",
            &temp.0,
            &[
                "--sensors-config",
                selected,
                "sensors",
                "--config",
                local,
                "bind",
                "0001"
            ]
        ),
        [UID]
    );
    let equals = format!("--config={selected}");
    assert_eq!(
        completion(
            "bash",
            &temp.0,
            &[
                "sensors",
                &equals,
                "preset",
                "0001"
            ]
        ),
        [alternate]
    );
    // These are program arguments, not config overrides. Bind's UID/sensor
    // ambiguity and its trailing --command arguments are left intact.
    assert_eq!(
        completion_at(
            "bash",
            &temp.0,
            &[
                "sensors",
                "bind",
                "0001",
                "--command",
                "echo",
                "--sensors-config",
                selected
            ],
            3
        ),
        [UID]
    );
    for shell in [
        "bash",
        "zsh",
        "fish",
        "elvish",
        "powershell",
    ] {
        for target in [
            vec![
                "--target",
                "sensors",
            ],
            vec!["--target=sensors"],
            vec![
                "-t",
                "sensors",
            ],
            vec![
                "-at",
                "sensors",
            ],
        ] {
            let mut arguments = target;
            arguments.extend([
                "--sensors-config",
                selected,
                "dial",
                "show",
                "0001",
            ]);
            assert_eq!(
                completion(shell, &temp.0, &arguments),
                [alternate],
                "{shell}: {arguments:?}"
            );
        }
    }
}

#[test]
fn completion_ignores_bad_configs_and_never_opens_logs_or_targets() {
    let temp = TempDir::new();
    let config = temp.0.join("invalid.toml");
    let config_text = config.to_str().unwrap();
    for malformed in [
        None,
        Some("version = 1\n[[dial]]\nuid = \"bad\"\n"),
    ] {
        if let Some(text) = malformed {
            std::fs::write(&config, text).unwrap();
        }
        assert!(
            completion(
                "bash",
                &temp.0,
                &[
                    "--sensors-config",
                    config_text,
                    "dial",
                    "show",
                    "0001"
                ]
            )
            .is_empty()
        );
        assert_eq!(
            completion(
                "bash",
                &temp.0,
                &[
                    "--sensors-config",
                    config_text,
                    "backlight",
                    "r"
                ]
            ),
            ["red"]
        );
        assert!(
            completion(
                "bash",
                &temp.0,
                &[
                    "--sensors-config",
                    config_text,
                    "d"
                ]
            )
            .contains(&"dial".to_owned())
        );
        assert!(
            completion(
                "bash",
                &temp.0,
                &[
                    "--sensors-config",
                    config_text,
                    "dial",
                    "show",
                    "--t"
                ]
            )
            .contains(&"--target".to_owned())
        );
    }
    completion_config(&config, &[UID]);
    let log = temp.0.join("should-not-exist.log");
    assert_eq!(
        completion(
            "bash",
            &temp.0,
            &[
                "--sensors-config",
                config_text,
                "--log-file",
                log.to_str().unwrap(),
                "--target",
                "not-a-target",
                "--auto-serial",
                "dial",
                "show",
                "0001"
            ]
        ),
        [UID]
    );
    assert!(!log.exists());
}

#[test]
fn completion_generated_bash_script_reads_config_on_every_tab() {
    let temp = TempDir::new();
    let directory = temp.0.join("vu1");
    std::fs::create_dir(&directory).unwrap();
    let config = directory.join("vu1.toml");
    completion_config(&config, &[UID]);
    std::os::unix::fs::symlink(
        env!("CARGO_BIN_EXE_vu1ctl"),
        temp.0.join("vu1ctl"),
    )
    .unwrap();
    let path = std::env::join_paths(std::iter::once(temp.0.clone()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap();
    let output = Command::new("bash")
        .args(["--noprofile", "--norc", "-c", r#"
source <(vu1ctl completions bash)
COMP_WORDS=(vu1ctl dial show 0001)
COMP_CWORD=3
COMP_TYPE=9
_clap_complete_vu1ctl vu1ctl 0001 show
printf '%s\n' "${COMPREPLY[@]}"
printf '[[dial]]\nname = "late"\nuid = "111122223333444455556666"\n' >> "$XDG_CONFIG_HOME/vu1/vu1.toml"
COMP_WORDS=(vu1ctl sensors layout 1111)
_clap_complete_vu1ctl vu1ctl 1111 layout
printf '%s\n' "${COMPREPLY[@]}"
"#])
        .env_remove("_VU1CTL_COMPLETE")
        .env("PATH", path)
        .env("XDG_CONFIG_HOME", &temp.0)
        .env("RUST_LOG", "trace")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("{UID}\n111122223333444455556666\n")
    );
}

/// `vu1ctl --json ARGS` with `config_home` as `XDG_CONFIG_HOME`.
fn configured(
    config_home: &std::path::Path,
    arguments: &[&str],
) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_vu1ctl"))
        .arg("--json")
        .args(arguments)
        .env("XDG_CONFIG_HOME", config_home)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn hub_compare_lists_both_sides_and_each_mismatch() {
    const OFFLINE: &str = "0c0d0e0f1011121314151617";
    let hub = Hub::new();
    let temp = TempDir::new();
    let path = temp.0.join("vu1.toml");
    let compare = || {
        configured(
            &temp.0,
            &[
                "-t",
                hub.path.to_str().unwrap(),
                "--sensors-config",
                path.to_str().unwrap(),
                "hub",
                "compare",
            ],
        )
    };
    let result = |output: std::process::Output| -> serde_json::Value {
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    };

    std::fs::write(
        &path,
        format!("version = 1\n[[dial]]\nname = \"offline\"\nuid = \"{OFFLINE}\"\n[[dial]]\nname = \"online\"\nuid = \"{UID}\"\n"),
    )
    .unwrap();
    let both = result(compare());
    assert_eq!(
        both["configured"],
        serde_json::json!([
            {"name": "offline", "uid": OFFLINE},
            {"name": "online", "uid": UID}
        ])
    );
    assert_eq!(both["found"].as_array().unwrap().len(), 1, "{both}");
    assert_eq!(both["found"][0]["uid"], UID);
    assert!(both["found"][0]["index"].is_u64(), "{both}");
    assert_eq!(
        both["missing"],
        serde_json::json!([{"name": "offline", "uid": OFFLINE}])
    );
    assert_eq!(both["unconfigured"], serde_json::json!([]));
    assert_eq!(both["config"], path.to_str().unwrap());

    std::fs::write(
        &path,
        format!(
            "version = 1\n[[dial]]\nname = \"offline\"\nuid = \"{OFFLINE}\"\n"
        ),
    )
    .unwrap();
    let neither = result(compare());
    assert_eq!(
        neither["missing"],
        serde_json::json!([{"name": "offline", "uid": OFFLINE}])
    );
    assert_eq!(neither["unconfigured"], serde_json::json!([UID]));

    std::fs::remove_file(&path).unwrap();
    let missing = compare();
    assert_eq!(missing.status.code(), Some(2), "{missing:?}");
}

#[test]
fn config_auto_serial_is_the_default_of_commands_without_a_target() {
    let hub = Hub::new();
    let temp = TempDir::new();
    std::fs::create_dir(temp.0.join("vu1")).unwrap();
    let config = temp.0.join("vu1").join("vu1.toml");
    let direct_only = "unavailable in direct serial mode";
    let auto_serial = |value: &str| {
        format!("version = 1\n\n[daemon]\nauto_serial = {value}\n")
    };

    // Off: the daemon at localhost:5340. A user file is always there, so the
    // machine-wide one never decides.
    std::fs::write(&config, auto_serial("false")).unwrap();
    let daemon = configured(
        &temp.0,
        &[
            "server",
            "status",
        ],
    );
    assert!(
        !String::from_utf8_lossy(&daemon.stderr).contains(direct_only),
        "{daemon:?}"
    );
    // The vu1.toml a command is given decides for it.
    let other = temp.0.join("other.toml");
    std::fs::write(&other, auto_serial("true")).unwrap();
    let selected = configured(
        &temp.0,
        &[
            "--sensors-config",
            other.to_str().unwrap(),
            "server",
            "status",
        ],
    );
    assert!(
        String::from_utf8_lossy(&selected.stderr).contains(direct_only),
        "{selected:?}"
    );

    // Without serial_port: the CLI does not need what the daemon does. Daemon
    // state is refused before any hub is looked for.
    std::fs::write(&config, auto_serial("true")).unwrap();
    let direct = configured(
        &temp.0,
        &[
            "server",
            "status",
        ],
    );
    assert_eq!(direct.status.code(), Some(2), "{direct:?}");
    assert!(
        String::from_utf8_lossy(&direct.stderr).contains(direct_only),
        "{direct:?}"
    );
    // -t still selects the target.
    let listed = configured(
        &temp.0,
        &[
            "-t",
            hub.path.to_str().unwrap(),
            "dial",
            "list",
        ],
    );
    assert!(listed.status.success(), "{listed:?}");
    // Commands without a target never read it.
    std::fs::write(&config, auto_serial("\"yes\"")).unwrap();
    assert!(
        configured(
            &temp.0,
            &[
                "completions",
                "bash"
            ]
        )
        .status
        .success()
    );
    let malformed = configured(
        &temp.0,
        &[
            "server",
            "status",
        ],
    );
    assert_eq!(malformed.status.code(), Some(2), "{malformed:?}");
    assert!(
        String::from_utf8_lossy(&malformed.stderr).contains("auto_serial"),
        "{malformed:?}"
    );
}

#[test]
fn service_edit_checks_the_command_line_before_touching_the_service() {
    let temp = TempDir::new();
    for arguments in [
        &[
            "service",
            "edit",
            "--",
            "--bogus",
        ][..],
        &[
            "service",
            "edit",
            "--",
            "sensors",
            "run",
            "--nope",
        ],
        &[
            "service",
            "edit",
            "--",
        ],
    ] {
        let output = configured(&temp.0, arguments);
        assert_eq!(output.status.code(), Some(2), "{arguments:?}: {output:?}");
    }
    let rejected = configured(
        &temp.0,
        &[
            "service",
            "edit",
            "--",
            "--bogus",
        ],
    );
    assert!(
        String::from_utf8_lossy(&rejected.stderr)
            .contains("not a vu1ctl command line"),
        "{rejected:?}"
    );
    let targeted = configured(
        &temp.0,
        &[
            "-t",
            "localhost",
            "service",
            "status",
        ],
    );
    assert_eq!(targeted.status.code(), Some(2), "{targeted:?}");
}

/// `vu1ctl --json sensors --config CONFIG ARGS`, which needs no target.
fn sensors(
    config: &std::path::Path,
    arguments: &[&str],
) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_vu1ctl"))
        .args([
            "--json",
            "sensors",
            "--config",
            config.to_str().unwrap(),
        ])
        .args(arguments)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}
fn sensors_ok(
    config: &std::path::Path,
    arguments: &[&str],
) -> serde_json::Value {
    let output = sensors(config, arguments);
    assert!(
        output.status.success(),
        "{arguments:?}: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}
/// The error message of a sensors command that must fail.
fn sensors_error(
    config: &std::path::Path,
    arguments: &[&str],
) -> String {
    let output = sensors(config, arguments);
    assert!(!output.status.success(), "{arguments:?} succeeded");
    let response: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap();
    response["error"]["message"].as_str().unwrap().to_owned()
}

#[test]
fn sensors_entries_take_their_uid_from_the_uids_table() {
    let temp = TempDir::new();
    let config = temp.0.join("vu1.toml");
    let reading = temp.0.join("reading");
    std::fs::write(&reading, "42").unwrap();
    let file = reading.to_str().unwrap();
    std::fs::write(&config, format!("version = 1\n[uids]\ngas = \"{UID}\"\n"))
        .unwrap();

    // A mapped name creates its entry, which the file writes without a uid.
    let created = sensors_ok(
        &config,
        &[
            "bind",
            "gas",
            "--file",
            file,
        ],
    );
    assert_eq!(created["binding"]["name"], "gas", "{created}");
    assert_eq!(created["binding"]["uid"], UID);
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(text.contains("[[dial]]\nname = \"gas\"\nfile = "), "{text}");
    // The UID finds the same entry rather than creating another.
    sensors_ok(
        &config,
        &[
            "backlight",
            UID,
            "--none",
        ],
    );
    let text = std::fs::read_to_string(&config).unwrap();
    assert_eq!(text.matches("[[dial]]").count(), 1, "{text}");

    // A rename takes the mapped name along.
    sensors_ok(
        &config,
        &[
            "name",
            "gas",
            "fuel",
        ],
    );
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(
        text.contains(&format!("[uids]\nfuel = \"{UID}\""))
            && !text.contains("gas"),
        "{text}"
    );
    assert_eq!(
        sensors_ok(&config, &["show"])["bindings"][0]["name"],
        "fuel"
    );
    let message = sensors_error(
        &config,
        &[
            "bind",
            "nope",
            "--file",
            file,
        ],
    );
    assert!(message.contains("[uids]"), "{message}");
}

#[test]
fn sensors_entries_are_named_and_found_by_name_uid_or_pattern() {
    let temp = TempDir::new();
    let config = temp.0.join("vu1.toml");
    let reading = temp.0.join("reading");
    std::fs::write(&reading, "42").unwrap();
    let file = reading.to_str().unwrap();
    let default_name = format!("dial_{UID}");

    let created = sensors_ok(
        &config,
        &[
            "bind",
            UID,
            "--file",
            file,
        ],
    );
    assert_eq!(
        created["binding"]["name"],
        default_name.as_str(),
        "{created}"
    );
    assert_eq!(created["binding"]["uid"], UID);
    assert_eq!(created["binding"]["sources"][0]["sink"]["kind"], "needle");

    let message = sensors_error(
        &config,
        &[
            "bind",
            "3031*",
            "--file",
            file,
        ],
    );
    assert!(message.contains("--name"), "{message}");
    let named = sensors_ok(
        &config,
        &[
            "bind",
            "3031*",
            "--file",
            file,
            "--name",
            "load",
        ],
    );
    assert_eq!(
        (&named["binding"]["name"], &named["binding"]["uid"]),
        (&"load".into(), &"3031*".into())
    );
    let message = sensors_error(
        &config,
        &[
            "bind",
            "gpu",
            "--file",
            file,
        ],
    );
    assert!(
        message.contains("no dial is named gpu")
            && message.contains("give the dial's UID"),
        "{message}"
    );
    let message = sensors_error(
        &config,
        &[
            "bind",
            UID,
            "--file",
            file,
            "--name",
            "other",
        ],
    );
    assert!(message.contains("vu1ctl sensors name"), "{message}");
    let message = sensors_error(
        &config,
        &[
            "bind",
            "aaaaaaaaaaaaaaaaaaaaaaaa",
            "--file",
            file,
            "--name",
            "load",
        ],
    );
    assert!(message.contains("taken"), "{message}");

    let renamed = sensors_ok(
        &config,
        &[
            "name",
            &default_name,
            "cpu",
        ],
    );
    assert_eq!(
        (&renamed["renamed"], &renamed["binding"]["name"]),
        (&default_name.as_str().into(), &"cpu".into())
    );
    let message = sensors_error(
        &config,
        &[
            "name",
            "cpu",
            "load",
        ],
    );
    assert!(message.contains("taken"), "{message}");
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(
        text.contains(&format!("name = \"cpu\"\nuid = \"{UID}\""))
            && !text.contains("dial_"),
        "{text}"
    );

    // Name, UID and pattern all reach the same entries.
    for (dial, name) in [
        ("cpu", "cpu"),
        (UID, "cpu"),
        ("load", "load"),
        ("3031*", "load"),
    ] {
        let set = sensors_ok(
            &config,
            &[
                "settings",
                dial,
                "--debug",
                "true",
            ],
        );
        assert_eq!(set["binding"]["name"], name, "{dial}");
    }
    let message = sensors_error(
        &config,
        &[
            "settings",
            "aaaa*",
            "--debug",
            "true",
        ],
    );
    assert!(message.contains("aaaa* has no entry"), "{message}");

    // Removing an entry by name leaves the others.
    let removed = sensors_ok(
        &config,
        &[
            "unbind",
            "load",
        ],
    );
    assert_eq!(removed["removed"], "load");
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(!text.contains("3031*") && text.contains(UID), "{text}");
}

#[test]
fn sensors_sources_are_added_redirected_and_removed() {
    let temp = TempDir::new();
    let config = temp.0.join("vu1.toml");
    let reading = temp.0.join("reading");
    std::fs::write(&reading, "42").unwrap();
    let file = reading.to_str().unwrap();
    std::fs::write(
        &config,
        format!("version = 1\n[[dial]]\nname = \"cpu\"\nuid = \"{UID}\"\nvalue = 50\n"),
    )
    .unwrap();
    let source = |extra: &[&'static str]| {
        let mut arguments: Vec<&str> = vec![
            "source",
            "add",
            "cpu",
            "--min",
            "0",
            "--max",
            "100",
        ];
        arguments.extend_from_slice(extra);
        arguments.extend_from_slice(&[
            "--file",
            file,
        ]);
        arguments
    };
    let sinks = |binding: &serde_json::Value| {
        binding["sources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|source| source["sink"]["kind"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };

    // A mark keeps the dial's own value; rules need a needle source.
    let barred = sensors_ok(
        &config,
        &source(&[
            "--sink",
            "bar",
        ]),
    )["binding"]
        .clone();
    assert_eq!(
        (barred["value"].as_u64(), sinks(&barred)),
        (Some(50), vec!["bar".to_owned()])
    );
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(
        text.contains("kind = \"bar\"") && !text.contains("thickness"),
        "the default thickness is left out: {text}"
    );
    let message = sensors_error(
        &config,
        &[
            "backlight",
            "cpu",
            "--rule",
            "60=green",
        ],
    );
    assert!(
        message.contains("backlight rules need a needle source"),
        "{message}"
    );

    // A needle source replaces the dial's value.
    let needled = sensors_ok(&config, &source(&[]))["binding"].clone();
    assert!(needled["value"].is_null(), "{needled}");
    assert_eq!(
        sinks(&needled),
        [
            "bar",
            "needle"
        ]
    );
    sensors_ok(
        &config,
        &[
            "backlight",
            "cpu",
            "--rule",
            "60=green",
        ],
    );

    for (extra, expected) in [
        (
            vec![
                "--sink",
                "number",
                "--x",
                "10",
            ],
            "a number sink needs --x and --y",
        ),
        (
            vec![
                "--sink",
                "bar",
                "--gap",
                "2",
            ],
            "--gap does not apply to a bar sink",
        ),
        (
            vec![
                "--suffix",
                "C",
            ],
            "--suffix does not apply to a needle sink",
        ),
    ] {
        let message = sensors_error(&config, &source(&extra));
        assert!(message.contains(expected), "{extra:?}: {message}");
    }
    let numbered = sensors_ok(
        &config,
        &source(&[
            "--sink",
            "number",
            "--x",
            "10",
            "--y",
            "100",
            "--decimals",
            "1",
            "--suffix",
            "C",
        ]),
    )["binding"]
        .clone();
    assert_eq!(
        numbered["sources"][2]["sink"],
        serde_json::json!({"kind": "number", "x": 10, "y": 100, "size": "10x14", "decimals": 1, "suffix": "C"})
    );

    // Another sink keeps the source's input; options it leaves out take the defaults.
    let arced = sensors_ok(
        &config,
        &[
            "source",
            "sink",
            "cpu",
            "1",
            "--sink",
            "arc-above",
            "--gap",
            "0",
        ],
    )["binding"]
        .clone();
    assert_eq!(
        arced["sources"][0]["sink"],
        serde_json::json!({"kind": "arc_above", "thickness": 4, "gap": 0, "label": ""})
    );
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(
        text.contains("kind = \"arc_above\"") && text.contains("gap = 0"),
        "{text}"
    );
    let message = sensors_error(
        &config,
        &[
            "source",
            "sink",
            "cpu",
            "2",
            "--sink",
            "bar",
        ],
    );
    assert!(
        message.contains("backlight rules need a needle source"),
        "the needle the rules follow stays: {message}"
    );

    // Rebinding a source keeps where it shows.
    let rebound = sensors_ok(
        &config,
        &[
            "bind",
            "cpu",
            "--file",
            file,
            "--source",
            "1",
            "--min",
            "0",
            "--max",
            "200",
        ],
    )["binding"]
        .clone();
    assert_eq!(
        (
            &rebound["sources"][0]["sink"]["kind"],
            &rebound["sources"][0]["max"]
        ),
        (&"arc_above".into(), &200.0.into())
    );
    let message = sensors_error(
        &config,
        &[
            "bind",
            "cpu",
            "--file",
            file,
            "--source",
            "5",
        ],
    );
    assert!(
        message.contains("give 1 to 3, or 4 to add one"),
        "{message}"
    );

    // A preset keeps the source's sink and gives the dial its face.
    let preset = sensors_ok(
        &config,
        &[
            "preset",
            "cpu",
            "net-in",
            "--interface",
            "eth9",
            "--source",
            "3",
        ],
    )["binding"]
        .clone();
    assert_eq!(
        (
            &preset["sources"][2]["preset"],
            &preset["sources"][2]["sink"]["kind"],
            &preset["face"]["title"]
        ),
        (&"net-in".into(), &"number".into(), &"NET IN".into()),
        "{preset}"
    );

    let removed = sensors_ok(
        &config,
        &[
            "source",
            "remove",
            "cpu",
            "1",
        ],
    )["binding"]
        .clone();
    assert_eq!(
        sinks(&removed),
        [
            "needle",
            "number"
        ],
        "later sources move up"
    );
    let message = sensors_error(
        &config,
        &[
            "source",
            "remove",
            "cpu",
            "3",
        ],
    );
    assert!(message.contains("give 1 to 2"), "{message}");
    let unbound = sensors_ok(
        &config,
        &[
            "unbind",
            "cpu",
            "--source",
            "2",
        ],
    )["binding"]
        .clone();
    assert_eq!(sinks(&unbound), ["needle"]);
}

#[test]
fn sensors_settings_are_inherited_until_a_source_sets_its_own() {
    let temp = TempDir::new();
    let config = temp.0.join("vu1.toml");
    let reading = temp.0.join("reading");
    std::fs::write(&reading, "42").unwrap();
    let file = reading.to_str().unwrap();
    std::fs::write(
        &config,
        format!(
            "version = 1\n[[dial]]\nname = \"cpu\"\nuid = \"{UID}\"\n\
             [[dial.source]]\nfile = {file:?}\nmin = 0\nmax = 100\n\
             [[dial.source]]\nfile = {file:?}\nmin = 0\nmax = 100\nsink = {{ kind = \"bar\" }}\n"
        ),
    )
    .unwrap();
    let dial = sensors_ok(
        &config,
        &[
            "settings",
            "cpu",
            "--poll-interval",
            "2m",
            "--delta",
            "5%",
            "--redraw-interval",
            "0",
        ],
    )["binding"]
        .clone();
    assert_eq!(
        dial["settings"],
        serde_json::json!({"poll_interval_ms": 120000, "redraw_interval_ms": 0, "delta": "5%"})
    );
    let own = sensors_ok(
        &config,
        &[
            "settings",
            "cpu",
            "--source",
            "2",
            "--delta",
            "2.5",
            "--debug",
            "false",
        ],
    )["binding"]
        .clone();
    assert_eq!(
        (
            &own["settings"]["delta"],
            &own["sources"][0]["settings"],
            &own["sources"][1]["settings"]
        ),
        (
            &"5%".into(),
            &serde_json::json!({}),
            &serde_json::json!({"debug": false, "delta": 2.5})
        )
    );
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(
        text.contains("poll_interval_ms = 120000")
            && text.contains("delta = \"5%\"")
            && text.contains("delta = 2.5")
            && text.contains("redraw_interval_ms = 0"),
        "{text}"
    );

    let unset = sensors_ok(
        &config,
        &[
            "settings",
            "cpu",
            "--delta",
            "inherit",
            "--poll-interval",
            "inherit",
        ],
    )["binding"]
        .clone();
    assert_eq!(
        (
            &unset["settings"],
            &unset["sources"][1]["settings"]["delta"]
        ),
        (&serde_json::json!({"redraw_interval_ms": 0}), &2.5.into()),
        "inherit unsets the dial's value only"
    );
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(
        !text.contains("\"5%\"") && !text.contains("poll_interval"),
        "{text}"
    );

    let message = sensors_error(
        &config,
        &[
            "settings",
            "cpu",
            "--source",
            "3",
            "--debug",
            "true",
        ],
    );
    assert!(message.contains("give 1 to 2"), "{message}");
    let message = sensors_error(
        &config,
        &[
            "settings",
            "cpu",
            "--timeout",
            "5s",
        ],
    );
    assert!(message.contains("runs a command"), "{message}");
    let message = sensors_error(
        &config,
        &[
            "settings",
            "cpu",
        ],
    );
    assert!(
        message.contains("--debug"),
        "a setting is needed: {message}"
    );
}

#[test]
fn sensors_show_and_preview_report_each_source() {
    let temp = TempDir::new();
    let config = temp.0.join("vu1.toml");
    let file = |name: &str, content: &str| {
        let path = temp.0.join(name);
        std::fs::write(&path, content).unwrap();
        path.to_str().unwrap().to_owned()
    };
    let (thirty, broken, seventy_five) =
        (file("a", "30"), file("b", "oops"), file("c", "75"));
    std::fs::write(
        &config,
        format!(
            "version = 1\n[[dial]]\nname = \"mix\"\nuid = \"{UID}\"\n\
             [[dial.source]]\nfile = {thirty:?}\nmin = 0\nmax = 60\n\
             [[dial.source]]\nfile = {seventy_five:?}\nmin = 0\nmax = 100\nsink = {{ kind = \"bar\" }}\n\
             [[dial.source]]\nfile = {broken:?}\nmin = 0\nmax = 10\n\
             [[dial]]\nname = \"plain\"\nuid = \"ffffffffffffffffffffffff\"\nvalue = 20\n"
        ),
    )
    .unwrap();
    let shown = sensors_ok(&config, &["show"]);
    let mix = &shown["bindings"][0];
    assert_eq!(
        (&mix["name"], &mix["percent"]),
        (&"mix".into(), &50.into()),
        "the last needle source with a reading drives the needle: {shown}"
    );
    let sources = mix["sources"].as_array().unwrap();
    let summary: Vec<_> = sources
        .iter()
        .map(|source| {
            (
                source["index"].as_u64().unwrap(),
                source["value"].as_f64(),
                source["percent"].as_u64(),
                source["error"].is_string(),
                source["sink"]["kind"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (1, Some(30.0), Some(50), false, "needle".to_owned()),
            (2, Some(75.0), Some(75), false, "bar".to_owned()),
            (3, None, None, true, "needle".to_owned()),
        ]
    );
    assert!(sources[0]["input"].as_str().unwrap().contains(&thirty));
    assert_eq!(shown["bindings"][1]["percent"], 20);

    let output = temp.0.join("mix.png");
    let previewed = sensors_ok(
        &config,
        &[
            "preview",
            "mix",
            "--output",
            output.to_str().unwrap(),
        ],
    );
    assert_eq!(
        (
            &previewed["min"],
            &previewed["max"],
            &previewed["errors"][0]["source"]
        ),
        (&0.0.into(), &60.0.into(), &3.into()),
        "{previewed}"
    );
    assert!(std::fs::read(&output).unwrap().starts_with(b"\x89PNG"));
    let message = sensors_error(
        &config,
        &[
            "preview",
            "plain",
            "--output",
            output.to_str().unwrap(),
        ],
    );
    assert!(message.contains("draws nothing"), "{message}");
}
