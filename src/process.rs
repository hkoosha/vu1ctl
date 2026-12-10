//! Child commands (`sensors`, input commands, `nvidia-smi`) run with a deadline
//! and bounded output; the OS ends each with everything it started.
use std::io::{
    self,
    Read,
};
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::{
    Duration,
    Instant,
};

use crate::control::error::CommandError;
use crate::os::{
    Processes,
    Spawned,
};

/// The most standard output a command may print.
pub const MAX_OUTPUT: usize = 1024 * 1024;
const MAX_STDERR: usize = 64 * 1024;
const POLL: Duration = Duration::from_millis(10);

fn source_error(message: impl Into<String>) -> CommandError {
    CommandError::new("sensor_source", message)
}

enum Captured {
    Stdout(io::Result<(Vec<u8>, bool)>),
    Stderr(Vec<u8>),
}

/// Runs `command` as the root of a process tree and returns its standard
/// output, at most `MAX_OUTPUT` bytes. Past `timeout` the tree is killed; a
/// failed exit is an error carrying its standard error. `spawn_error`
/// describes a command that cannot start.
pub fn capture(
    command: Command,
    timeout: Duration,
    spawn_error: impl FnOnce(io::Error) -> CommandError,
) -> Result<Vec<u8>, CommandError> {
    let program = command.get_program().to_string_lossy().into_owned();
    let deadline = Instant::now() + timeout;
    let Spawned {
        mut tree,
        stdout,
        stderr,
    } = crate::os::host().spawn_tree(command).map_err(spawn_error)?;
    let (tx, rx) = mpsc::channel();
    let out_tx = tx.clone();
    thread::spawn(move || {
        let _ = out_tx.send(Captured::Stdout(read_capped(stdout)));
    });
    thread::spawn(move || {
        let _ = tx.send(Captured::Stderr(drain_capped(stderr)));
    });
    let (mut output, mut errors, mut status): (
        Option<Vec<u8>>,
        Option<Vec<u8>>,
        _,
    ) = (None, None, None);
    loop {
        if status.is_none() {
            status = tree.try_wait().map_err(|e| {
                tree.kill_tree();
                source_error(format!("waiting for `{program}`: {e}"))
            })?;
        }
        if let (Some(status), true, Some(errors)) =
            (status, output.is_some(), errors.as_deref())
        {
            if !status.success() {
                let errors = String::from_utf8_lossy(errors);
                let errors = errors.trim();
                return Err(source_error(if errors.is_empty() {
                    format!("`{program}` failed with {status}")
                }
                else {
                    format!("`{program}` failed with {status}: {errors}")
                }));
            }
            return Ok(output.take().unwrap_or_default());
        }
        let now = Instant::now();
        if now >= deadline {
            tree.kill_tree();
            return Err(source_error(format!(
                "`{program}` did not finish within {} ms and was killed",
                timeout.as_millis()
            )));
        }
        match rx.recv_timeout(POLL.min(deadline - now)) {
            Ok(Captured::Stdout(Ok((bytes, false)))) => output = Some(bytes),
            Ok(Captured::Stdout(Ok((_, true)))) => {
                tree.kill_tree();
                return Err(source_error(format!(
                    "`{program}` printed more than {MAX_OUTPUT} bytes"
                )));
            }
            Ok(Captured::Stdout(Err(e))) => {
                tree.kill_tree();
                return Err(source_error(format!(
                    "reading `{program}` output: {e}"
                )));
            }
            Ok(Captured::Stderr(bytes)) => errors = Some(bytes),
            Err(_) => {}
        }
    }
}

/// Read at most `MAX_OUTPUT` bytes; `true` when the stream had more.
fn read_capped(stream: impl Read) -> io::Result<(Vec<u8>, bool)> {
    let mut bytes = Vec::new();
    stream.take(MAX_OUTPUT as u64 + 1).read_to_end(&mut bytes)?;
    let over = bytes.len() > MAX_OUTPUT;
    Ok((bytes, over))
}
/// Keep the first `MAX_STDERR` bytes and discard the rest so the child never
/// blocks on a full pipe.
fn drain_capped(mut stream: impl Read) -> Vec<u8> {
    let (mut kept, mut buffer) = (Vec::new(), [0; 8192]);
    loop {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => return kept,
            Ok(n) => {
                let room = MAX_STDERR - kept.len();
                kept.extend_from_slice(&buffer[..n.min(room)]);
            }
        }
    }
}
