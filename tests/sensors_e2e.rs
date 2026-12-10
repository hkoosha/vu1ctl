#![cfg(unix)]
mod ctl_support;

use std::os::unix::fs::PermissionsExt;
use std::path::{
    Path,
    PathBuf,
};
use std::process::{
    Child,
    Command,
    Output,
    Stdio,
};
use std::time::{
    Duration,
    Instant,
};

use ctl_support::{
    Hub,
    TempDir,
    UID,
};

const SENSOR: &str = "testchip-isa-0290/temp1_input";
const PERCENT: u8 = 0x03;
const BACKLIGHT: u8 = 0x13;
const SHOW: u8 = 0x10;

fn vu1ctl(arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_vu1ctl"))
        .args(arguments)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}
fn json(arguments: &[&str]) -> serde_json::Value {
    let output = vu1ctl(arguments);
    assert!(
        output.status.success(),
        "{arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}
/// A stand-in for lm-sensors printing `sensors -j` output, including its non-JSON `NaN`.
fn fake_sensors(
    directory: &Path,
    celsius: &str,
) -> (PathBuf, PathBuf) {
    let value = directory.join("celsius");
    std::fs::write(&value, celsius).unwrap();
    let script = directory.join("sensors");
    std::fs::write(&script, format!(
        "#!/bin/sh\nprintf '{{\"testchip-isa-0290\":{{\"Adapter\":\"ISA adapter\",\"CPU\":{{\"temp1_input\":%s,\"temp1_max\":95.000000,\"temp1_crit\":NaN}}}}}}\\n' \"$(cat {})\"\n",
        value.display())).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .unwrap();
    (script, value)
}
fn sensors_config(
    directory: &Path,
    script: &Path,
    interval_ms: u32,
) -> PathBuf {
    let path = directory.join("vu1.toml");
    std::fs::write(&path, format!(
        "version = 1\ninterval_ms = {interval_ms}\nsource = \"sensors\"\nsensors_command = {:?}\n\n[[dial]]\nname = \"cpu\"\nuid = \"{UID}\"\nbacklight = \"rules\"\nrules = [{{ up_to = 50, red = 0, green = 255, blue = 0 }}, {{ up_to = 100, red = 255, green = 0, blue = 0 }}]\n\n[[dial.source]]\nsensor = \"{SENSOR}\"\nmin = 30.0\nmax = 90.0\n",
        script.to_str().unwrap())).unwrap();
    path
}
fn count(
    hub: &Hub,
    command: u8,
    payload: &[u8],
) -> usize {
    hub.writes
        .lock()
        .unwrap()
        .iter()
        .filter(|(c, p)| *c == command && p == payload)
        .count()
}
fn wait_for(
    hub: &Hub,
    command: u8,
    payload: &[u8],
    at_least: usize,
) {
    // Generous: `sensors run` provisions the hub before its first tick, and CI runners can be slow.
    let deadline = Instant::now() + Duration::from_secs(20);
    while count(hub, command, payload) < at_least {
        assert!(
            Instant::now() < deadline,
            "hub never received command {command:#04x} {payload:?} ({at_least} times)"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn terminate(mut child: Child) {
    // SAFETY: kill sends SIGTERM to the owned live child, not the current process.
    assert_eq!(
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) },
        0
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "sensors run exited with {status}");
            return;
        }
        assert!(Instant::now() < deadline, "sensors run ignored SIGTERM");
        std::thread::sleep(Duration::from_millis(10));
    }
}
/// Replaces `path`'s content at once, so a tick never reads it half written.
fn put(
    path: &Path,
    text: &str,
) {
    let staged = path.with_extension("new");
    std::fs::write(&staged, text).unwrap();
    std::fs::rename(&staged, path).unwrap();
}
/// How many times the hub received `command`, whatever its payload.
fn writes(
    hub: &Hub,
    command: u8,
) -> usize {
    hub.writes
        .lock()
        .unwrap()
        .iter()
        .filter(|(c, _)| *c == command)
        .count()
}
/// `sensors run` on `config`, straight to the hub's serial port.
fn run_direct(
    hub: &Hub,
    config: &Path,
) -> Running {
    Running(Some(
        Command::new(env!("CARGO_BIN_EXE_vu1ctl"))
            .args([
                "-t",
                hub.path.to_str().unwrap(),
                "sensors",
                "--config",
                config.to_str().unwrap(),
                "run",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    ))
}

#[test]
fn once_scales_and_colours_over_serial() {
    let hub = Hub::new();
    let directory = TempDir::new();
    let serial = hub.path.to_str().unwrap();
    let (script, celsius) = fake_sensors(&directory.0, "60.000000");
    let config = sensors_config(&directory.0, &script, 200);
    let config = config.to_str().unwrap();

    let listed = json(&[
        "--json",
        "sensors",
        "--config",
        config,
        "list",
    ]);
    assert_eq!(
        listed["readings"].as_array().unwrap().len(),
        1,
        "limits are listed only with --all: {listed}"
    );
    assert_eq!(listed["readings"][0]["id"], SENSOR);
    assert_eq!(
        json(&[
            "--json",
            "sensors",
            "--config",
            config,
            "list",
            "--all"
        ])["readings"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    let shown = json(&[
        "--json",
        "sensors",
        "--config",
        config,
        "show",
    ]);
    assert_eq!(shown["bindings"][0]["percent"], 50);
    let rejected = vu1ctl(&[
        "--json",
        "-t",
        serial,
        "sensors",
        "--config",
        config,
        "show",
    ]);
    assert_eq!(
        rejected.status.code(),
        Some(2),
        "show never contacts a dial, so -t is a usage error"
    );

    // 60 °C on a 30..90 scale is 50 %; the 50 % rule is green, scaled once to firmware percent.
    let once = json(&[
        "--json",
        "-t",
        serial,
        "sensors",
        "--config",
        config,
        "run",
        "--once",
    ]);
    assert_eq!(once["bindings"][0]["status"], "delivered", "{once}");
    assert_eq!(
        (
            &once["bindings"][0]["name"],
            &once["bindings"][0]["sources"][0]["index"],
            &once["bindings"][0]["sources"][0]["value"],
            &once["bindings"][0]["sources"][0]["shown"],
            &once["bindings"][0]["sources"][0]["min"],
            &once["bindings"][0]["sources"][0]["max"],
        ),
        (
            &"cpu".into(),
            &1.into(),
            &60.0.into(),
            &60.0.into(),
            &30.0.into(),
            &90.0.into()
        ),
        "{once}"
    );
    assert_eq!(
        count(
            &hub,
            PERCENT,
            &[
                0,
                50
            ]
        ),
        1
    );
    assert_eq!(
        count(
            &hub,
            BACKLIGHT,
            &[
                0,
                0,
                100,
                0,
                100
            ]
        ),
        1
    );
    std::fs::write(&celsius, "90.000000").unwrap();
    let direct = json(&[
        "--json",
        "-t",
        serial,
        "sensors",
        "--config",
        config,
        "run",
        "--once",
    ]);
    assert_eq!(direct["bindings"][0]["percent"], 100, "{direct}");
    assert_eq!(
        count(
            &hub,
            PERCENT,
            &[
                0,
                100
            ]
        ),
        1
    );
    assert_eq!(
        count(
            &hub,
            BACKLIGHT,
            &[
                0,
                100,
                0,
                0,
                100
            ]
        ),
        1
    );

    std::fs::write(&celsius, "NaN").unwrap();
    let (zeros, shows) = (
        count(
            &hub,
            PERCENT,
            &[
                0,
                0,
            ],
        ),
        count(&hub, SHOW, &[0]),
    );
    let stale = vu1ctl(&[
        "--json",
        "-t",
        serial,
        "sensors",
        "--config",
        config,
        "run",
        "--once",
    ]);
    assert_eq!(
        stale.status.code(),
        Some(4),
        "an unreadable sensor fails --once"
    );
    assert_eq!(
        (
            count(
                &hub,
                PERCENT,
                &[
                    0,
                    0
                ]
            ),
            count(&hub, SHOW, &[0])
        ),
        (zeros, shows + 1),
        "an unreadable reading shows ERROR and leaves the needle alone"
    );
}

#[test]
fn command_inputs_drive_dials_and_stall_while_they_fail() {
    let hub = Hub::new();
    let directory = TempDir::new();
    let serial = hub.path.to_str().unwrap();
    let shows = count(&hub, SHOW, &[0]);
    let value = directory.0.join("value");
    std::fs::write(&value, "75\n").unwrap();
    let config = directory.0.join("vu1.toml");
    std::fs::write(&config, format!(
        "version = 1\ninterval_ms = 200\n\n[[dial]]\nname = \"load\"\nuid = \"{UID}\"\nface = {{ title = \"LOAD\", unit = \"%\" }}\n\n[[dial.source]]\ncommand = [\"cat\", {:?}]\nmin = 50.0\nmax = 100.0\n",
        value.to_str().unwrap())).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_vu1ctl"))
        .args([
            "-t",
            serial,
            "sensors",
            "--config",
            config.to_str().unwrap(),
            "run",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();

    // 75 on 50..100: the labelled face, then the needle at 50 %.
    wait_for(&hub, SHOW, &[0], shows + 1);
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            50,
        ],
        1,
    );
    // Output that is not a number: the ERROR face, the needle left at 50 %.
    let zeros = count(
        &hub,
        PERCENT,
        &[
            0,
            0,
        ],
    );
    std::fs::write(&value, "busy\n").unwrap();
    wait_for(&hub, SHOW, &[0], shows + 2);
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        count(
            &hub,
            PERCENT,
            &[
                0,
                0
            ]
        ),
        zeros
    );
    assert_eq!(
        count(
            &hub,
            PERCENT,
            &[
                0,
                50
            ]
        ),
        1
    );
    // Recovered: the labelled face again and the needle at 100 %.
    std::fs::write(&value, "100\n").unwrap();
    wait_for(&hub, SHOW, &[0], shows + 3);
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            100,
        ],
        1,
    );
    terminate(child);
}

#[test]
fn failing_inputs_back_off_unless_turned_off() {
    let hub = Hub::new();
    let directory = TempDir::new();
    let (slow, fast) = (directory.0.join("slow"), directory.0.join("fast"));
    // Each run leaves a line behind and prints no number.
    let failing = |runs: &Path| {
        format!(
            "[\"sh\", \"-c\", {:?}]",
            format!("echo >> '{}'; echo busy", runs.display())
        )
    };
    let config = directory.0.join("vu1.toml");
    std::fs::write(&config, format!(
        "version = 1\ninterval_ms = 200\n\n[[dial]]\nname = \"pair\"\nuid = \"{UID}\"\n\n[[dial.source]]\ncommand = {}\nmin = 0\nmax = 100\n\n[[dial.source]]\ncommand = {}\nmin = 0\nmax = 100\nbackoff = false\n",
        failing(&slow),
        failing(&fast),
    )).unwrap();
    let mut running = run_direct(&hub, &config);
    let runs = |path: &Path| {
        std::fs::read_to_string(path).map_or(0, |text| text.lines().count())
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while runs(&fast) < 15 {
        assert!(
            Instant::now() < deadline,
            "the input without backoff stalled"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    terminate(running.0.take().unwrap());
    // 15 ticks of 200 ms take 3 s: retries 1, 2 and 4 s apart fit at most 3.
    assert!(
        (1..=3).contains(&runs(&slow)),
        "the default backoff waits 1 s, then 2 s, ... ({} runs against {})",
        runs(&slow),
        runs(&fast)
    );
}

#[test]
#[cfg(feature = "source_json")]
fn dial_debug_reports_jq_result_and_the_percentage_delivered() {
    let hub = Hub::new();
    let directory = TempDir::new();
    let serial = hub.path.to_str().unwrap();
    let value = directory.0.join("value.json");
    std::fs::write(&value, "[95,75]").unwrap();
    let config = directory.0.join("vu1.toml");
    let write_config = |debug: bool| {
        std::fs::write(&config, format!(
            "version = 1\n[[dial]]\nname = \"load\"\nuid = \"{UID}\"\ndebug = {debug}\n[[dial.source]]\nfile = {:?}\nfilter = \".[]\"\nmin = 20\nmax = 120\n",
            value.to_str().unwrap())).unwrap();
    };
    let run = || {
        let output = Command::new(env!("CARGO_BIN_EXE_vu1ctl"))
            .args([
                "--json",
                "-t",
                serial,
                "sensors",
                "--config",
                config.to_str().unwrap(),
                "run",
                "--once",
            ])
            .env("RUST_LOG", "off")
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: serde_json::Value =
            serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["bindings"][0]["sources"][0]["value"], 95.0);
        assert_eq!(result["bindings"][0]["percent"], 75);
        String::from_utf8(output.stderr).unwrap()
    };
    write_config(false);
    assert!(!run().contains("dial_debug"));
    write_config(true);
    // Rewriting a different setting must keep the per-dial debug flag.
    json(&[
        "--json",
        "sensors",
        "--config",
        config.to_str().unwrap(),
        "backlight",
        "load",
        "--none",
    ]);
    let stderr = run();
    eprintln!("{stderr}");
    assert!(stderr.contains("[95,75]"), "{stderr}");
    assert!(stderr.contains("filter=\".[]\""), "{stderr}");
    assert!(stderr.contains("jq=95"), "{stderr}");
    assert!(stderr.contains("reading=Some(95.0)"), "{stderr}");
    assert!(stderr.contains("min=Some(20.0)"), "{stderr}");
    assert!(stderr.contains("max=Some(120.0)"), "{stderr}");
    assert!(stderr.contains("percent=Some(75)"), "{stderr}");
    // Debug lines name the dial by its entry, never by its UID.
    assert!(
        stderr.lines().any(|line| line.contains("dial=load")
            && line.contains("source evaluated")
            && line.contains("source=1")
            && line.contains("shown=Some(95.0)")),
        "{stderr}"
    );
    assert!(
        stderr.lines().any(|line| line.contains("dial=load")
            && line.contains("needle update admitted")
            && line.contains("percent=75")),
        "{stderr}"
    );
    assert!(!stderr.contains(UID), "{stderr}");
    // Each run delivers the percentage once, without dedup across runs.
    assert_eq!(
        count(
            &hub,
            PERCENT,
            &[
                0,
                75
            ]
        ),
        2
    );
}

#[test]
#[cfg(feature = "source_json")]
fn dial_debug_logs_only_changes() {
    use std::io::{
        BufRead,
        BufReader,
    };
    use std::sync::{
        Arc,
        Mutex,
    };

    let hub = Hub::new();
    let directory = TempDir::new();
    let value = directory.0.join("value.json");
    std::fs::write(&value, "[95,75]").unwrap();
    let config = directory.0.join("vu1.toml");
    std::fs::write(&config, format!(
        "version = 1\ninterval_ms = 200\n[[dial]]\nname = \"load\"\nuid = \"{UID}\"\ndebug = true\n[[dial.source]]\nfile = {:?}\nfilter = \".[0]\"\nmin = 20\nmax = 120\n",
        value.to_str().unwrap())).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_vu1ctl"))
        .args([
            "-t",
            hub.path.to_str().unwrap(),
            "sensors",
            "--config",
            config.to_str().unwrap(),
            "run",
        ])
        .env("RUST_LOG", "off")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let reader = {
        let lines = Arc::clone(&lines);
        let stderr = child.stderr.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                lines.lock().unwrap().push(line.unwrap());
            }
        })
    };
    let counts = || {
        let lines = lines.lock().unwrap();
        let count = |message: &str| {
            lines.iter().filter(|line| line.contains(message)).count()
        };
        (count("input read"), count("dial evaluated"))
    };
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            75,
        ],
        1,
    );
    std::thread::sleep(Duration::from_millis(500));
    let (reads, evaluations) = counts();
    assert!(
        reads >= 1 && evaluations >= 1,
        "{:?}",
        lines.lock().unwrap()
    );
    // Ticks with the same output log nothing more.
    std::thread::sleep(Duration::from_millis(1000));
    assert_eq!(
        counts(),
        (reads, evaluations),
        "{:?}",
        lines.lock().unwrap()
    );
    // New output the filter ignores: the read logs again, the dial does not.
    std::fs::write(&value, "[95,76]").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while counts().0 == reads {
        assert!(
            Instant::now() < deadline,
            "the changed output was not logged"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(1000));
    assert_eq!(
        counts(),
        (reads + 1, evaluations),
        "{:?}",
        lines.lock().unwrap()
    );
    terminate(child);
    reader.join().unwrap();
    let lines = lines.lock().unwrap();
    let read = lines
        .iter()
        .rfind(|line| line.contains("input read"))
        .unwrap();
    assert!(read.contains(r#"output="[95,76]""#), "{read}");
    assert!(read.contains(r#"filter=".[0]""#), "{read}");
    assert!(read.contains("jq=95"), "{read}");
    assert!(read.contains("reading=Ok("), "{read}");
}

#[test]
#[cfg(target_os = "linux")]
fn reloads_log_what_changed_and_presets_log_a_find_once() {
    use std::io::{
        BufRead,
        BufReader,
    };
    use std::sync::{
        Arc,
        Mutex,
    };

    let hub = Hub::new();
    let directory = TempDir::new();
    let config = directory.0.join("vu1.toml");
    let first = format!(
        "version = 1\ninterval_ms = 200\n[[dial]]\nname = \"load\"\nuid = \"{UID}\"\npreset = \"cpu-load\"\n"
    );
    put(&config, &first);
    let mut child = Command::new(env!("CARGO_BIN_EXE_vu1ctl"))
        .args([
            "-t",
            hub.path.to_str().unwrap(),
            "sensors",
            "--config",
            config.to_str().unwrap(),
            "run",
        ])
        .env_remove("RUST_LOG")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let reader = {
        let lines = Arc::clone(&lines);
        let stderr = child.stderr.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                lines.lock().unwrap().push(line.unwrap());
            }
        })
    };
    let count = |text: &str| {
        lines
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.contains(text))
            .count()
    };
    let finds = || count("preset=\"cpu-load\"");
    let wait = |text: &str| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while count(text) == 0 {
            assert!(
                Instant::now() < deadline,
                "no {text:?} in {:#?}",
                lines.lock().unwrap()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    wait("preset=\"cpu-load\"");
    assert_eq!(finds(), 1);

    put(&config, &format!("# a comment\n{first}delta = \"5%\"\n"));
    wait("dial load: delta: (unset) → \"5%\"");
    assert_eq!(count("configuration reloaded"), 1);
    // The reloaded preset looks its input up again and finds the same one.
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(finds(), 1, "{:#?}", lines.lock().unwrap());

    put(
        &config,
        &format!("# another comment\n{first}delta = \"5%\"\n"),
    );
    wait("no setting changed");
    terminate(child);
    reader.join().unwrap();
}

#[test]
fn no_reload_keeps_the_configuration_read_at_startup() {
    for no_reload in [
        false,
        true,
    ] {
        let hub = Hub::new();
        let directory = TempDir::new();
        let serial = hub.path.to_str().unwrap();
        let value = directory.0.join("value");
        std::fs::write(&value, "75\n").unwrap();
        let config = directory.0.join("vu1.toml");
        let write_config = |max: &str| {
            put(
                &config,
                &format!(
                    "version = 1\ninterval_ms = 200\n\n[[dial]]\nname = \"load\"\nuid = \"{UID}\"\n\n[[dial.source]]\ncommand = [\"cat\", {:?}]\nmin = 50.0\nmax = {max}\n",
                    value.to_str().unwrap()
                ),
            );
        };
        write_config("100.0");
        let config = config.to_str().unwrap();
        let log = directory.0.join("stderr");
        let mut arguments = vec![
            "-t",
            serial,
            "sensors",
            "--config",
            config,
            "run",
        ];
        if no_reload {
            arguments.push("--no-reload");
        }
        let mut running = Running(Some(
            Command::new(env!("CARGO_BIN_EXE_vu1ctl"))
                .args(&arguments)
                .env_remove("RUST_LOG")
                .env("NO_COLOR", "1")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(std::fs::File::create(&log).unwrap())
                .spawn()
                .unwrap(),
        ));
        // 75 on 50..100: the needle at 50 %.
        wait_for(
            &hub,
            PERCENT,
            &[
                0,
                50,
            ],
            1,
        );
        // 75 on 50..150 would put it at 25 %.
        write_config("150.0");
        if no_reload {
            // Several ticks pass on the startup range: a new reading still
            // goes out, scaled on 50..100.
            std::thread::sleep(Duration::from_millis(600));
            std::fs::write(&value, "100\n").unwrap();
            wait_for(
                &hub,
                PERCENT,
                &[
                    0,
                    100,
                ],
                1,
            );
            assert_eq!(
                count(
                    &hub,
                    PERCENT,
                    &[
                        0,
                        25
                    ]
                ),
                0
            );
        }
        else {
            wait_for(
                &hub,
                PERCENT,
                &[
                    0,
                    25,
                ],
                1,
            );
        }
        terminate(running.0.take().unwrap());
        let stderr = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            stderr.contains("configuration reloaded"),
            !no_reload,
            "--no-reload={no_reload}: {stderr}"
        );
    }
}

#[test]
fn no_reload_with_once_is_a_usage_error() {
    let hub = Hub::new();
    let directory = TempDir::new();
    let (script, _) = fake_sensors(&directory.0, "60.000000");
    let config = sensors_config(&directory.0, &script, 200);
    let config = config.to_str().unwrap();
    let serial = hub.path.to_str().unwrap();
    for prefix in [
        &[
            "sensors",
            "--config",
            config,
            "run",
        ][..],
        &[
            "run",
            "--config",
            config,
        ],
    ] {
        let arguments = [
            &[
                "-t",
                serial,
            ][..],
            prefix,
            &[
                "--once",
                "--no-reload",
            ],
        ]
        .concat();
        assert_eq!(vu1ctl(&arguments).status.code(), Some(2), "{arguments:?}");
    }
    assert!(
        hub.writes.lock().unwrap().is_empty(),
        "a usage error never opens the port"
    );
}

#[test]
fn poll_interval_keeps_the_last_reading_until_it_passes() {
    let hub = Hub::new();
    let directory = TempDir::new();
    let serial = hub.path.to_str().unwrap();
    let value = directory.0.join("value");
    std::fs::write(&value, "75\n").unwrap();
    // Each run of the command leaves a line in `reads`.
    let reads = directory.0.join("reads");
    let script = directory.0.join("read");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho >> {:?}\ncat {:?}\n",
            reads.to_str().unwrap(),
            value.to_str().unwrap()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .unwrap();
    let config = directory.0.join("vu1.toml");
    std::fs::write(&config, format!(
        "version = 1\ninterval_ms = 200\n\n[[dial]]\nname = \"load\"\nuid = \"{UID}\"\n\n[[dial.source]]\ncommand = [{:?}]\nmin = 50.0\nmax = 100.0\n",
        script.to_str().unwrap())).unwrap();
    let config = config.to_str().unwrap();
    let edit = |arguments: &[&str]| {
        let mut all = vec![
            "--json",
            "sensors",
            "--config",
            config,
            "settings",
            "load",
        ];
        all.extend_from_slice(arguments);
        json(&all)
    };
    assert!(
        !vu1ctl(&[
            "sensors",
            "--config",
            config,
            "settings",
            "load",
            "--poll-interval",
            "0s"
        ])
        .status
        .success()
    );
    assert_eq!(
        edit(&[
            "--poll-interval",
            "2s"
        ])["binding"]["settings"]["poll_interval_ms"],
        2000
    );
    let read_count = || {
        std::fs::read_to_string(&reads).map_or(0, |text| text.lines().count())
    };

    let child = Command::new(env!("CARGO_BIN_EXE_vu1ctl"))
        .args([
            "-t",
            serial,
            "sensors",
            "--config",
            config,
            "run",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    // 75 on 50..100: the needle at 50 %.
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            50,
        ],
        1,
    );
    let first = Instant::now();
    std::fs::write(&value, "100\n").unwrap();
    // Ticks within the interval keep the first reading and run nothing.
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(
        count(
            &hub,
            PERCENT,
            &[
                0,
                100
            ]
        ),
        0
    );
    assert_eq!(read_count(), 1);
    // Once it passes, the input is read again.
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            100,
        ],
        1,
    );
    assert!(first.elapsed() >= Duration::from_millis(1500));
    assert!(read_count() >= 2);
    terminate(child);

    assert_eq!(
        edit(&[
            "--poll-interval",
            "inherit"
        ])["binding"]["settings"]["poll_interval_ms"],
        serde_json::Value::Null
    );
}

