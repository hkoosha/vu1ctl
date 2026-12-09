//! `Stdin` on Windows: a reader thread does the blocking reads into a
//! bounded channel; the consumer waits at most 100 ms at a time and checks
//! the stop flags. Dropping the reader cancels the thread's pending read
//! with `CancelSynchronousIo` and joins it, so serial ownership and
//! controller workers are released exactly as on Unix. Works for pipes,
//! files and consoles.
use std::fs::File;
use std::io::{
    self,
    BufRead,
    BufReader,
    Read,
};
use std::os::windows::io::{
    AsHandle,
    AsRawHandle,
};
use std::sync::Arc;
use std::sync::atomic::{
    AtomicBool,
    Ordering,
};
use std::sync::mpsc::{
    self,
    Receiver,
    RecvTimeoutError,
};
use std::thread::{
    self,
    JoinHandle,
};
use std::time::{
    Duration,
    Instant,
};

use windows_sys::Win32::System::IO::CancelSynchronousIo;

use crate::control::os::{
    Host,
    Stdin,
};

/// How often the consumer checks the stop flags while no input arrives.
const POLL: Duration = Duration::from_millis(100);
/// Chunks the reader may read ahead of the consumer.
const AHEAD: usize = 4;
/// How long dropping waits for the reader thread to give up its read.
const CANCEL_WAIT: Duration = Duration::from_secs(1);

/// One read of the reader thread: bytes, end of input (empty), or an error.
type Chunk = io::Result<Vec<u8>>;

struct ThreadInput {
    chunks: Option<Receiver<Chunk>>,
    pending: Vec<u8>,
    offset: usize,
    done: bool,
    stops: Vec<Arc<AtomicBool>>,
    reader: Option<JoinHandle<()>>,
}

impl Read for ThreadInput {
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
            if self.offset < self.pending.len() {
                let count = bytes.len().min(self.pending.len() - self.offset);
                bytes[..count].copy_from_slice(
                    &self.pending[self.offset..self.offset + count],
                );
                self.offset += count;
                return Ok(count);
            }
            if self.done {
                return Ok(0);
            }
            let Some(chunks) = &self.chunks
            else {
                return Ok(0);
            };
            match chunks.recv_timeout(POLL) {
                Ok(Ok(chunk)) if chunk.is_empty() => self.done = true,
                Ok(Ok(chunk)) => {
                    self.pending = chunk;
                    self.offset = 0;
                }
                Ok(Err(error)) => {
                    self.done = true;
                    return Err(error);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => self.done = true,
            }
        }
    }
}

impl Drop for ThreadInput {
    /// Closes the channel (a reader between reads then stops at its next
    /// send) and cancels a read in progress until the thread ends; a read
    /// that cannot be cancelled within a second is left to finish on its
    /// own.
    fn drop(&mut self) {
        drop(self.chunks.take());
        let Some(reader) = self.reader.take()
        else {
            return;
        };
        let started = Instant::now();
        while !reader.is_finished() && started.elapsed() < CANCEL_WAIT {
            // SAFETY: the handle of a thread this value owns and has not
            // joined; fails harmlessly when no read is in progress.
            unsafe { CancelSynchronousIo(reader.as_raw_handle()) };
            thread::sleep(Duration::from_millis(10));
        }
        if reader.is_finished() {
            let _ = reader.join();
        }
    }
}

impl Stdin for Host {
    fn duplicate(&self) -> io::Result<File> {
        Ok(File::from(io::stdin().as_handle().try_clone_to_owned()?))
    }
    fn interruptible(
        &self,
        mut input: File,
        stops: Vec<Arc<AtomicBool>>,
    ) -> io::Result<Box<dyn BufRead + Send>> {
        let (sender, chunks) = mpsc::sync_channel::<Chunk>(AHEAD);
        let reader = thread::Builder::new().name("vu1-stdin".into()).spawn(
            move || {
                let mut buffer = vec![0; 4096];
                loop {
                    let chunk = match input.read(&mut buffer) {
                        Ok(count) => Ok(buffer[..count].to_vec()),
                        // A pipe whose writer closed reports this, not 0.
                        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {
                            Ok(Vec::new())
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                            continue;
                        }
                        Err(e) => Err(e),
                    };
                    let last =
                        !matches!(&chunk, Ok(bytes) if !bytes.is_empty());
                    if sender.send(chunk).is_err() || last {
                        return;
                    }
                }
            },
        )?;
        Ok(Box::new(BufReader::with_capacity(
            4096,
            ThreadInput {
                chunks: Some(chunks),
                pending: Vec::new(),
                offset: 0,
                done: false,
                stops,
                reader: Some(reader),
            },
        )))
    }
}
