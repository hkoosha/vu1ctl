#![cfg(unix)]

use std::fs::File;
use std::io::{
    Read,
    Write,
};
use std::os::fd::{
    AsRawFd,
    FromRawFd,
};
use std::path::PathBuf;
use std::sync::atomic::{
    AtomicBool,
    AtomicU64,
    Ordering,
};
use std::sync::{
    Arc,
    Mutex,
};
use std::thread::{
    self,
    JoinHandle,
};
use std::time::Duration;

pub const UID: &str = "000102030405060708090a0b";
static NEXT: AtomicU64 = AtomicU64::new(1);

pub struct TempDir(pub PathBuf);
impl TempDir {
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "vu1-e2e-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Every command the hub received: its code and payload.
pub type Writes = Arc<Mutex<Vec<(u8, Vec<u8>)>>>;

/// A real POSIX TTY carrying the legacy ASCII protocol, not a fake controller.
/// The wire transcripts prove host behavior only, never physical firmware behavior.
pub struct Hub {
    pub path: PathBuf,
    pub writes: Writes,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}
impl Hub {
    pub fn new() -> Self {
        let mut master = -1;
        let mut slave = -1;
        // SAFETY: openpty initializes two descriptors; null optional arguments
        // select the platform defaults. Descriptor ownership is transferred once.
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    // `*mut` coerces to Linux's `*const` and matches macOS's `*mut`.
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            },
            0
        );
        let mut name: [libc::c_char; 256] = [0; 256];
        // SAFETY: slave is open and name is a writable fixed-size buffer.
        assert_eq!(
            unsafe { libc::ttyname_r(slave, name.as_mut_ptr(), name.len()) },
            0
        );
        // SAFETY: ttyname_r succeeded and NUL-terminated the buffer.
        let path = PathBuf::from(
            unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }
                .to_str()
                .unwrap(),
        );
        // SAFETY: no other owner has been created for these descriptors.
        unsafe {
            libc::close(slave);
        }
        let mut port = unsafe { File::from_raw_fd(master) };
        let writes = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let recorded = writes.clone();
        let stopped = stop.clone();
        let worker = thread::spawn(move || {
            let mut partial = Vec::with_capacity(2200);
            let mut easing = [
                5u32,
                50,
                10,
                50,
            ];
            let mut read_buffer = [0u8; 512];
            while !stopped.load(Ordering::Acquire) {
                let mut poll = libc::pollfd {
                    fd: port.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: poll points to one valid descriptor record.
                if unsafe { libc::poll(&mut poll, 1, 20) } <= 0 {
                    continue;
                }
                match port.read(&mut read_buffer) {
                    Ok(0) | Err(_) => {
                        thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    Ok(count) => {
                        for &byte in &read_buffer[..count] {
                            if byte == b'\n' {
                                if partial.last() == Some(&b'\r') {
                                    partial.pop();
                                }
                                if partial.first() == Some(&b'>') {
                                    let line =
                                        std::str::from_utf8(&partial).unwrap();
                                    assert!(line.len() >= 9);
                                    let command =
                                        u8::from_str_radix(&line[1..3], 16)
                                            .unwrap();
                                    let length =
                                        usize::from_str_radix(&line[5..9], 16)
                                            .unwrap();
                                    assert_eq!(
                                        line.len(),
                                        9 + 2 * length,
                                        "invalid command length"
                                    );
                                    let payload: Vec<u8> = line.as_bytes()[9..]
                                        .as_chunks::<2>()
                                        .0
                                        .iter()
                                        .map(|hex| {
                                            u8::from_str_radix(
                                                std::str::from_utf8(hex)
                                                    .unwrap(),
                                                16,
                                            )
                                            .unwrap()
                                        })
                                        .collect();
                                    recorded
                                        .lock()
                                        .unwrap()
                                        .push((command, payload));
                                    if let Some(field) = (0x14..=0x17)
                                        .contains(&command)
                                        .then_some(
                                            command.wrapping_sub(0x14) as usize
                                        )
                                    {
                                        assert_eq!(length, 5);
                                        let data = &line.as_bytes()[11..19];
                                        easing[field] = u32::from_str_radix(
                                            std::str::from_utf8(data).unwrap(),
                                            16,
                                        )
                                        .unwrap();
                                    }
                                    let (kind, response): (u8, Vec<u8>) =
                                        match command {
                                            0x07 => {
                                                let mut map = vec![0; 100];
                                                map[0] = 1;
                                                (3, map)
                                            }
                                            0x0b => (2, (0..12).collect()),
                                            0x18 => (
                                                2,
                                                easing
                                                    .iter()
                                                    .flat_map(|value| {
                                                        value.to_be_bytes()
                                                    })
                                                    .collect(),
                                            ),
                                            0x19 => {
                                                (2, b"fixture-build".to_vec())
                                            }
                                            0x20 => (
                                                2,
                                                b"fixture-firmware".to_vec(),
                                            ),
                                            0x21 => (
                                                2,
                                                b"fixture-hardware".to_vec(),
                                            ),
                                            0x22 => (2, b"v1".to_vec()),
                                            0x11 => (
                                                2,
                                                1100u32.to_be_bytes().to_vec(),
                                            ),
                                            0xf3 => (3, vec![0x0a]),
                                            _ => (5, vec![0; 4]),
                                        };
                                    let mut reply = format!(
                                        "<{command:02X}{kind:02X}{:04X}",
                                        response.len()
                                    );
                                    for value in response {
                                        use std::fmt::Write as _;
                                        write!(&mut reply, "{value:02X}")
                                            .unwrap();
                                    }
                                    reply.push_str("\r\n");
                                    let _ = port.write_all(reply.as_bytes());
                                }
                                partial.clear();
                            }
                            else {
                                partial.push(byte);
                                assert!(
                                    partial.len() <= 2200,
                                    "unbounded host serial frame"
                                );
                            }
                        }
                    }
                }
            }
        });
        Self {
            path,
            writes,
            stop,
            worker: Some(worker),
        }
    }
}
impl Drop for Hub {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
    }
}