#[test]
fn run_draws_generated_faces_and_follows_the_auto_range() {
    let hub = Hub::new();
    let directory = TempDir::new();
    let serial = hub.path.to_str().unwrap();
    let shows = count(&hub, SHOW, &[0]);
    let (script, celsius) = fake_sensors(&directory.0, "40.000000");
    let config = directory.0.join("vu1.toml");
    std::fs::write(&config, format!(
        "version = 1\ninterval_ms = 200\nsensors_command = {:?}\n\n[[dial]]\nname = \"cpu\"\nuid = \"{UID}\"\nface = {{ title = \"CPU TEMP\", unit = \"°C\" }}\n\n[[dial.source]]\nsensor = \"{SENSOR}\"\nmin = 30.0\nmax = 95.0\nauto_range = {{ window_ms = 2000, settle_ms = 1000, min_zoom = 8.0 }}\n",
        script.to_str().unwrap())).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_vu1ctl"))
        .args([
            "-t",
            serial,
            "sensors",
            "--config",
            config.to_str().unwrap(),
            "run",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();

    // 40 °C on the configured 30..95 range: a face labelled for it and the needle at 15 %.
    wait_for(&hub, SHOW, &[0], shows + 1);
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            15,
        ],
        1,
    );
    // After the 2 s window the range refits around the steady reading (36..44): a new face, needle centred.
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            50,
        ],
        1,
    );
    wait_for(&hub, SHOW, &[0], shows + 2);
    // A reading held outside the range for the 1 s settle time widens it to include the excursion.
    std::fs::write(&celsius, "80.000000").unwrap();
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            100,
        ],
        1,
    );
    wait_for(&hub, SHOW, &[0], shows + 3);
    terminate(child);
}

