#![cfg(unix)]
//! Store tests that need Unix symlinks and FIFOs.
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{
    AtomicU64,
    Ordering,
};
use std::time::{
    Duration,
    Instant,
};

use vu1ctl::serial::device::DialUid;
use vu1ctl::server::config::Config;
use vu1ctl::server::store::{
    DialName,
    RecordPatch,
    Store,
    StoreCapacity,
    store_capacity,
};

const UID: &str = "000102030405060708090a0b";
static NEXT: AtomicU64 = AtomicU64::new(1);
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "vu1-application-unix-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn uid() -> DialUid {
    UID.parse().unwrap()
}
/// The production default: publication fsyncs a file and its directory, which
/// on shared CI storage can take well over a second.
fn store_timeout() -> Duration {
    Config::default().store_timeout
}
fn store(temp: &Temp) -> Store {
    Store::open(&temp.0, store_capacity!(8), store_timeout()).unwrap()
}
fn name(text: &str) -> Option<DialName> {
    Some(DialName::try_from_str(text).unwrap())
}
fn close(store: &Store) {
    store.shutdown(store_timeout()).unwrap();
}

#[test]
fn symlink_state_is_rejected_and_interrupted_temp_is_not_published() {
    let temp = Temp::new();
    let storage = store(&temp);
    storage
        .patch(
            uid(),
            RecordPatch {
                name: name("Committed"),
                ..Default::default()
            },
        )
        .unwrap();
    close(&storage);
    fs::write(temp.0.join("dials/.upload-dead-999"), b"incomplete").unwrap();
    let reopened = store(&temp);
    assert_eq!(
        reopened.record(uid()).unwrap().unwrap().name.as_str(),
        "Committed"
    );
    close(&reopened);
    let filename = temp.0.join(format!("dials/{UID}.toml"));
    fs::rename(&filename, temp.0.join("external.toml")).unwrap();
    std::os::unix::fs::symlink(temp.0.join("external.toml"), filename).unwrap();
    assert!(Store::open(&temp.0, store_capacity!(8), store_timeout()).is_err());
}
#[test]
fn special_files_are_rejected_without_blocking_state_load() {
    let temp = Temp::new();
    let storage = store(&temp);
    close(&storage);
    let path = temp.0.join(format!("dials/{UID}.toml"));
    let cpath =
        std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: the CString is NUL-terminated and remains alive for the syscall.
    assert_eq!(unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }, 0);
    let started = Instant::now();
    assert!(Store::open(&temp.0, store_capacity!(8), store_timeout()).is_err());
    assert!(started.elapsed() < Duration::from_secs(1));
}
