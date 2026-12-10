//! The `sensors` source: lm-sensors' `sensors -j`, run within the command
//! deadline and parsed by `sensors::lmsensors::parse`.
use std::collections::{
    BTreeMap,
    BTreeSet,
};
use std::io;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use crate::control::error::CommandError;
use crate::os::SensorBackend;
use crate::process;
use crate::sensors::binding::SensorValue;
use crate::sensors::lmsensors::parse;
use crate::sensors::reading::{
    Reading,
    SensorId,
};

fn source_error(message: impl Into<String>) -> CommandError {
    CommandError::new("sensor_source", message)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SensorsCommand {
    pub(super) program: PathBuf,
    pub(super) timeout: Duration,
}

impl SensorsCommand {
    /// Run `program -j` once within `timeout` and parse its output.
    fn run(&self) -> Result<Vec<Reading>, CommandError> {
        let program = self.program.display();
        let mut command = Command::new(&self.program);
        command.arg("-j").env("LC_ALL", "C");
        let output = process::capture(command, self.timeout, |e| {
            match e.kind() {
                io::ErrorKind::NotFound => source_error(format!(
                    "sensors program `{program}` not found: install lm-sensors, set `sensors_command` in the config, or use `--source hwmon`"
                )),
                _ => source_error(format!(
                    "cannot run sensors program `{program}`: {e}"
                )),
            }
        })?;
        let readings = parse(&output)?;
        if readings.is_empty() {
            return Err(source_error(format!(
                "`{program}` reported no sensors"
            )));
        }
        Ok(readings)
    }
}
impl SensorBackend for SensorsCommand {
    fn list(&mut self) -> Result<Vec<Reading>, CommandError> {
        self.run()
    }
    fn sample(
        &mut self,
        ids: &BTreeSet<SensorId>,
    ) -> Result<BTreeMap<SensorId, Option<SensorValue>>, CommandError> {
        let mut values = BTreeMap::new();
        for reading in self.run()? {
            if !ids.contains(&reading.id) {
                continue;
            }
            values
                .entry(reading.id)
                .and_modify(|value| *value = None)
                .or_insert(reading.value);
        }
        Ok(values)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{
        BTreeMap,
        BTreeSet,
    };
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{
        Path,
        PathBuf,
    };
    use std::sync::atomic::{
        AtomicUsize,
        Ordering,
    };
    use std::time::{
        Duration,
        Instant,
    };

    use super::SensorsCommand;
    use crate::sensors::Source;
    use crate::sensors::binding::SensorValue;
    use crate::sensors::config::{
        Config,
        SourceKind,
    };
    use crate::sensors::lmsensors::parse;
    use crate::sensors::reading::SensorId;

    /// The synthetic `sensors -j` output the portable parser tests use.
    const SENSORS_JSON: &str =
        include_str!("../../../tests/fixtures/sensors.json");

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "vu1ctl-sensors-{label}-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn id(text: &str) -> SensorId {
        text.parse().unwrap()
    }
    fn value(raw: f64) -> SensorValue {
        SensorValue::try_make(raw).unwrap()
    }
    fn script(
        dir: &Path,
        name: &str,
        body: &str,
    ) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// All runner cases in one test: scripts are written and executed from a single thread, avoiding ETXTBSY races.
    #[test]
    fn runner_is_bounded_and_reports_typed_errors() {
        let dir = TempDir::new("runner");
        let run = |program: PathBuf, timeout_ms: u64| {
            SensorsCommand {
                program,
                timeout: Duration::from_millis(timeout_ms),
            }
            .run()
        };

        let good = script(
            &dir.0,
            "good",
            &format!(
                "[ \"$1\" = -j ] || exit 7\n[ \"$LC_ALL\" = C ] || exit 8\ncat <<'EOF'\n{SENSORS_JSON}EOF\n"
            ),
        );
        assert_eq!(
            run(good.clone(), 5000).unwrap(),
            parse(SENSORS_JSON.as_bytes()).unwrap()
        );

        let slow = script(&dir.0, "slow", "echo '{}'\nsleep 10\n");
        let started = Instant::now();
        let error = run(slow, 300).unwrap_err();
        assert!(
            started.elapsed() < Duration::from_millis(800),
            "killed at the deadline, took {:?}",
            started.elapsed()
        );
        assert_eq!(error.code, "sensor_source");
        assert!(
            error.message.contains("did not finish within 300 ms"),
            "{error}"
        );

        let big =
            script(&dir.0, "big", "head -c 1100000 /dev/zero | tr '\\0' ' '\n");
        let error = run(big, 5000).unwrap_err();
        assert_eq!(error.code, "sensor_source");
        assert!(error.message.contains("more than 1048576 bytes"), "{error}");

        let failing =
            script(&dir.0, "failing", "echo 'No sensors found!' >&2\nexit 1\n");
        let error = run(failing, 5000).unwrap_err();
        assert_eq!(error.code, "sensor_source");
        assert!(
            error.message.contains("No sensors found!")
                && error.message.contains("exit status: 1"),
            "{error}"
        );

        let error = run(dir.0.join("missing"), 5000).unwrap_err();
        assert_eq!(error.code, "sensor_source");
        assert!(
            error.message.contains("install lm-sensors")
                && error.message.contains("--source hwmon"),
            "{error}"
        );

        let malformed = script(&dir.0, "malformed", "echo 'not json'\n");
        assert_eq!(run(malformed, 5000).unwrap_err().code, "sensor_source");
        let empty = script(&dir.0, "empty", "echo '{}'\n");
        let error = run(empty, 5000).unwrap_err();
        assert!(
            error.code == "sensor_source"
                && error.message.contains("no sensors"),
            "{error}"
        );

        // Source over the runner: requested ids only; duplicate ids are ambiguous.
        let base = SENSORS_JSON.trim_end().strip_suffix('}').unwrap();
        let duplicated = script(
            &dir.0,
            "duplicated",
            &format!(
                "cat <<'EOF'\n{base},\"acpitz-acpi-0\":{{\"t\":{{\"temp1_input\":1.0}}}},\"acpitz-acpi-0\":{{\"t\":{{\"temp1_input\":2.0}}}}}}\nEOF\n"
            ),
        );
        let mut config = Config::default();
        config.sensors_command = duplicated;
        let mut source = Source::from_config(&config, SourceKind::Sensors);
        assert_eq!(source.kind(), SourceKind::Sensors);
        let ids: BTreeSet<_> = [
            "k10temp-pci-00c3/temp1_input",
            "nct6798-isa-0290/temp7_input",
            "acpitz-acpi-0/temp1_input",
            "nope-isa-0000/temp1_input",
        ]
        .map(id)
        .into();
        let values = source.sample(&ids).unwrap();
        assert_eq!(
            values,
            BTreeMap::from([
                (id("k10temp-pci-00c3/temp1_input"), Some(value(42.75))),
                (id("nct6798-isa-0290/temp7_input"), None),
                (id("acpitz-acpi-0/temp1_input"), None)
            ])
        );
        assert_eq!(source.list().unwrap().len(), 38);
    }
}