#[test]
fn run_sends_only_changed_readings() {
    let hub = Hub::new();
    let directory = TempDir::new();
    let serial = hub.path.to_str().unwrap();
    let (script, celsius) = fake_sensors(&directory.0, "60.000000");
    let config = sensors_config(&directory.0, &script, 200);
    let child = Command::new(env!("CARGO_BIN_EXE_vu1ctl"))
        .args([
            "-t",
            serial,
            "sensors",
            "--config",
            config.to_str().unwrap(),
            "run",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();

    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            50,
        ],
        1,
    );
    std::thread::sleep(Duration::from_millis(1000));
    assert_eq!(
        count(
            &hub,
            PERCENT,
            &[
                0,
                50
            ]
        ),
        1,
        "unchanged readings are not resent every tick"
    );
    assert_eq!(
        count(
            &hub,
            BACKLIGHT,
            &[
                0,
                0,
                100,
                0,
                100
            ]
        ),
        1
    );

    std::fs::write(&celsius, "75.000000").unwrap();
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            75,
        ],
        1,
    );
    wait_for(
        &hub,
        BACKLIGHT,
        &[
            0,
            100,
            0,
            0,
            100,
        ],
        1,
    );
    terminate(child);
}

#[test]
fn hwmon_source_edits_config_and_streams_directly() {
    let hub = Hub::new();
    let directory = TempDir::new();
    // A chip without a device link is virtual in libsensors naming.
    let chip = directory.0.join("sys/class/hwmon/hwmon3");
    std::fs::create_dir_all(&chip).unwrap();
    std::fs::write(chip.join("name"), "testchip\n").unwrap();
    std::fs::write(chip.join("temp1_input"), "45000\n").unwrap();
    std::fs::write(chip.join("temp1_label"), "Package\n").unwrap();
    let config = directory.0.join("vu1.toml");
    std::fs::write(
        &config,
        format!(
            "version = 1\nsource = \"hwmon\"\nsysfs_root = {:?}\n",
            directory.0.join("sys").to_str().unwrap()
        ),
    )
    .unwrap();
    let config = config.to_str().unwrap();

    let listed = json(&[
        "--json",
        "sensors",
        "--config",
        config,
        "list",
    ]);
    assert_eq!(listed["source"], "hwmon");
    assert_eq!(
        listed["readings"][0]["id"],
        "testchip-virtual-0/temp1_input"
    );
    assert_eq!(listed["readings"][0]["label"], "Package");
    assert_eq!(listed["readings"][0]["value"], 45.0);

    assert_eq!(
        vu1ctl(&[
            "sensors",
            "--config",
            config,
            "bind",
            UID,
            "testchip-virtual-0/temp9_input",
            "--min",
            "0",
            "--max",
            "90"
        ])
        .status
        .code(),
        Some(2)
    );
    json(&[
        "--json",
        "sensors",
        "--config",
        config,
        "bind",
        UID,
        "testchip-virtual-0/temp1_input",
        "--min",
        "0",
        "--max",
        "90",
    ]);
    json(&[
        "--json",
        "sensors",
        "--config",
        config,
        "backlight",
        UID,
        "--fixed",
        "0,0,255",
    ]);
    let shown = json(&[
        "--json",
        "sensors",
        "--config",
        config,
        "show",
    ]);
    assert_eq!(shown["bindings"][0]["percent"], 50, "{shown}");
    assert_eq!(shown["bindings"][0]["color"]["blue"], 255);

    json(&[
        "--json",
        "-t",
        hub.path.to_str().unwrap(),
        "sensors",
        "--config",
        config,
        "run",
        "--once",
    ]);
    assert_eq!(
        count(
            &hub,
            PERCENT,
            &[
                0,
                50
            ]
        ),
        1
    );
    assert_eq!(
        count(
            &hub,
            BACKLIGHT,
            &[
                0,
                0,
                0,
                100,
                100
            ]
        ),
        1
    );
    let before = hub.writes.lock().unwrap().len();
    json(&[
        "--json",
        "sensors",
        "--config",
        config,
        "unbind",
        UID,
    ]);
    assert_eq!(
        hub.writes.lock().unwrap().len(),
        before,
        "config edits never touch the hub"
    );
}

