//! `Stdin` on Unix: a duplicated descriptor read only after `poll` reports
//! it ready, so a stop is noticed within one 100 ms poll even while the
//! writer is idle. Nothing blocks for good, so interrupting releases serial
//! ownership and lets controller workers join.
use std::fs::File;
use std::io::{
    self,
    BufRead,
    BufReader,
    Read,
};
use std::os::fd::{
    AsRawFd,
    FromRawFd,
};
use std::sync::Arc;
use std::sync::atomic::{
    AtomicBool,
    Ordering,
};

use crate::control::os::{
    Host,
    Stdin,
};

struct PollInput {
    file: File,
    stops: Vec<Arc<AtomicBool>>,
}
impl Read for PollInput {
    fn read(
        &mut self,
        bytes: &mut [u8],
    ) -> io::Result<usize> {
        loop {
            if self.stops.iter().any(|stop| stop.load(Ordering::Acquire)) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "stdin interrupted; delivery may be incomplete",
                ));
            }
            let mut descriptor = libc::pollfd {
                fd: self.file.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd for a descriptor `self.file` owns.
            let ready = unsafe { libc::poll(&mut descriptor, 1, 100) };
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            if descriptor.revents & libc::POLLNVAL != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid stdin descriptor",
                ));
            }
            if ready > 0 {
                return self.file.read(bytes);
            }
        }
    }
}

impl Stdin for Host {
    fn duplicate(&self) -> io::Result<File> {
        // SAFETY: dup of the process's stdin descriptor; no memory involved.
        let fd = unsafe { libc::dup(libc::STDIN_FILENO) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: dup returned a new descriptor, transferred exactly once.
        Ok(unsafe { File::from_raw_fd(fd) })
    }
    fn interruptible(
        &self,
        input: File,
        stops: Vec<Arc<AtomicBool>>,
    ) -> io::Result<Box<dyn BufRead + Send>> {
        Ok(Box::new(BufReader::with_capacity(
            4096,
            PollInput { file: input, stops },
        )))
    }
}
