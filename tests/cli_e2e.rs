#![cfg(unix)]
mod ctl_support;

use std::io::Write;
use std::process::{
    Command,
    Stdio,
};

use ctl_support::{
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
/// Whether a hub write after the first `before` writes `matches`.
fn written(
    hub: &Hub,
    before: usize,
    matches: impl Fn(u8, &[u8]) -> bool,
) -> bool {
    hub.writes.lock().unwrap()[before..]
        .iter()
        .any(|(command, payload)| matches(*command, payload))
}
#[test]
fn every_dial_and_hub_command_speaks_the_real_tty_protocol() {
    let hub = Hub::new();
    let directory = TempDir::new();
    let serial = hub.path.to_str().unwrap();

    let before = hub.writes.lock().unwrap().len();
    assert!(
        ok(
            serial,
            &[
                "dial",
                "list"
            ]
        )
        .to_string()
        .contains(UID)
    );
    assert!(
        !written(&hub, before, |command, _| matches!(command, 3 | 0x13)),
        "discovery must not zero/off unrelated state"
    );
    let shown = ok(
        serial,
        &[
            "dial",
            "show",
            UID,
        ],
    );
    assert!(shown.to_string().contains(UID), "{shown}");
    assert!(shown.get("daemon_metadata").is_none(), "{shown}");
    for arguments in [
        &[
            "dial",
            "reload",
            UID,
        ][..],
        &[
            "dial",
            "identify",
            UID,
            "red",
        ],
        &[
            "dial",
            "behavior",
            UID,
            "responsive",
        ],
        &[
            "dial",
            "easing",
            "get",
            UID,
        ],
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
        &[
            "dial",
            "raw",
            UID,
            "65535",
        ],
        &[
            "dial",
            "calibrate",
            UID,
            "--half",
            "32768",
        ],
        &[
            "dial",
            "rx-buffer",
            UID,
        ],
        &[
            "hub",
            "scan",
        ],
        &[
            "hub",
            "i2c-scan",
        ],
        &[
            "hub",
            "provision",
        ],
        &[
            "hub",
            "power",
            "on",
        ],
        &[
            "hub",
            "reset",
        ],
    ] {
        ok(serial, arguments);
    }

    // One-shot writes return once the hub has acknowledged them.
    let before = hub.writes.lock().unwrap().len();
    ok(
        serial,
        &[
            "dial",
            "set",
            UID,
            "50",
        ],
    );
    assert!(written(&hub, before, |command, payload| command == 3
        && payload
            == [
                0,
                50
            ]));
    let before = hub.writes.lock().unwrap().len();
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
    assert!(
        written(&hub, before, |command, payload| command == 0x13
            && payload
                == [
                    0,
                    100,
                    0,
                    0,
                    100
                ]),
        "8-bit full red must be scaled exactly once; the unlit white byte is always 100"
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
    let before = hub.writes.lock().unwrap().len();
    ok(
        serial,
        &[
            "dial",
            "image",
            "set",
            UID,
            image.to_str().unwrap(),
        ],
    );
    assert!(
        written(&hub, before, |command, _| command == 0x0f),
        "the image data is sent"
    );
    assert!(
        written(&hub, before, |command, payload| command == 0x10
            && payload == [0]),
        "the uploaded image is shown"
    );

    // --global runs a per-dial command for every online dial.
    let before = hub.writes.lock().unwrap().len();
    let global = ok(
        serial,
        &[
            "dial",
            "set",
            "-g",
            "60",
        ],
    );
    assert_eq!(
        (
            global["global"].as_bool(),
            global["results"][0]["uid"].as_str()
        ),
        (Some(true), Some(UID)),
        "{global}"
    );
    assert!(written(&hub, before, |command, payload| command == 3
        && payload
            == [
                0,
                60
            ]));

    let before = hub.writes.lock().unwrap().len();
    let stream = cli(
        serial,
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
    let streamed: serde_json::Value =
        serde_json::from_slice(&stream.stdout).unwrap();
    assert_eq!(streamed["samples"], 3, "{streamed}");
    assert!(
        written(&hub, before, |command, payload| command == 3
            && payload
                == [
                    0,
                    75
                ]),
        "the last sample is delivered"
    );
    let before = hub.writes.lock().unwrap().len();
    let channel = cli(
        serial,
        &[
            "dial",
            "stream",
            UID,
            "--stdin",
            "--field",
            "green",
        ],
        Some(b"255\n"),
    );
    assert!(
        channel.status.success(),
        "{}",
        String::from_utf8_lossy(&channel.stderr)
    );
    assert!(
        written(&hub, before, |command, payload| command == 0x13
            && payload.get(2) == Some(&100)),
        "--field green drives the green channel"
    );
    for (input, why) in [
        (&b"101\n"[..], "a needle above 100 %"),
        (b"-1\n", "a signed number"),
        (b"1.5\n", "a fraction"),
    ] {
        let rejected = cli(
            serial,
            &[
                "dial",
                "stream",
                UID,
                "--stdin",
            ],
            Some(input),
        );
        assert_eq!(rejected.status.code(), Some(2), "accepted {why}");
    }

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
        "software reapplication requires explicit state"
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
    let invalid = cli(
        serial,
        &[
            "dial",
            "set",
            UID,
            "101",
        ],
        None,
    );
    assert_eq!(
        invalid.status.code(),
        Some(2),
        "typed validation must reject percent 101"
    );
}

#[test]
fn dial_list_names_dials_by_their_vu1_toml_entry() {
    let hub = Hub::new();
    let temp = TempDir::new();
    let config = temp.0.join("vu1.toml");
    let list = |json: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_vu1ctl"));
        if json {
            command.arg("--json");
        }
        command
            .args([
                "-t",
                hub.path.to_str().unwrap(),
                "--sensors-config",
                config.to_str().unwrap(),
                "dial",
                "list",
            ])
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let human = |output: std::process::Output| {
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };

    // Without an entry the dial is listed by UID alone.
    let unnamed = human(list(false));
    let line = unnamed.lines().find(|line| line.contains(UID)).unwrap();
    assert!(line.ends_with("  -"), "{unnamed}");

    std::fs::write(
        &config,
        format!(
            "version = 1\n[[dial]]\nname = \"cpu_load\"\nuid = \"{UID}\"\n"
        ),
    )
    .unwrap();
    let named = human(list(false));
    let line = named.lines().find(|line| line.contains(UID)).unwrap();
    assert!(line.ends_with("  cpu_load"), "{named}");
    let listed = list(true);
    assert!(listed.status.success(), "{listed:?}");
    let listed: serde_json::Value =
        serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(
        (&listed["dials"][0]["uid"], &listed["dials"][0]["entry"]),
        (&serde_json::json!(UID), &serde_json::json!("cpu_load")),
        "{listed}"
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
fn cli_json_validation_has_stable_usage_exit() {
    // Each is refused before the (missing) serial port is opened, which would
    // otherwise fail with a transport error (exit 3).
    for arguments in [
        vec![
            "--json",
            "-t",
            "./missing-serial-device",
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
            "-a",
            "-t",
            "./missing-serial-device",
            "dial",
            "list",
        ],
        vec![
            "--json",
            "-t",
            "./missing-serial-device",
            "--timeout-ms",
            "0",
            "dial",
            "list",
        ],
        vec![
            "--json",
            "-t",
            "./missing-serial-device",
            "--timeout-ms",
            "300001",
            "dial",
            "list",
        ],
        vec![
            "--json",
            "-t",
            "./missing-serial-device",
            "dial",
            "stream",
            UID,
            "--stdin",
            "--field",
            "white",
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
        let output = cli("./missing-serial-device", &arguments, None);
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
            "set",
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
fn a_vu1_toml_with_a_daemon_table_stops_commands_before_the_hub() {
    let hub = Hub::new();
    let temp = TempDir::new();
    std::fs::create_dir(temp.0.join("vu1")).unwrap();
    let config = temp.0.join("vu1").join("vu1.toml");
    std::fs::write(
        &config,
        format!("version = 1\n\n[daemon]\nserial_port = \"/dev/ttyUSB0\"\n\n[[dial]]\nname = \"cpu\"\nuid = \"{UID}\"\n"),
    )
    .unwrap();
    let serial = hub.path.to_str().unwrap();
    let path = config.to_str().unwrap();
    for arguments in [
        // The user's vu1.toml is the default --sensors-config.
        &[
            "-t",
            serial,
            "dial",
            "list",
        ][..],
        &[
            "-t",
            serial,
            "--sensors-config",
            path,
            "hub",
            "compare",
        ],
        &[
            "-t",
            serial,
            "--sensors-config",
            path,
            "-p",
            "dial",
            "set",
            UID,
            "50",
        ],
    ] {
        let output = configured(&temp.0, arguments);
        assert_eq!(output.status.code(), Some(2), "{arguments:?}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("unknown field `daemon`"),
            "{arguments:?}: {output:?}"
        );
    }
    assert!(
        hub.writes.lock().unwrap().is_empty(),
        "an unusable vu1.toml stops the command before the hub is used"
    );
    // Commands that never read vu1.toml are unaffected.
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
}

#[test]
fn the_hub_is_used_only_when_selected() {
    let hub = Hub::new();
    let temp = TempDir::new();
    std::fs::create_dir(temp.0.join("vu1")).unwrap();
    let config = temp.0.join("vu1").join("vu1.toml");
    let unselected = "no hub selected";
    let auto_serial =
        |value: &str| format!("version = 1\nauto_serial = {value}\n");
    let list = |arguments: &[&str]| {
        let output = configured(&temp.0, arguments);
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };

    // Neither -t, -a nor auto_serial: no serial device is looked for, with or
    // without a vu1.toml.
    for setting in [
        None,
        Some("false"),
    ] {
        if let Some(value) = setting {
            std::fs::write(&config, auto_serial(value)).unwrap();
        }
        for command in [
            &[
                "dial",
                "list",
            ][..],
            &[
                "sensors",
                "run",
                "--once",
            ],
            &[
                "demo",
                "--duration",
                "1s",
            ],
        ] {
            let (code, stderr) = list(command);
            assert_eq!(code, Some(2), "{setting:?} {command:?}: {stderr}");
            assert!(
                stderr.contains(unselected),
                "{setting:?} {command:?}: {stderr}"
            );
        }
    }
    // -t still selects the port.
    let (code, stderr) = list(&[
        "-t",
        hub.path.to_str().unwrap(),
        "dial",
        "list",
    ]);
    assert_eq!(code, Some(0), "{stderr}");
    // auto_serial = true of the vu1.toml a command reads asks for discovery,
    // as -a does; whether a hub is attached here does not matter.
    let other = temp.0.join("other.toml");
    std::fs::write(&other, auto_serial("true")).unwrap();
    for command in [
        &[
            "-a",
            "dial",
            "list",
        ][..],
        &[
            "--sensors-config",
            other.to_str().unwrap(),
            "dial",
            "list",
        ],
    ] {
        let (_, stderr) = list(command);
        assert!(!stderr.contains(unselected), "{command:?}: {stderr}");
    }
    // A malformed value stops commands that reach the hub, not the others.
    std::fs::write(&config, auto_serial("\"yes\"")).unwrap();
    let (code, stderr) = list(&[
        "dial",
        "list",
    ]);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(stderr.contains("auto_serial"), "{stderr}");
    assert_eq!(
        list(&[
            "completions",
            "bash"
        ])
        .0,
        Some(0)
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
            "./missing-serial-device",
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
        serde_json::json!({"kind": "arc_above", "thickness": 4, "gap": 0, "label": "", "range": "own", "curve": "linear"})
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