#[test]
fn layout_changes_only_the_given_values_and_survives_a_new_face() {
    let directory = TempDir::new();
    let path = directory.0.join("vu1.toml");
    std::fs::write(&path, format!("version = 1\n[[dial]]\nname = \"cpu\"\nuid = \"{UID}\"\nface = {{ template = \"cpu-temp\" }}\n[[dial.source]]\nsensor = \"{SENSOR}\"\nmin = 30.0\nmax = 95.0\n")).unwrap();
    let config = path.to_str().unwrap();
    let layout = |arguments: &[&str]| {
        json(
            &[
                &[
                    "--json",
                    "sensors",
                    "--config",
                    config,
                ][..],
                arguments,
            ]
            .concat(),
        )["binding"]["face"]["layout"]
            .clone()
    };

    let changed = layout(&[
        "layout",
        UID,
        "--title-top",
        "30",
        "--unit-size",
        "12x18",
        "--middle-number-top",
        "50",
    ]);
    assert_eq!(
        (
            &changed["title_top"],
            &changed["unit_size"],
            &changed["middle_number_top"],
            &changed["arc_diameter"]
        ),
        (&30.into(), &"12x18".into(), &50.into(), &290.into()),
        "{changed}"
    );
    let changed = layout(&[
        "layout",
        UID,
        "--arc-diameter",
        "300",
        "--middle-number-top",
        "auto",
        "--title-size",
        "6x9",
    ]);
    assert_eq!(
        (
            &changed["title_top"],
            &changed["title_size"],
            &changed["middle_number_top"],
            &changed["arc_diameter"]
        ),
        (&30.into(), &"6x9".into(), &"auto".into(), &300.into()),
        "{changed}"
    );
    assert_eq!(
        layout(&[
            "face",
            UID,
            "--template",
            "gpu-temp"
        ])["arc_diameter"],
        300,
        "a new face keeps the layout"
    );

    let before = std::fs::read(&path).unwrap();
    assert_eq!(
        vu1ctl(&[
            "sensors",
            "--config",
            config,
            "layout",
            UID,
            "--arc-diameter",
            "100"
        ])
        .status
        .code(),
        Some(2)
    );
    assert_eq!(
        vu1ctl(&[
            "sensors",
            "--config",
            config,
            "layout",
            UID,
            "--title-size",
            "huge"
        ])
        .status
        .code(),
        Some(2)
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "rejected layouts leave the file alone"
    );

    let reset = layout(&[
        "layout",
        UID,
        "--reset",
    ]);
    assert_eq!(
        (
            &reset["title_top"],
            &reset["unit_size"],
            &reset["arc_diameter"]
        ),
        (&"auto".into(), &"6x9".into(), &290.into())
    );
    assert!(
        !std::fs::read_to_string(&path).unwrap().contains("layout"),
        "the default layout is not written"
    );

    // Without a UID, layout sets the default every face inherits; a dial's own values still win, value by value.
    let global = json(&[
        "--json",
        "sensors",
        "--config",
        config,
        "layout",
        "--title-top",
        "25",
        "--arc-diameter",
        "280",
    ]);
    assert_eq!(
        (
            &global["face_layout"]["title_top"],
            &global["face_layout"]["arc_diameter"],
            &global["face_layout"]["unit_top"]
        ),
        (&25.into(), &280.into(), &100.into()),
        "{global}"
    );
    let inherited = layout(&[
        "layout",
        UID,
    ]);
    assert_eq!(
        (&inherited["title_top"], &inherited["arc_diameter"]),
        (&25.into(), &280.into()),
        "{inherited}"
    );
    let own = layout(&[
        "layout",
        UID,
        "--arc-diameter",
        "300",
    ]);
    assert_eq!(
        (&own["title_top"], &own["arc_diameter"]),
        (&25.into(), &300.into()),
        "{own}"
    );
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("[face_layout]")
    );
    let before = std::fs::read(&path).unwrap();
    assert_eq!(
        vu1ctl(&[
            "sensors",
            "--config",
            config,
            "layout",
            "--unit-top",
            "140"
        ])
        .status
        .code(),
        Some(2)
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "a rejected default leaves the file alone"
    );
    json(&[
        "--json",
        "sensors",
        "--config",
        config,
        "layout",
        "--reset",
    ]);
    let kept = layout(&[
        "layout",
        UID,
    ]);
    assert_eq!(
        (&kept["title_top"], &kept["arc_diameter"]),
        (&"auto".into(), &300.into()),
        "{kept}"
    );
    assert!(
        !std::fs::read_to_string(&path)
            .unwrap()
            .contains("face_layout")
    );

    // Offsets and percentages count from the inherited value, here the built-in one.
    let offset = layout(&[
        "layout",
        UID,
        "--title-top",
        "5-",
        "--unit-size",
        "1+",
        "--arc-diameter",
        "%10-",
        "--middle-number-top",
        "%10",
    ]);
    assert_eq!(
        (
            &offset["title_top"],
            &offset["unit_size"],
            &offset["arc_diameter"],
            &offset["middle_number_top"]
        ),
        (
            &"auto 5-".into(),
            &"10x14".into(),
            &261.into(),
            &"auto %10".into()
        ),
        "{offset}"
    );
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("title_top = \"5-\"")
    );
    assert_eq!(
        vu1ctl(&[
            "sensors",
            "--config",
            config,
            "layout",
            UID,
            "--title-top",
            "+5"
        ])
        .status
        .code(),
        Some(2),
        "a leading sign is not an offset"
    );
}

/// Stops `sensors run` even when an assertion fails first.
struct Running(Option<Child>);
impl Drop for Running {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[test]
fn run_applies_config_edits_live_and_resends_only_what_changed() {
    let hub = Hub::new();
    let directory = TempDir::new();
    let chip = directory.0.join("sys/class/hwmon/hwmon3");
    std::fs::create_dir_all(&chip).unwrap();
    std::fs::write(chip.join("name"), "testchip\n").unwrap();
    std::fs::write(chip.join("temp1_input"), "45000\n").unwrap();
    let path = directory.0.join("vu1.toml");
    std::fs::write(&path, format!(
        "version = 1\ninterval_ms = 200\nsource = \"hwmon\"\nsysfs_root = {:?}\n\n[[dial]]\nname = \"cpu\"\nuid = \"{UID}\"\nbacklight = \"fixed\"\nfixed = {{ red = 0, green = 0, blue = 255 }}\nface = {{ template = \"cpu-temp\" }}\n\n[[dial.source]]\nsensor = \"testchip-virtual-0/temp1_input\"\nmin = 0.0\nmax = 90.0\n",
        directory.0.join("sys").to_str().unwrap())).unwrap();
    let config = path.to_str().unwrap();
    let edit = |arguments: &[&str]| {
        json(
            &[
                &[
                    "--json",
                    "sensors",
                    "--config",
                    config,
                ][..],
                arguments,
            ]
            .concat(),
        )
    };
    let mut running = Running(Some(
        Command::new(env!("CARGO_BIN_EXE_vu1ctl"))
            .args([
                "-t",
                hub.path.to_str().unwrap(),
                "sensors",
                "--config",
                config,
                "run",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    ));
    wait_for(&hub, SHOW, &[0], 1);
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            50,
        ],
        1,
    );
    wait_for(
        &hub,
        BACKLIGHT,
        &[
            0,
            0,
            0,
            100,
            100,
        ],
        1,
    );

    // A new colour goes out on its own; the unchanged face and needle are not resent.
    edit(&[
        "backlight",
        UID,
        "--fixed",
        "255,0,0",
    ]);
    wait_for(
        &hub,
        BACKLIGHT,
        &[
            0,
            100,
            0,
            0,
            100,
        ],
        1,
    );
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        (
            count(&hub, SHOW, &[0]),
            count(
                &hub,
                PERCENT,
                &[
                    0,
                    50
                ]
            )
        ),
        (1, 1)
    );

    // Layout edits redraw the face, for the dial and through the default every face inherits.
    edit(&[
        "layout",
        UID,
        "--title-top",
        "30",
    ]);
    wait_for(&hub, SHOW, &[0], 2);
    edit(&[
        "layout",
        "--arc-diameter",
        "300",
    ]);
    wait_for(&hub, SHOW, &[0], 3);
    // A new range moves the needle and relabels the face.
    edit(&[
        "bind",
        UID,
        "testchip-virtual-0/temp1_input",
        "--min",
        "0",
        "--max",
        "180",
    ]);
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            25,
        ],
        1,
    );
    wait_for(&hub, SHOW, &[0], 4);
    // Critical sections are part of the screen's identity: changing only
    // them redraws the face without resending an unchanged needle value.
    let mut changed = vu1ctl::sensors::config::Config::load(&path).unwrap();
    changed.dials[0].critical = vec!["30..60".parse().unwrap()].into();
    vu1ctl::sensors::config_store::save(&path, &changed).unwrap();
    wait_for(&hub, SHOW, &[0], 5);
    assert_eq!(
        count(
            &hub,
            PERCENT,
            &[
                0,
                25
            ]
        ),
        1
    );
    terminate(running.0.take().unwrap());
}

#[test]
fn global_edits_every_configured_dial_the_command_applies_to() {
    let directory = TempDir::new();
    let path = directory.0.join("vu1.toml");
    let other = "ffffffffffffffffffffffff";
    std::fs::write(&path, format!(
        "version = 1\n\n[[dial]]\nname = \"cpu\"\nuid = \"{UID}\"\nface = {{ template = \"cpu-temp\" }}\n\n[[dial.source]]\nsensor = \"{SENSOR}\"\nmin = 30.0\nmax = 90.0\n\n[[dial]]\nname = \"lamp\"\nuid = \"{other}\"\nbacklight = \"fixed\"\nfixed = {{ red = 0, green = 0, blue = 255 }}\n")).unwrap();
    let config = path.to_str().unwrap();
    let run = |arguments: &[&str]| {
        json(
            &[
                &[
                    "--json",
                    "sensors",
                    "--config",
                    config,
                ][..],
                arguments,
            ]
            .concat(),
        )
    };
    let uids = |result: &serde_json::Value, key: &str| {
        result[key].as_array().map(|entries| {
            entries
                .iter()
                .map(|entry| {
                    entry["uid"].as_str().unwrap_or_default().to_owned()
                })
                .collect::<Vec<_>>()
        })
    };

    let lit = run(&[
        "backlight",
        "-g",
        "--fixed",
        "0,255,0",
    ]);
    assert_eq!(
        uids(&lit, "bindings"),
        Some(vec![
            UID.to_owned(),
            other.to_owned()
        ]),
        "{lit}"
    );
    assert!(
        lit["bindings"]
            .as_array()
            .unwrap()
            .iter()
            .all(|binding| binding["backlight"]["color"]["green"] == 255),
        "{lit}"
    );
    // Commands that need a sensor or a face take only the dials that have one.
    let ranged = run(&[
        "auto-range",
        "--global",
    ]);
    assert_eq!(
        uids(&ranged, "bindings"),
        Some(vec![UID.to_owned()]),
        "{ranged}"
    );
    let previews = run(&[
        "preview",
        "-g",
        "--output",
        directory.0.join("face.png").to_str().unwrap(),
    ]);
    assert_eq!(
        uids(&previews, "outputs"),
        Some(vec![UID.to_owned()]),
        "{previews}"
    );
    assert!(directory.0.join("face-cpu.png").exists());
    assert_eq!(
        run(&[
            "layout",
            "-g",
            "--title-top",
            "30"
        ])["face_layout"]["title_top"],
        30,
        "layout -g sets the default"
    );

    assert_eq!(
        vu1ctl(&[
            "sensors",
            "--config",
            config,
            "backlight",
            UID,
            "-g",
            "--none"
        ])
        .status
        .code(),
        Some(2),
        "a UID and --global"
    );
    let removed = run(&[
        "unbind",
        "-g",
    ]);
    assert_eq!(
        removed["removed"].as_array().map(Vec::len),
        Some(2),
        "{removed}"
    );
    assert_eq!(
        vu1ctl(&[
            "sensors",
            "--config",
            config,
            "unbind",
            "-g"
        ])
        .status
        .code(),
        Some(2),
        "nothing left to unbind"
    );
}

