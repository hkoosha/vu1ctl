#![cfg(unix)]
//! Unix permission, inode and symlink guarantees of the sensors configuration
//! store; the portable behavior lives in `sensors_config.rs`.

use std::fs;
use std::os::unix::fs::{
    MetadataExt,
    PermissionsExt,
    symlink,
};
use std::path::{
    Path,
    PathBuf,
};
use std::sync::atomic::{
    AtomicUsize,
    Ordering,
};

use vu1ctl::sensors::config::Config;
use vu1ctl::sensors::config_store::{
    self,
    Saved,
};

struct TempDir(PathBuf);
impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "vu1ctl-config-unix-{label}-{}-{}",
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

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn saving_creates_a_private_directory() {
    let dir = TempDir::new("mode");
    let path = dir.0.join("nested").join("vu1.toml");
    config_store::save(&path, &Config::default()).unwrap();
    assert_eq!(mode(path.parent().unwrap()), 0o700);
    assert_eq!(Config::load(&path).unwrap(), Config::default());
}

#[test]
fn symlinks_are_not_regular_files() {
    let dir = TempDir::new("symlink");
    let target = dir.0.join("real.toml");
    fs::write(&target, "version = 1\n").unwrap();
    symlink(&target, dir.0.join("link.toml")).unwrap();
    assert!(
        Config::load(&dir.0.join("link.toml")).is_err(),
        "symlinks are not regular files"
    );
}

#[test]
fn backups_are_private_and_unchanged_saves_write_nothing() {
    let dir = TempDir::new("backup");
    let path = dir.0.join("vu1.toml");
    let backup = config_store::backup_path(&path);
    let inode = |path: &PathBuf| fs::metadata(path).unwrap().ino();

    let mut config = Config::default();
    assert_eq!(config_store::save(&path, &config).unwrap(), Saved::Created);
    config.defaults.value =
        Some(vu1ctl::serial::needle::Percent::try_make(40).unwrap());
    assert_eq!(config_store::save(&path, &config).unwrap(), Saved::Replaced);
    assert_eq!(mode(&backup), 0o600);

    let before = (inode(&path), inode(&backup));
    assert_eq!(
        config_store::save(&path, &config).unwrap(),
        Saved::Unchanged
    );
    assert_eq!(
        (inode(&path), inode(&backup)),
        before,
        "an unchanged save writes neither file"
    );
}

#[test]
fn a_rewrite_keeps_who_can_read_the_file() {
    let dir = TempDir::new("keep-mode");
    let path = dir.0.join("vu1.toml");
    let mut config = Config::default();
    config_store::save(&path, &config).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    config.defaults.value =
        Some(vu1ctl::serial::needle::Percent::try_make(40).unwrap());
    assert_eq!(config_store::save(&path, &config).unwrap(), Saved::Replaced);
    assert_eq!(
        mode(&path),
        0o640,
        "a service reading it through its group still can"
    );
    assert_eq!(mode(&config_store::backup_path(&path)), 0o600);
}

#[test]
#[cfg(feature = "source_json")]
fn commands_read_numbers_or_filtered_json() {
    use std::time::{
        Duration,
        Instant,
    };

    use vu1ctl::sensors::binding::SensorValue;
    use vu1ctl::sensors::input::External;

    let sh = |script: &str, filter: Option<&str>| {
        External::command(
            vec![
                "sh".into(),
                "-c".into(),
                script.into(),
            ],
            filter.map(Into::into),
        )
        .unwrap()
    };
    let read = |script: &str, filter: Option<&str>| {
        sh(script, filter).read(Duration::from_secs(5), None)
    };
    let value = |raw: f64| SensorValue::try_make(raw).unwrap();
    assert_eq!(
        read("echo ' 42.5 '", None),
        Ok(value(42.5)),
        "whitespace aside"
    );
    assert_eq!(read("echo -1e3", None), Ok(value(-1000.0)));
    assert_eq!(
        read("echo '[1, 2]'", Some(".[] * 10")),
        Ok(value(10.0)),
        "the first output counts"
    );

    for (script, why) in [
        ("echo abc", "not a number"),
        ("echo nan", "not finite"),
        ("echo 1; exit 3", "a failed command"),
        ("sleep 10", "a command past the timeout"),
    ] {
        let started = Instant::now();
        assert!(
            sh(script, None)
                .read(Duration::from_millis(500), None)
                .is_err(),
            "{why} gives no reading"
        );
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{why} is bounded"
        );
    }
}

#[test]
fn each_command_runs_for_its_dials_longest_timeout() {
    use vu1ctl::sensors::Source;
    use vu1ctl::sensors::binding::SensorValue;

    let config = |timeouts: &[&str]| {
        let dials: String = timeouts
            .iter()
            .enumerate()
            .map(|(n, timeout)| {
                format!(
                    "[[dial]]\nname = \"d{n}\"\nuid = \"{n:024}\"\n[[dial.source]]\ncommand = [\"sh\", \"-c\", \"sleep 0.4; echo 5\"]\n{timeout}\n"
                )
            })
            .collect();
        Config::parse(&format!(
            "version = 1\ninterval_ms = 200\nsensors_timeout_ms = 2000\n{dials}"
        ))
        .unwrap()
    };
    let sample = |config: &Config| {
        let mut source = Source::from_config(config, config.source);
        let readings = vu1ctl::sensors::sample(
            &mut source,
            config.dials.iter().map(|dial| {
                let source = &dial.sources[0];
                (
                    &source.input,
                    false,
                    config.timeout(dial.settings_of(source)),
                )
            }),
        );
        assert_eq!(readings.len(), 1, "the shared command runs once");
        readings.into_values().next().unwrap()
    };
    assert!(
        sample(&config(&[""])).is_err(),
        "without its own timeout, the tick kills it"
    );
    assert_eq!(
        sample(&config(&[
            "",
            "timeout_ms = 3000"
        ])),
        Ok(SensorValue::try_make(5.0).unwrap()),
        "the longer timeout of a sharing dial lets it finish"
    );
}
