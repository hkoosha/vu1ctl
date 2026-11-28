use std::collections::BTreeMap;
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
use std::sync::mpsc::{
    self,
    SyncSender,
};
use std::sync::{
    Arc,
    Mutex,
    RwLock,
};
use std::thread::{
    self,
    JoinHandle,
};
use std::time::{
    Duration,
    Instant,
    SystemTime,
    UNIX_EPOCH,
};

use serde::{
    Deserialize,
    Serialize,
};

use crate::serial::device::{
    DialUid,
    MetadataFields,
};
use crate::serial::easing::EasingConfig;
use crate::serial::image::{
    self,
    PreparedImage,
};
use crate::server::os::{
    self,
    PrivateFs,
    ReplaceError,
};
use crate::server::rpc::RpcError;

pub const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;
const MAX_METADATA_BYTES: usize = 64 * 1024;
const MAX_RECORDS: usize = 1024;
const MAX_TOTAL_IMAGE_BYTES: usize = 128 * 1024 * 1024;

/// File-owner request queue size.
#[typekin::limit(domain = 1..=1024, error = StoreCapacityError, with = serde)]
pub struct StoreCapacity(usize);
/// On-disk dial metadata format. Every version reads, so an unsupported one
/// reaches its own load error rather than failing as a generic TOML value.
#[typekin::version(
    supported = {1},
    current = 1,
    noun = "dial metadata format",
    with = [serde, display],
)]
pub struct FormatVersion(u16);
/// User-chosen dial name: 3–30 ASCII letters, digits, spaces, '-' or '_'.
#[typekin::text(
    len = 3..=30,
    chars = [ascii_alphanumeric, ' ', '-', '_'],
    error = DialNameError,
    with = serde,
)]
pub struct DialName(String);
/// Revision of one dial's stored metadata; 0 before its first publication.
#[typekin::counter(panic_at = arithmetic, with = [serde, display])]
pub struct RecordGeneration(u64);
/// Publication counter of a dial's image source: 0 when loaded from disk,
/// then counting up from 1 with each publication.
#[typekin::counter(panic_at = arithmetic, with = [serde, display])]
pub struct ImageGeneration(u64);
/// CRC-32 of a stored image source.
#[typekin::nominal(with = [fmt_hex_lower])]
pub struct Crc32(u32);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DialRecord {
    pub version: FormatVersion,
    pub uid: DialUid,
    pub name: DialName,
    pub generation: RecordGeneration,
    #[serde(default)]
    pub metadata: MetadataFields,
    pub easing: Option<EasingConfig>,
}
impl DialRecord {
    pub fn new(uid: DialUid) -> Self {
        Self {
            version: FormatVersion::CURRENT,
            uid,
            name: DialName::try_make(format!("Dial {}", &uid.to_string()[..8]))
                .expect("'Dial ' and eight hex digits form a valid dial name"),
            generation: RecordGeneration::FIRST,
            metadata: MetadataFields::default(),
            easing: None,
        }
    }
}
#[derive(Clone)]
pub struct StoredImage {
    pub source: Arc<Vec<u8>>,
    pub prepared: PreparedImage,
    pub crc: Crc32,
    pub generation: ImageGeneration,
}
#[derive(Default)]
struct Snapshot {
    records: BTreeMap<DialUid, DialRecord>,
    images: BTreeMap<DialUid, StoredImage>,
}
#[derive(Clone, Default)]
pub struct RecordPatch {
    pub name: Option<DialName>,
    pub metadata: MetadataFields,
    pub easing: Option<EasingConfig>,
}
enum Work {
    Patch(
        DialUid,
        RecordPatch,
        SyncSender<Result<DialRecord, RpcError>>,
    ),
    Image(
        DialUid,
        Arc<Vec<u8>>,
        PreparedImage,
        bool,
        SyncSender<Result<(StoredImage, bool), RpcError>>,
    ),
    Stop(SyncSender<()>),
}
struct Inner {
    tx: SyncSender<Work>,
    snapshot: Arc<RwLock<Snapshot>>,
    timeout: Duration,
    join: Mutex<Option<JoinHandle<()>>>,
}
#[derive(Clone)]
pub struct Store(Arc<Inner>);
fn storage(message: impl Into<String>) -> RpcError {
    RpcError {
        code: "storage".into(),
        message: message.into(),
        details: None,
    }
}
fn io_error(
    path: &Path,
    e: std::io::Error,
) -> RpcError {
    storage(format!("{}: {e}", shown(path)))
}
/// `path` for messages.
fn shown(path: &Path) -> String {
    os::host().display_path(path).display().to_string()
}
fn lock_error() -> RpcError {
    storage("state snapshot lock poisoned")
}
fn admission_error<T>(error: mpsc::TrySendError<T>) -> RpcError {
    match error {
        mpsc::TrySendError::Full(_) => RpcError {
            code: "overloaded".into(),
            message: "file owner request capacity exhausted".into(),
            details: None,
        },
        mpsc::TrySendError::Disconnected(_) => {
            storage("file owner has stopped")
        }
    }
}
impl Store {
    pub fn open(
        root: &Path,
        capacity: StoreCapacity,
        timeout: Duration,
    ) -> Result<Self, RpcError> {
        if !root.is_absolute() {
            return Err(storage("state directory must be absolute"));
        }
        if timeout.is_zero() {
            return Err(storage("invalid file owner deadline configuration"));
        }
        make_directory(root)?;
        let root = fs::canonicalize(root).map_err(|e| io_error(root, e))?;
        let lock_path = root.join(".owner.lock");
        let lock = os::host()
            .open_private_file(&lock_path)
            .map_err(|e| io_error(&lock_path, e))?;
        if !lock
            .metadata()
            .map_err(|e| io_error(&lock_path, e))?
            .is_file()
        {
            return Err(storage("state owner lock must be a regular file"));
        }
        lock.try_lock().map_err(|e| {
            storage(format!(
                "{}: state directory is already owned or cannot be locked: {e}",
                shown(&root)
            ))
        })?;
        make_directory(&root.join("dials"))?;
        make_directory(&root.join("images"))?;
        let snapshot = Arc::new(RwLock::new(load(&root)?));
        let owner_snapshot = snapshot.clone();
        let (tx, rx) = mpsc::sync_channel(capacity.raw());
        let join = thread::Builder::new()
            .name("vu1-files".into())
            .spawn(move || {
                let _lock = lock;
                while let Ok(work) = rx.recv() {
                    match work {
                        Work::Patch(uid, patch, reply) => {
                            let result = patch_record(
                                &root,
                                &owner_snapshot,
                                uid,
                                patch,
                            );
                            let _ = reply.try_send(result);
                        }
                        Work::Image(uid, source, prepared, force, reply) => {
                            let result = publish_image(
                                &root,
                                &owner_snapshot,
                                uid,
                                source,
                                prepared,
                                force,
                            );
                            let _ = reply.try_send(result);
                        }
                        Work::Stop(reply) => {
                            let _ = reply.try_send(());
                            break;
                        }
                    }
                }
            })
            .map_err(|e| storage(format!("cannot start file owner: {e}")))?;
        Ok(Self(Arc::new(Inner {
            tx,
            snapshot,
            timeout,
            join: Mutex::new(Some(join)),
        })))
    }
    pub fn record(
        &self,
        uid: DialUid,
    ) -> Result<Option<DialRecord>, RpcError> {
        Ok(self
            .0
            .snapshot
            .read()
            .map_err(|_| lock_error())?
            .records
            .get(&uid)
            .cloned())
    }
    pub fn records(&self) -> Result<Vec<DialRecord>, RpcError> {
        Ok(self
            .0
            .snapshot
            .read()
            .map_err(|_| lock_error())?
            .records
            .values()
            .cloned()
            .collect())
    }
    pub fn image(
        &self,
        uid: DialUid,
    ) -> Result<Option<StoredImage>, RpcError> {
        Ok(self
            .0
            .snapshot
            .read()
            .map_err(|_| lock_error())?
            .images
            .get(&uid)
            .cloned())
    }
    pub fn patch(
        &self,
        uid: DialUid,
        patch: RecordPatch,
    ) -> Result<DialRecord, RpcError> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.0
            .tx
            .try_send(Work::Patch(uid, patch, tx))
            .map_err(admission_error)?;
        rx.recv_timeout(self.0.timeout).map_err(|e| storage(format!("file publication wait failed: {e}; publication may still complete")))?
    }
    pub fn publish_image(
        &self,
        uid: DialUid,
        source: Vec<u8>,
        prepared: PreparedImage,
        force: bool,
    ) -> Result<(StoredImage, bool), RpcError> {
        if source.len() > MAX_SOURCE_BYTES {
            return Err(storage("source image exceeds 4 MiB"));
        }
        let (tx, rx) = mpsc::sync_channel(1);
        self.0
            .tx
            .try_send(Work::Image(uid, Arc::new(source), prepared, force, tx))
            .map_err(admission_error)?;
        rx.recv_timeout(self.0.timeout).map_err(|e| storage(format!("image publication wait failed: {e}; publication may still complete")))?
    }
    pub fn shutdown(
        &self,
        timeout: Duration,
    ) -> Result<(), RpcError> {
        let mut join =
            self.0.join.try_lock().map_err(|_| {
                storage("file owner shutdown already in progress")
            })?;
        if join.is_none() {
            return Ok(());
        }
        let (tx, rx) = mpsc::sync_channel(1);
        let deadline = Instant::now() + timeout;
        let mut work = Work::Stop(tx);
        loop {
            match self.0.tx.try_send(work) {
                Ok(()) => break,
                Err(mpsc::TrySendError::Full(returned)) => {
                    work = returned;
                    if Instant::now() >= deadline {
                        return Err(storage(
                            "file owner shutdown admission deadline",
                        ));
                    }
                    thread::sleep(Duration::from_millis(1));
                }
                Err(error) => return Err(admission_error(error)),
            }
        }
        rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|e| {
                storage(format!("file owner shutdown deadline: {e}"))
            })?;
        if let Some(handle) = join.take() {
            handle.join().map_err(|_| storage("file owner panicked"))?;
        }
        Ok(())
    }
}
fn make_directory(path: &Path) -> Result<(), RpcError> {
    os::host()
        .create_private_dir(path)
        .map_err(|e| io_error(path, e))
}
pub fn read_bounded(
    path: &Path,
    cap: usize,
) -> Result<Vec<u8>, RpcError> {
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
fn canonical_uid(
    path: &Path,
    extension: &str,
) -> Result<DialUid, RpcError> {
    let filename = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| storage("non-UTF8 state filename"))?;
    let uid_text = filename.strip_suffix(extension).ok_or_else(|| {
        storage(format!("{}: unexpected state filename", shown(path)))
    })?;
    let uid: DialUid = uid_text
        .parse()
        .map_err(|e| storage(format!("{}: invalid UID: {e}", shown(path))))?;
    if uid.to_string() != uid_text {
        return Err(storage(format!(
            "{}: UID filename must use canonical lowercase hex",
            shown(path)
        )));
    }
    Ok(uid)
}
fn load(root: &Path) -> Result<Snapshot, RpcError> {
    let mut snapshot = Snapshot::default();
    for (number, entry) in fs::read_dir(root.join("dials"))
        .map_err(|e| io_error(root, e))?
        .enumerate()
    {
        if number >= MAX_RECORDS * 2 {
            return Err(storage(
                "too many metadata directory entries, including interrupted uploads",
            ));
        }
        let path = entry.map_err(|e| io_error(root, e))?.path();
        if path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.starts_with(".upload-"))
        {
            continue;
        }
        if snapshot.records.len() >= MAX_RECORDS {
            return Err(storage("too many stored dials"));
        }
        let uid = canonical_uid(&path, ".toml")?;
        let bytes = read_bounded(&path, MAX_METADATA_BYTES)?;
        let text = std::str::from_utf8(&bytes)
            .map_err(|e| storage(format!("{}: {e}", shown(&path))))?;
        let record: DialRecord = toml::from_str(text)
            .map_err(|e| storage(format!("{}: {e}", shown(&path))))?;
        record
            .version
            .require_supported()
            .map_err(|e| storage(format!("{}: {e}", shown(&path))))?;
        if record.uid != uid {
            return Err(storage(format!(
                "{}: UID does not match filename",
                shown(&path)
            )));
        }
        snapshot.records.insert(uid, record);
    }
    let mut total = 0usize;
    for (number, entry) in fs::read_dir(root.join("images"))
        .map_err(|e| io_error(root, e))?
        .enumerate()
    {
        if number >= MAX_RECORDS * 2 {
            return Err(storage(
                "too many image directory entries, including interrupted uploads",
            ));
        }
        let path = entry.map_err(|e| io_error(root, e))?.path();
        if path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.starts_with(".upload-"))
        {
            continue;
        }
        if snapshot.images.len() >= MAX_RECORDS {
            return Err(storage("too many stored images"));
        }
        let uid = canonical_uid(&path, ".source")?;
        let bytes = read_bounded(&path, MAX_SOURCE_BYTES)?;
        total += bytes.len();
        if total > MAX_TOTAL_IMAGE_BYTES {
            return Err(storage("stored source images exceed 128 MiB"));
        }
        let prepared = image::prepare(&bytes).map_err(|e| {
            storage(format!("{}: invalid stored image: {e}", shown(&path)))
        })?;
        snapshot.images.insert(
            uid,
            StoredImage {
                crc: Crc32::make(crc32fast::hash(&bytes)),
                source: Arc::new(bytes),
                prepared,
                generation: ImageGeneration::FIRST,
            },
        );
    }
    Ok(snapshot)
}
fn patch_record(
    root: &Path,
    cache: &RwLock<Snapshot>,
    uid: DialUid,
    patch: RecordPatch,
) -> Result<DialRecord, RpcError> {
    let mut record = {
        let snapshot = cache.read().map_err(|_| lock_error())?;
        if !snapshot.records.contains_key(&uid)
            && snapshot.records.len() >= MAX_RECORDS
        {
            return Err(storage("too many stored dials"));
        }
        snapshot
            .records
            .get(&uid)
            .cloned()
            .unwrap_or_else(|| DialRecord::new(uid))
    };
    if let Some(name) = patch.name {
        record.name = name;
    }
    if let Some(field) = patch.metadata.build {
        record.metadata.build = Some(field);
    }
    if let Some(field) = patch.metadata.firmware {
        record.metadata.firmware = Some(field);
    }
    if let Some(field) = patch.metadata.hardware {
        record.metadata.hardware = Some(field);
    }
    if let Some(field) = patch.metadata.protocol {
        record.metadata.protocol = Some(field);
    }
    if let Some(easing) = patch.easing {
        record.easing = Some(easing);
    }
    record.generation = record
        .generation
        .next()
        .map_err(|_| storage("metadata generation exhausted"))?;
    let text = toml::to_string(&record)
        .map_err(|e| storage(format!("serialize metadata: {e}")))?;
    if text.len() > MAX_METADATA_BYTES {
        return Err(storage("serialized metadata exceeds limit"));
    }
    publish_file(
        &root.join("dials").join(format!("{uid}.toml")),
        text.as_bytes(),
    )?;
    cache
        .write()
        .map_err(|_| lock_error())?
        .records
        .insert(uid, record.clone());
    Ok(record)
}
fn publish_image(
    root: &Path,
    cache: &RwLock<Snapshot>,
    uid: DialUid,
    source: Arc<Vec<u8>>,
    prepared: PreparedImage,
    force: bool,
) -> Result<(StoredImage, bool), RpcError> {
    let generation = {
        let snapshot = cache.read().map_err(|_| lock_error())?;
        let existing = snapshot.images.get(&uid);
        if !force
            && let Some(existing) = existing
            && existing.source.as_slice() == source.as_slice()
        {
            return Ok((existing.clone(), false));
        }
        if existing.is_none() && snapshot.images.len() >= MAX_RECORDS {
            return Err(storage("too many stored images"));
        }
        let total: usize =
            snapshot.images.values().map(|i| i.source.len()).sum();
        if total - existing.map_or(0, |i| i.source.len()) + source.len()
            > MAX_TOTAL_IMAGE_BYTES
        {
            return Err(storage("stored source images exceed 128 MiB"));
        }
        existing.map_or(Ok(ImageGeneration::make(1)), |i| {
            i.generation
                .next()
                .map_err(|_| storage("image generation exhausted"))
        })?
    };
    publish_file(
        &root.join("images").join(format!("{uid}.source")),
        source.as_slice(),
    )?;
    let image = StoredImage {
        crc: Crc32::make(crc32fast::hash(source.as_slice())),
        source,
        prepared,
        generation,
    };
    cache
        .write()
        .map_err(|_| lock_error())?
        .images
        .insert(uid, image.clone());
    Ok((image, true))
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
) -> Result<(), RpcError> {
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