#[test]
fn persist_saves_what_was_sent_and_run_applies_the_defaults() {
    use vu1ctl::sensors::config::Config;

    let hub = Hub::new();
    let directory = TempDir::new();
    let serial = hub.path.to_str().unwrap();
    let path = directory.0.join("vu1.toml");
    let saved = path.to_str().unwrap();
    let direct = |arguments: &[&str]| {
        let mut all = vec![
            "--json",
            "-t",
            serial,
            "--sensors-config",
            saved,
        ];
        all.extend_from_slice(arguments);
        vu1ctl(&all)
    };
    let ok = |arguments: &[&str]| {
        let output = direct(arguments);
        assert!(
            output.status.success(),
            "{arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    let load = || Config::load(&path).unwrap();
    let yellow = [
        0,
        100,
        100,
        0,
        100,
    ];

    let identified = ok(&[
        "dial",
        "identify",
        UID,
        "red",
        "-p",
    ]);
    assert!(identified.get("persisted").is_none(), "{identified}");
    assert!(
        !path.exists(),
        "-p on a command it does not apply to saves nothing"
    );
    // Identify itself lights red with the needle at 50.
    let red = [
        0,
        100,
        0,
        0,
        100,
    ];
    let (fifty, reds) = (
        count(
            &hub,
            PERCENT,
            &[
                0,
                50,
            ],
        ),
        count(&hub, BACKLIGHT, &red),
    );

    let set = ok(&[
        "dial",
        "set",
        UID,
        "50",
        "-p",
    ]);
    assert_eq!(set["persisted"], saved, "{set}");
    assert_eq!(
        count(
            &hub,
            PERCENT,
            &[
                0,
                50
            ]
        ),
        fifty + 1
    );
    assert_eq!(
        (
            load().dials[0].uid.to_string(),
            load().dials[0].value.map(|v| v.raw())
        ),
        (UID.to_owned(), Some(50))
    );
    ok(&[
        "dial",
        "set",
        "-g",
        "40",
        "-p",
    ]);
    assert_eq!(
        (
            load().defaults.value.map(|v| v.raw()),
            load().dials[0].value.map(|v| v.raw())
        ),
        (Some(40), Some(50)),
        "-g saves the default and keeps the dial's own value"
    );
    let backlit = ok(&[
        "backlight",
        "Yellow",
        "-p",
    ]);
    assert_eq!(backlit["persisted"], saved, "{backlit}");
    assert_eq!(count(&hub, BACKLIGHT, &yellow), 1, "every online dial");
    assert_eq!(
        serde_json::json!(load().defaults.backlight),
        serde_json::json!({"red": 255, "green": 255, "blue": 0})
    );
    let before = std::fs::read(&path).unwrap();
    let unsaved = ok(&[
        "backlight",
        UID,
        "255,0,0",
    ]);
    assert!(unsaved.get("persisted").is_none(), "{unsaved}");
    assert_eq!(count(&hub, BACKLIGHT, &red), reds + 1);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "without -p the file is untouched"
    );
    assert_eq!(
        direct(&[
            "backlight",
            "pink"
        ])
        .status
        .code(),
        Some(2)
    );

    // The dial's own value and the inherited colour.
    let once = ok(&[
        "sensors",
        "--config",
        saved,
        "run",
        "--once",
    ]);
    assert_eq!(
        (
            &once["bindings"][0]["percent"],
            &once["bindings"][0]["status"]
        ),
        (&serde_json::json!(50), &serde_json::json!("delivered")),
        "{once}"
    );
    assert_eq!(
        (
            count(
                &hub,
                PERCENT,
                &[
                    0,
                    50
                ]
            ),
            count(&hub, BACKLIGHT, &yellow)
        ),
        (fifty + 2, 2)
    );
    // "none" keeps the default colour away.
    json(&[
        "--json",
        "sensors",
        "--config",
        saved,
        "backlight",
        UID,
        "--none",
    ]);
    let once = ok(&[
        "sensors",
        "--config",
        saved,
        "run",
        "--once",
    ]);
    assert!(once["bindings"][0]["color"].is_null(), "{once}");
    assert_eq!(
        (
            count(
                &hub,
                PERCENT,
                &[
                    0,
                    50
                ]
            ),
            count(&hub, BACKLIGHT, &yellow)
        ),
        (fifty + 3, 2)
    );
    // A dial without an entry goes dark, whatever the defaults.
    json(&[
        "--json",
        "sensors",
        "--config",
        saved,
        "unbind",
        UID,
    ]);
    let once = ok(&[
        "sensors",
        "--config",
        saved,
        "run",
        "--once",
    ]);
    assert_eq!(
        (
            &once["bindings"][0]["uid"],
            &once["bindings"][0]["percent"],
            &once["bindings"][0]["color"]
        ),
        (
            &serde_json::json!(UID),
            &serde_json::json!(0),
            &serde_json::json!({"red": 0, "green": 0, "blue": 0})
        ),
        "{once}"
    );
    assert_eq!(
        count(&hub, BACKLIGHT, &yellow),
        2,
        "the default colour stays away"
    );

    // A dial with a sensor keeps following it: nothing is saved or sent.
    let (script, _) = fake_sensors(&directory.0, "60.000000");
    let elsewhere = directory.0.join("bound");
    std::fs::create_dir(&elsewhere).unwrap();
    let bound = sensors_config(&elsewhere, &script, 200);
    let bound_text = std::fs::read(&bound).unwrap();
    let rejected = vu1ctl(&[
        "-t",
        serial,
        "--sensors-config",
        bound.to_str().unwrap(),
        "dial",
        "set",
        UID,
        "50",
        "-p",
    ]);
    assert_eq!(rejected.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&rejected.stderr)
            .contains("value is for a dial without a needle source"),
        "{}",
        String::from_utf8_lossy(&rejected.stderr)
    );
    assert_eq!(
        count(
            &hub,
            PERCENT,
            &[
                0,
                50
            ]
        ),
        fifty + 3,
        "nothing was sent"
    );
    assert_eq!(std::fs::read(&bound).unwrap(), bound_text);

    // Colour names work wherever a colour is given, and rules store numbers.
    let bound = bound.to_str().unwrap();
    let named = json(&[
        "--json",
        "sensors",
        "--config",
        bound,
        "backlight",
        UID,
        "--rule",
        "60=green",
        "--rule",
        "100=0,0,255",
    ]);
    assert_eq!(
        named["binding"]["backlight"]["rules"],
        serde_json::json!([
            {"up_to": 60, "color": {"red": 0, "green": 255, "blue": 0}},
            {"up_to": 100, "color": {"red": 0, "green": 0, "blue": 255}}
        ])
    );
    let unknown = vu1ctl(&[
        "sensors",
        "--config",
        bound,
        "backlight",
        UID,
        "--fixed",
        "pink",
    ]);
    assert_eq!(unknown.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&unknown.stderr)
            .contains("yellow, cyan, magenta")
    );
    let inherited = json(&[
        "--json",
        "sensors",
        "--config",
        bound,
        "backlight",
        "-g",
        "--inherit",
    ]);
    assert_eq!(
        inherited["bindings"][0]["backlight"]["mode"], "inherit",
        "{inherited}"
    );
    assert!(
        !std::fs::read_to_string(bound)
            .unwrap()
            .contains("backlight"),
        "an inheriting dial has no backlight key"
    );

    // --forget removes what -p saved and sends nothing.
    assert_eq!(
        direct(&[
            "backlight",
            "-p",
            "--forget"
        ])
        .status
        .code(),
        Some(2)
    );
    assert_eq!(
        direct(&[
            "dial",
            "identify",
            UID,
            "red",
            "--forget"
        ])
        .status
        .code(),
        Some(2)
    );
    assert_eq!(
        direct(&[
            "backlight",
            "red",
            "--forget"
        ])
        .status
        .code(),
        Some(2)
    );
    let sent = hub.writes.lock().unwrap().len();
    let forgot = ok(&[
        "backlight",
        "--forget",
    ]);
    assert_eq!(
        forgot["forgot"],
        serde_json::json!(["backlight"]),
        "{forgot}"
    );
    ok(&[
        "dial",
        "set",
        "-g",
        "--forget",
    ]);
    assert_eq!(load(), Config::default(), "both defaults are gone");
    assert_eq!(
        hub.writes.lock().unwrap().len(),
        sent,
        "--forget sends nothing"
    );
    ok(&[
        "dial",
        "set",
        UID,
        "30",
        "-p",
    ]);
    ok(&[
        "dial",
        "set",
        UID,
        "--forget",
    ]);
    assert_eq!(
        load(),
        Config::default(),
        "an entry left with nothing of its own is removed"
    );
}

