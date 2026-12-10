//! Bounded reads and crash-safe replacement of files.
use std::fs;
use std::io::{
    Read,
    Write,
};
use std::path::Path;
use std::sync::atomic::{
    AtomicU64,
    Ordering,
};
use std::time::{
    Duration,
    Instant,
    SystemTime,
    UNIX_EPOCH,
};

use crate::control::error::CommandError;
use crate::control::os::{
    self,
    PrivateFs,
    ReplaceError,
};

/// Largest image source a command reads.
pub const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;

fn storage(message: impl Into<String>) -> CommandError {
    CommandError::new("storage", message)
}
fn io_error(
    path: &Path,
    e: std::io::Error,
) -> CommandError {
    storage(format!("{}: {e}", shown(path)))
}
/// `path` for messages.
fn shown(path: &Path) -> String {
    os::host().display_path(path).display().to_string()
}
pub fn read_bounded(
    path: &Path,
    cap: usize,
) -> Result<Vec<u8>, CommandError> {
    let file = os::host()
        .open_regular_no_follow(path)
        .map_err(|e| io_error(path, e))?;
    let metadata = file.metadata().map_err(|e| io_error(path, e))?;
    if !metadata.is_file() || metadata.len() > cap as u64 {
        return Err(storage(format!(
            "{}: file must be regular and at most {cap} bytes",
            shown(path)
        )));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(cap as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| io_error(path, e))?;
    if bytes.len() > cap {
        return Err(storage(format!(
            "{}: file grew past size limit",
            shown(path)
        )));
    }
    Ok(bytes)
}
static PUBLICATION_NONCE: AtomicU64 = AtomicU64::new(0);
/// How long `publish_file` retries a replacement the OS refuses for the
/// moment (Windows: a scanner or indexer holding the destination open).
const REPLACE_RETRY: Duration = Duration::from_secs(5);
/// Atomically replaces `destination`: writes a uniquely named temporary file in
/// the same directory, syncs it and replaces the destination with it durably
/// (`PrivateFs::replace_durably`). A failure leaves the previous complete file
/// in place.
pub fn publish_file(
    destination: &Path,
    bytes: &[u8],
) -> Result<(), CommandError> {
    let parent = destination
        .parent()
        .ok_or_else(|| storage("publication has no parent directory"))?;
    let nonce = PUBLICATION_NONCE.fetch_add(1, Ordering::Relaxed);
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| storage(format!("temporary file clock: {e}")))?
        .as_nanos();
    let temporary = parent.join(format!(
        ".upload-{}-{timestamp}-{nonce}",
        std::process::id()
    ));
    let result = (|| {
        let mut file = os::host()
            .create_private_file(&temporary)
            .map_err(|e| io_error(&temporary, e))?;
        file.write_all(bytes)
            .and_then(|_| file.flush())
            .and_then(|_| file.sync_all())
            .map_err(|e| io_error(&temporary, e))?;
        drop(file);
        os::host()
            .replace_durably(
                &temporary,
                destination,
                Instant::now() + REPLACE_RETRY,
            )
            .map_err(|error| match error {
                ReplaceError::NotReplaced(e) => io_error(destination, e),
                ReplaceError::NotConfirmed(e) => storage(format!("{}: replacement occurred but directory durability could not be confirmed: {e}", shown(destination))),
            })
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}