#[test]
fn presets_find_their_input_and_keep_only_overrides_in_the_file() {
    let hub = Hub::new();
    let directory = TempDir::new();
    let sys = directory.0.join("sys");
    let chip = sys.join("class/hwmon/hwmon0");
    std::fs::create_dir_all(&chip).unwrap();
    std::fs::write(chip.join("name"), "k10temp\n").unwrap();
    std::fs::write(chip.join("temp1_input"), "60000\n").unwrap();
    std::fs::write(chip.join("temp1_label"), "Tctl\n").unwrap();
    std::fs::write(chip.join("temp3_input"), "35000\n").unwrap();
    std::fs::write(chip.join("temp3_label"), "Tccd1\n").unwrap();
    let statistics = sys.join("class/net/wlan0/statistics");
    std::fs::create_dir_all(&statistics).unwrap();
    std::fs::write(statistics.join("tx_bytes"), "123456\n").unwrap();
    // The counters read both directions, as sysfs always has them.
    std::fs::write(statistics.join("rx_bytes"), "654321\n").unwrap();
    let path = directory.0.join("vu1.toml");
    std::fs::write(
        &path,
        format!(
            "version = 1\nsource = \"hwmon\"\nsysfs_root = {:?}\n",
            sys.to_str().unwrap()
        ),
    )
    .unwrap();
    let config = path.to_str().unwrap();
    let other = "18191a1b1c1d1e1f20212223";

    let set = json(&[
        "--json",
        "sensors",
        "--config",
        config,
        "preset",
        UID,
        "cpu-temp",
        "--name",
        "cpu",
    ]);
    assert_eq!(
        (
            &set["binding"]["name"],
            &set["binding"]["sources"][0]["preset"]
        ),
        (&"cpu".into(), &"cpu-temp".into()),
        "{set}"
    );
    assert_eq!(
        set["binding"]["sources"][0]["input"],
        "sensor k10temp-virtual-0/temp1_input (preset cpu-temp)"
    );
    json(&[
        "--json",
        "sensors",
        "--config",
        config,
        "preset",
        other,
        "net-out",
        "--interface",
        "wlan0",
        "--name",
        "net",
    ]);
    // A sensor-only preset needs one named.
    assert_eq!(
        vu1ctl(&[
            "sensors",
            "--config",
            config,
            "preset",
            "net",
            "fan-speed"
        ])
        .status
        .code(),
        Some(2)
    );
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains(&format!(
            "name = \"cpu\"\nuid = \"{UID}\"\npreset = \"cpu-temp\"\n"
        )) && !text.contains("[[dial.source]]")
            && text.contains("preset = \"net-out\"\ninterface = \"wlan0\"\n")
            && !text.contains("sensor =")
            && !text.contains("rules"),
        "{text}"
    );

    // Overriding one value keeps the preset for the rest.
    json(&[
        "--json",
        "sensors",
        "--config",
        config,
        "backlight",
        "cpu",
        "--fixed",
        "blue",
    ]);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("preset = \"cpu-temp\"")
            && text.contains("backlight = \"fixed\""),
        "{text}"
    );

    let shown = json(&[
        "--json",
        "sensors",
        "--config",
        config,
        "show",
    ]);
    let dial = &shown["bindings"][0];
    assert_eq!(
        dial["sources"][0]["input"],
        "sensor k10temp-virtual-0/temp1_input (preset cpu-temp)"
    );
    assert_eq!(
        (
            dial["sources"][0]["min"].as_f64(),
            dial["sources"][0]["max"].as_f64()
        ),
        (Some(30.0), Some(90.0))
    );
    assert_eq!(dial["percent"], 50, "{shown}");
    assert_eq!(dial["color"]["blue"], 255);
    let net = &shown["bindings"][1];
    assert_eq!(
        net["sources"][0]["input"],
        "transmit rate of interface wlan0"
    );
    assert_eq!(
        (net["sources"][0]["value"].as_f64(), net["percent"].as_u64()),
        (Some(0.0), Some(0)),
        "{shown}"
    );

    let presets = json(&[
        "--json",
        "sensors",
        "--config",
        config,
        "presets",
    ]);
    let cpu = presets["presets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|preset| preset["name"] == "cpu-temp")
        .unwrap();
    assert_eq!(cpu["found"], "sensor k10temp-virtual-0/temp1_input");

    // The hub has one dial; the other would be offline.
    json(&[
        "--json",
        "sensors",
        "--config",
        config,
        "unbind",
        other,
    ]);
    // `run` is short for `sensors run`.
    json(&[
        "--json",
        "-t",
        hub.path.to_str().unwrap(),
        "run",
        "--config",
        config,
        "--once",
    ]);
    assert_eq!(
        count(
            &hub,
            PERCENT,
            &[
                0,
                50
            ]
        ),
        1
    );
}

#[test]
fn init_assigns_presets_to_dials_in_bus_order() {
    let hub = Hub::new();
    let directory = TempDir::new();
    let sys = directory.0.join("sys");
    let chip = sys.join("class/hwmon/hwmon0");
    std::fs::create_dir_all(&chip).unwrap();
    std::fs::write(chip.join("name"), "k10temp\n").unwrap();
    std::fs::write(chip.join("temp1_input"), "60000\n").unwrap();
    std::fs::write(chip.join("temp1_label"), "Tctl\n").unwrap();
    let path = directory.0.join("vu1.toml");
    std::fs::write(
        &path,
        format!(
            "version = 1\nsource = \"hwmon\"\nsysfs_root = {:?}\n",
            sys.to_str().unwrap()
        ),
    )
    .unwrap();
    let config = path.to_str().unwrap();
    let serial = hub.path.to_str().unwrap();
    let init = |presets: &str| {
        vu1ctl(&[
            "--json",
            "-t",
            serial,
            "sensors",
            "--config",
            config,
            "init",
            presets,
        ])
    };

    // More presets than dials, or a preset that finds nothing, saves nothing.
    let before = std::fs::read_to_string(&path).unwrap();
    let output = init("cpu-temp,net-out");
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("2 presets for 1 online dial(s)")
    );
    let output = init("drive-temp");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(&format!("nothing saved; dial 0 ({UID}) drive-temp: no drive temperature sensor found")), "{stderr}");
    assert_eq!(
        vu1ctl(&[
            "sensors",
            "--config",
            config,
            "init",
            "nope"
        ])
        .status
        .code(),
        Some(2)
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

    let output = init("cpu-temp");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["assigned"][0]["index"], 0);
    assert_eq!(result["assigned"][0]["uid"], UID);
    assert_eq!(
        result["assigned"][0]["input"],
        "sensor k10temp-virtual-0/temp1_input (preset cpu-temp)"
    );
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains(&format!("uid = \"{UID}\"\npreset = \"cpu-temp\"\n"))
    );
    // Without --icons a blank face with text; with it, the stock face and its icon.
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(!saved.contains("template"), "{saved}");
    json(&[
        "--json",
        "-t",
        serial,
        "sensors",
        "--config",
        config,
        "init",
        "cpu-temp",
        "--icons",
    ]);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("template = \"cpu-temp\""), "{saved}");
    let shown = json(&[
        "--json",
        "sensors",
        "--config",
        config,
        "show",
    ]);
    assert_eq!(shown["bindings"][0]["face"]["template"], "cpu-temp");

    // A named sensor, then `-` leaving the dial as it is.
    json(&[
        "--json",
        "-t",
        serial,
        "sensors",
        "--config",
        config,
        "init",
        "temperature=k10temp-virtual-0/temp1_input",
    ]);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("preset = \"temperature\"\nsensor = \"k10temp-virtual-0/temp1_input\""), "{saved}");
    let kept = json(&[
        "--json",
        "-t",
        serial,
        "sensors",
        "--config",
        config,
        "init",
        "-",
    ]);
    assert_eq!(kept["assigned"][0]["preset"], serde_json::Value::Null);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
}

#[test]
fn dials_stand_in_the_order_of_their_entries() {
    const OFFLINE: &str = "0c0d0e0f1011121314151617";
    let hub = Hub::new();
    let directory = TempDir::new();
    let path = directory.0.join("vu1.toml");
    let config = path.to_str().unwrap();
    let serial = hub.path.to_str().unwrap();
    let offline =
        format!("[[dial]]\nname = \"away\"\nuid = \"{OFFLINE}\"\nvalue = 50\n");
    let listed = || {
        json(&[
            "--json",
            "-t",
            serial,
            "--sensors-config",
            config,
            "dial",
            "list",
        ])["dials"][0]["order"]
            .clone()
    };

    std::fs::write(&path, format!("version = 1\n{offline}")).unwrap();
    assert_eq!(listed(), serde_json::Value::Null, "no entry, no order");
    // `init` appends the new entry after the existing one.
    let init = json(&[
        "--json",
        "-t",
        serial,
        "sensors",
        "--config",
        config,
        "init",
        "cpu-load",
    ]);
    assert_eq!(init["assigned"][0]["uid"], UID);
    assert_eq!(init["assigned"][0]["order"], 2);
    assert_eq!(listed(), 2);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(
        saved.find(OFFLINE).unwrap() < saved.find(UID).unwrap(),
        "{saved}"
    );

    // Moving the entry to the top moves the dial, and rewrites keep it there.
    let own = &saved[saved.rfind("[[dial]]").unwrap()..];
    std::fs::write(&path, format!("version = 1\n{own}{offline}")).unwrap();
    assert_eq!(listed(), 1);
    let init = json(&[
        "--json",
        "-t",
        serial,
        "sensors",
        "--config",
        config,
        "init",
        "cpu-load",
    ]);
    assert_eq!(init["assigned"][0]["order"], 1);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(
        saved.find(UID).unwrap() < saved.find(OFFLINE).unwrap(),
        "{saved}"
    );
}

#[test]
fn a_named_pattern_entry_drives_the_one_dial_it_matches() {
    let hub = Hub::new();
    let directory = TempDir::new();
    let path = directory.0.join("vu1.toml");
    let config = path.to_str().unwrap();
    let serial = hub.path.to_str().unwrap();
    let pattern = format!("{}*", &UID[..4]);
    std::fs::write(
        &path,
        format!(
            "version = 1\n\n[[dial]]\nname = \"mine\"\nuid = \"{pattern}\"\nvalue = 70\n"
        ),
    )
    .unwrap();
    let once = json(&[
        "--json",
        "-t",
        serial,
        "sensors",
        "--config",
        config,
        "run",
        "--once",
    ]);
    assert_eq!(
        (&once["bindings"][0]["uid"], &once["bindings"][0]["name"]),
        (&UID.into(), &"mine".into()),
        "{once}"
    );
    assert_eq!(
        count(
            &hub,
            PERCENT,
            &[
                0,
                70
            ]
        ),
        1
    );
    let listed = json(&[
        "--json",
        "-t",
        serial,
        "--sensors-config",
        config,
        "dial",
        "list",
    ]);
    assert_eq!(
        (&listed["dials"][0]["order"], &listed["dials"][0]["entry"]),
        (&1.into(), &"mine".into()),
        "{listed}"
    );
    // Editing by the name or the pattern changes the entry rather than adding one.
    json(&[
        "--json",
        "sensors",
        "--config",
        config,
        "preset",
        "mine",
        "cpu-load",
    ]);
    json(&[
        "--json",
        "sensors",
        "--config",
        config,
        "settings",
        &pattern,
        "--debug",
        "true",
    ]);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert_eq!(saved.matches("[[dial]]").count(), 1, "{saved}");
    assert!(
        saved.contains(&format!(
            "name = \"mine\"\nuid = \"{pattern}\"\npreset = \"cpu-load\"\n"
        )) && saved.contains("debug = true"),
        "{saved}"
    );
}

#[test]
fn critical_preview_and_cli_edits_preserve_sensor_ranges() {
    let directory = TempDir::new();
    let input = directory.0.join("reading");
    let path = directory.0.join("vu1.toml");
    let output = directory.0.join("preview.png");
    std::fs::write(&input, "50").unwrap();
    std::fs::write(&path, format!(
        "version = 1\n[[dial]]\nname = \"cpu\"\nuid = \"{UID}\"\ncritical = [\"0..23\", \"32..1112\"]\nface = {{ template = \"blank\" }}\n[[dial.source]]\nfile = {input:?}\nmin = 0\nmax = 100\n"
    )).unwrap();
    let run = |arguments: &[&str]| {
        json(
            &[
                &[
                    "--json",
                    "sensors",
                    "--config",
                    path.to_str().unwrap(),
                ][..],
                arguments,
            ]
            .concat(),
        )
    };
    run(&[
        "preview",
        UID,
        "--output",
        output.to_str().unwrap(),
    ]);
    let image = image::open(&output).unwrap().to_luma8();
    assert_eq!(image.dimensions(), (200, 144));
    assert_eq!(
        image.get_pixel(100, 77).0[0],
        255,
        "critical middle tick is white"
    );
    assert_eq!(
        image.get_pixel(105, 77).0[0],
        0,
        "critical middle tick has a black band"
    );

    let ranges = serde_json::json!([
        "0..23",
        "32..1112"
    ]);
    assert_eq!(run(&["show"])["bindings"][0]["critical"], ranges);
    for arguments in [
        vec![
            "bind",
            UID,
            "--file",
            input.to_str().unwrap(),
            "--min",
            "0",
            "--max",
            "100",
        ],
        vec![
            "backlight",
            UID,
            "--fixed",
            "red",
        ],
        vec![
            "preset",
            UID,
            "cpu-load",
        ],
        vec![
            "face",
            UID,
            "--off",
        ],
    ] {
        run(&arguments);
        assert_eq!(
            vu1ctl::sensors::config::Config::load(&path).unwrap().dials[0]
                .critical
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            [
                "0..23",
                "32..1112"
            ],
            "{arguments:?} keeps configured critical ranges",
        );
    }
}

#[test]
fn direct_run_follows_provision_in_the_config_unless_told_otherwise() {
    const PROVISION: u8 = 0x08;
    let hub = Hub::new();
    let directory = TempDir::new();
    let (script, _) = fake_sensors(&directory.0, "60.000000");
    let config = sensors_config(&directory.0, &script, 200);
    // A configured dial the hub does not list is what provisioning looks for.
    let text = std::fs::read_to_string(&config).unwrap().replacen(
        "version = 1\n",
        "version = 1\nprovision = false\n",
        1,
    ) + "\n[[dial]]\nname = \"away\"\nuid = \"ffffffffffffffffffffffff\"\nvalue = 50\n";
    std::fs::write(&config, text).unwrap();
    let serial = hub.path.to_str().unwrap();
    let once = |flags: &[&str]| {
        let mut arguments = vec![
            "-t",
            serial,
            "sensors",
            "--config",
            config.to_str().unwrap(),
            "run",
            "--once",
        ];
        arguments.extend_from_slice(flags);
        vu1ctl(&arguments);
    };
    once(&[]);
    assert_eq!(count(&hub, PROVISION, &[]), 0, "provision = false skips it");
    once(&["--with-provision"]);
    assert!(
        count(&hub, PROVISION, &[]) > 0,
        "--with-provision overrides provision = false"
    );
}

#[test]
fn the_needle_follows_the_last_source_with_a_reading() {
    let hub = Hub::new();
    let directory = TempDir::new();
    let (first, second) =
        (directory.0.join("first"), directory.0.join("second"));
    put(&first, "20");
    put(&second, "70");
    let config = directory.0.join("vu1.toml");
    std::fs::write(&config, format!(
        "version = 1\ninterval_ms = 200\n\n[[dial]]\nname = \"pair\"\nuid = \"{UID}\"\n\n[[dial.source]]\nfile = {first:?}\nmin = 0\nmax = 100\n\n[[dial.source]]\nfile = {second:?}\nmin = 0\nmax = 100\n"
    )).unwrap();
    let mut running = run_direct(&hub, &config);

    // Both read: the later source drives the needle.
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            70,
        ],
        1,
    );
    assert_eq!(
        count(
            &hub,
            PERCENT,
            &[
                0,
                20
            ]
        ),
        0
    );
    // The later one fails: the earlier one takes over.
    put(&second, "busy");
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            20,
        ],
        1,
    );
    // Recovered, the later one drives again.
    put(&second, "80");
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            80,
        ],
        1,
    );
    assert_eq!(
        count(&hub, SHOW, &[0]),
        0,
        "a dial with a source that reads shows no ERROR"
    );
    // Every source fails: ERROR, the needle left where it was.
    let needles = writes(&hub, PERCENT);
    put(&first, "busy");
    put(&second, "busy");
    wait_for(&hub, SHOW, &[0], 1);
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(writes(&hub, PERCENT), needles);
    // The earlier one recovers alone and drives the needle.
    put(&first, "30");
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            30,
        ],
        1,
    );
    terminate(running.0.take().unwrap());

    let once = json(&[
        "--json",
        "-t",
        hub.path.to_str().unwrap(),
        "sensors",
        "--config",
        config.to_str().unwrap(),
        "run",
        "--once",
    ]);
    let binding = &once["bindings"][0];
    assert_eq!(
        (
            &binding["name"],
            &binding["status"],
            &binding["percent"],
            &binding["sources"][0]["shown"],
            &binding["sources"][1]["shown"],
        ),
        (
            &"pair".into(),
            &"delivered".into(),
            &30.into(),
            &30.0.into(),
            &serde_json::Value::Null
        ),
        "{once}"
    );
    assert!(binding["sources"][1]["error"].is_string(), "{once}");
}

#[test]
fn delta_ignores_smaller_moves_and_passes_larger_ones() {
    let hub = Hub::new();
    let directory = TempDir::new();
    let value = directory.0.join("value");
    put(&value, "80");
    let config = directory.0.join("vu1.toml");
    std::fs::write(&config, format!(
        "version = 1\ninterval_ms = 200\n\n[[dial]]\nname = \"temp\"\nuid = \"{UID}\"\ndelta = 10\n\n[[dial.source]]\nfile = {value:?}\nmin = 0\nmax = 200\n"
    )).unwrap();
    let mut running = run_direct(&hub, &config);
    let unmoved = |needles: usize| {
        std::thread::sleep(Duration::from_millis(800));
        assert_eq!(writes(&hub, PERCENT), needles, "{:?}", hub.writes);
    };

    // 80 on 0..200 is 40 %; a move of 8 is under the absolute delta of 10.
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            40,
        ],
        1,
    );
    put(&value, "88");
    unmoved(writes(&hub, PERCENT));
    // 92 is 12 from the 80 shown, though only 4 from the 88 read.
    put(&value, "92");
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            46,
        ],
        1,
    );

    // The source's own 3 % of the 200 range, 6, overrides the dial's 10.
    let set = json(&[
        "--json",
        "sensors",
        "--config",
        config.to_str().unwrap(),
        "settings",
        "temp",
        "--source",
        "1",
        "--delta",
        "3%",
    ]);
    assert_eq!(set["binding"]["sources"][0]["settings"]["delta"], "3%");
    put(&value, "100");
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            50,
        ],
        1,
    );
    put(&value, "104");
    unmoved(writes(&hub, PERCENT));
    terminate(running.0.take().unwrap());
}

#[test]
fn redraw_interval_delays_display_sinks_but_not_the_needle() {
    let hub = Hub::new();
    let directory = TempDir::new();
    let (needle, number) =
        (directory.0.join("needle"), directory.0.join("number"));
    put(&needle, "10");
    put(&number, "50");
    let config = directory.0.join("vu1.toml");
    std::fs::write(&config, format!(
        "version = 1\ninterval_ms = 200\n\n[[dial]]\nname = \"panel\"\nuid = \"{UID}\"\nredraw_interval_ms = 1200\n\n[[dial.source]]\nfile = {needle:?}\nmin = 0\nmax = 100\n\n[[dial.source]]\nfile = {number:?}\nmin = 0\nmax = 100\ndelta = 5\nsink = {{ kind = \"number\", x = 10, y = 100 }}\n"
    )).unwrap();
    let mut running = run_direct(&hub, &config);

    // A dial without a face draws its number sink on a picture of its own.
    wait_for(&hub, SHOW, &[0], 1);
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            10,
        ],
        1,
    );
    let drawn = Instant::now();
    put(&number, "60");
    put(&needle, "20");
    // The needle takes its new reading at once, though it inherits the interval.
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            20,
        ],
        1,
    );
    assert!(
        drawn.elapsed() < Duration::from_millis(600),
        "the needle waited {:?}",
        drawn.elapsed()
    );
    // The number waits for the interval, then shows.
    std::thread::sleep(
        Duration::from_millis(600).saturating_sub(drawn.elapsed()),
    );
    assert_eq!(count(&hub, SHOW, &[0]), 1, "redrawn within the interval");
    wait_for(&hub, SHOW, &[0], 2);
    // A move under the number's delta is never drawn.
    put(&number, "62");
    std::thread::sleep(Duration::from_millis(1600));
    assert_eq!(count(&hub, SHOW, &[0]), 2, "redrawn under the delta");
    terminate(running.0.take().unwrap());
}

#[test]
fn average_moves_the_needle_gradually_and_zero_shows_each_reading() {
    let hub = Hub::new();
    let directory = TempDir::new();
    let value = directory.0.join("value");
    put(&value, "0");
    let config = directory.0.join("vu1.toml");
    std::fs::write(&config, format!(
        "version = 1\ninterval_ms = 200\n\n[[dial]]\nname = \"load\"\nuid = \"{UID}\"\naverage_ms = 1000\n\n[[dial.source]]\nfile = {value:?}\nmin = 0\nmax = 100\n"
    )).unwrap();
    let mut running = run_direct(&hub, &config);
    let needles = || {
        hub.writes
            .lock()
            .unwrap()
            .iter()
            .filter(|(command, _)| *command == PERCENT)
            .map(|(_, payload)| payload[1])
            .collect::<Vec<_>>()
    };

    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            0,
        ],
        1,
    );
    let before = writes(&hub, PERCENT);
    put(&value, "100");
    let deadline = Instant::now() + Duration::from_secs(20);
    while needles().last().is_none_or(|last| *last < 90) {
        assert!(Instant::now() < deadline, "{:?}", needles());
        std::thread::sleep(Duration::from_millis(20));
    }
    // A time constant of 1 s over 200 ms ticks climbs in steps, never back.
    let rise = needles()[before..].to_vec();
    assert!(
        rise.is_sorted()
            && rise.iter().filter(|p| (1..90).contains(*p)).count() >= 2,
        "{rise:?}"
    );

    let set = json(&[
        "--json",
        "sensors",
        "--config",
        config.to_str().unwrap(),
        "settings",
        "load",
        "--average",
        "0",
    ]);
    assert_eq!(set["binding"]["settings"]["average_ms"], 0);
    // Reloaded within a tick, the needle goes straight to the reading.
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            100,
        ],
        1,
    );
    let before = writes(&hub, PERCENT);
    put(&value, "0");
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            0,
        ],
        count(
            &hub,
            PERCENT,
            &[
                0,
                0,
            ],
        ) + 1,
    );
    let fall = needles()[before..].to_vec();
    assert!(!fall.iter().any(|p| (1..100).contains(p)), "{fall:?}");
    terminate(running.0.take().unwrap());
}

#[test]
fn a_waiting_display_sink_shows_when_another_redraws_the_display() {
    use std::io::{
        BufRead,
        BufReader,
    };
    use std::sync::{
        Arc,
        Mutex,
    };

    let hub = Hub::new();
    let directory = TempDir::new();
    let (trigger, arc) = (directory.0.join("trigger"), directory.0.join("arc"));
    put(&trigger, "1");
    put(&arc, "10");
    let config = directory.0.join("vu1.toml");
    std::fs::write(&config, format!(
        "version = 1\ninterval_ms = 200\n\n[[dial]]\nname = \"panel\"\nuid = \"{UID}\"\ndebug = true\n\n[[dial.source]]\nfile = {trigger:?}\nmin = 0\nmax = 100\nredraw_interval_ms = 0\nsink = {{ kind = \"number\", x = 10, y = 100 }}\n\n[[dial.source]]\nfile = {arc:?}\nmin = 0\nmax = 100\nredraw_interval_ms = 60000\nsink = {{ kind = \"arc_below\" }}\n"
    )).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_vu1ctl"))
        .args([
            "-t",
            hub.path.to_str().unwrap(),
            "sensors",
            "--config",
            config.to_str().unwrap(),
            "run",
        ])
        .env("RUST_LOG", "off")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let reader = {
        let lines = Arc::clone(&lines);
        let stderr = child.stderr.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                lines.lock().unwrap().push(line.unwrap());
            }
        })
    };
    let arc_shows = |reading: &str| {
        lines.lock().unwrap().iter().any(|line| {
            line.contains("source evaluated")
                && line.contains("source=2")
                && line.contains(&format!("shown=Some({reading})"))
        })
    };

    wait_for(&hub, SHOW, &[0], 1);
    // The arc's new reading waits out its minute: no redraw of its own.
    put(&arc, "50");
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(count(&hub, SHOW, &[0]), 1, "the arc redrew on its own");
    assert!(!arc_shows("50.0"), "{:?}", lines.lock().unwrap());
    // The number redraws at once, and the arc's reading rides along.
    put(&trigger, "2");
    wait_for(&hub, SHOW, &[0], 2);
    std::thread::sleep(Duration::from_millis(600));
    assert!(arc_shows("50.0"), "{:?}", lines.lock().unwrap());
    assert_eq!(
        count(&hub, SHOW, &[0]),
        2,
        "the arc needed a redraw of its own"
    );
    terminate(child);
    reader.join().unwrap();
}

#[test]
fn a_dial_with_only_display_sinks_gets_a_picture_and_its_own_value() {
    let hub = Hub::new();
    let directory = TempDir::new();
    let level = directory.0.join("level");
    put(&level, "64");
    let config = directory.0.join("vu1.toml");
    std::fs::write(&config, format!(
        "version = 1\n\n[[dial]]\nname = \"bars\"\nuid = \"{UID}\"\nvalue = 30\n\n[[dial.source]]\nfile = {level:?}\nmin = 0\nmax = 100\nsink = {{ kind = \"bar\" }}\n"
    )).unwrap();
    let once = || {
        vu1ctl(&[
            "--json",
            "-t",
            hub.path.to_str().unwrap(),
            "sensors",
            "--config",
            config.to_str().unwrap(),
            "run",
            "--once",
        ])
    };

    let output = once();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap();
    let binding = &result["bindings"][0];
    assert_eq!(
        (
            &binding["status"],
            &binding["percent"],
            &binding["sources"][0]["shown"]
        ),
        (&"delivered".into(), &30.into(), &64.0.into()),
        "{result}"
    );
    assert_eq!(
        (
            count(&hub, SHOW, &[0]),
            count(
                &hub,
                PERCENT,
                &[
                    0,
                    30
                ]
            )
        ),
        (1, 1),
        "the bar's picture, then the needle at the dial's value"
    );

    // Its only source fails: ERROR, and the needle is left alone.
    put(&level, "busy");
    let needles = writes(&hub, PERCENT);
    assert_eq!(once().status.code(), Some(4));
    assert_eq!(
        (count(&hub, SHOW, &[0]), writes(&hub, PERCENT)),
        (2, needles)
    );
}

#[test]
fn a_failing_display_source_shows_error_while_the_needle_reads() {
    let hub = Hub::new();
    let directory = TempDir::new();
    let (needle, level) =
        (directory.0.join("needle"), directory.0.join("level"));
    put(&needle, "40");
    put(&level, "64");
    let config = directory.0.join("vu1.toml");
    std::fs::write(&config, format!(
        "version = 1\ninterval_ms = 200\n\n[[dial]]\nname = \"mixed\"\nuid = \"{UID}\"\n\n[[dial.source]]\nfile = {needle:?}\nmin = 0\nmax = 100\n\n[[dial.source]]\nfile = {level:?}\nmin = 0\nmax = 100\nsink = {{ kind = \"bar\" }}\n"
    )).unwrap();
    let mut running = run_direct(&hub, &config);

    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            40,
        ],
        1,
    );
    let pictures = count(&hub, SHOW, &[0]);
    // The bar's source fails: ERROR over the picture, the needle still follows.
    put(&level, "busy");
    wait_for(&hub, SHOW, &[0], pictures + 1);
    put(&needle, "60");
    wait_for(
        &hub,
        PERCENT,
        &[
            0,
            60,
        ],
        1,
    );
    // Recovered: the picture without the box.
    put(&level, "64");
    wait_for(&hub, SHOW, &[0], pictures + 2);
    terminate(running.0.take().unwrap());
}

#[test]
fn logs_name_the_dial_by_its_entry() {
    let hub = Hub::new();
    let directory = TempDir::new();
    let (good, broken) = (directory.0.join("good"), directory.0.join("broken"));
    put(&good, "40");
    put(&broken, "busy");
    let config = directory.0.join("vu1.toml");
    std::fs::write(&config, format!(
        "version = 1\n\n[[dial]]\nname = \"meter\"\nuid = \"{UID}\"\ndebug = true\n\n[[dial.source]]\nfile = {good:?}\nmin = 0\nmax = 100\n\n[[dial.source]]\nfile = {broken:?}\nmin = 0\nmax = 100\n"
    )).unwrap();
    let once = || {
        let output = Command::new(env!("CARGO_BIN_EXE_vu1ctl"))
            .args([
                "--json",
                "-t",
                hub.path.to_str().unwrap(),
                "sensors",
                "--config",
                config.to_str().unwrap(),
                "run",
                "--once",
            ])
            .env("RUST_LOG", "warn")
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        // Every line about the dial names it by its entry.
        assert!(
            stderr
                .lines()
                .filter(
                    |line| line.contains("key=") || line.contains("dial_debug")
                )
                .all(|line| !line.contains(UID)),
            "{stderr}"
        );
        (output.status.code(), stderr)
    };
    let has = |stderr: &str, parts: &[&str]| {
        stderr
            .lines()
            .any(|line| parts.iter().all(|part| line.contains(part)))
    };

    // One source of two fails: a warning about that source, and the dial updated.
    let (code, stderr) = once();
    assert_eq!(code, Some(0), "{stderr}");
    for parts in [
        &[
            "WARN",
            "`busy` is not a number",
            "key=\"dial meter source 2\"",
        ][..],
        &[
            "source evaluated",
            "dial=meter",
            "source=2",
            "error=Some(",
        ],
        &[
            "dial evaluated",
            "dial=meter",
            "percent=Some(40)",
        ],
        &[
            "needle update admitted",
            "dial=meter",
            "percent=40",
        ],
    ] {
        assert!(has(&stderr, parts), "{parts:?}: {stderr}");
    }
    assert!(!has(&stderr, &["key=\"dial meter\""]), "{stderr}");

    // Both fail: the dial itself reports ERROR.
    put(&good, "busy");
    let (code, stderr) = once();
    assert_eq!(code, Some(4), "{stderr}");
    assert!(
        has(
            &stderr,
            &[
                "WARN",
                "ERROR:",
                "key=\"dial meter\""
            ]
        ),
        "{stderr}"
    );
    assert!(
        has(
            &stderr,
            &[
                "picture update admitted",
                "dial=meter"
            ]
        ),
        "{stderr}"
    );
}
