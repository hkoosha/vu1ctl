use std::collections::{
    BTreeMap,
    VecDeque,
};
use std::sync::mpsc::{
    self,
    Receiver,
    SyncSender,
    TrySendError,
};
use std::sync::{
    Arc,
    Condvar,
    Mutex,
    MutexGuard,
};
use std::thread::{
    self,
    JoinHandle,
};
use std::time::{
    Duration,
    Instant,
};

use serde::{
    Deserialize,
    Serialize,
};

use crate::serial::backlight::{
    self,
    Channel,
    ColorChannel,
    IdentifyColor,
    Rgb,
};
use crate::serial::device::{
    self,
    DialIndex,
    DialUid,
    Metadata,
    MetadataFields,
};
use crate::serial::easing::{
    self,
    Behavior,
    EasingConfig,
    EasingStep,
    EasingTarget,
    period_millis_serde,
};
use crate::serial::image::PreparedImage;
use crate::serial::needle::{
    self,
    CalibrationValue,
    Percent,
    RawDialValue,
    percent,
};
use crate::serial::os::SerialPorts;
use crate::serial::protocol::HubCommand as Hub;
use crate::serial::transport::{
    SerialPortPath,
    Transactions,
    Transport,
};
use crate::serial::{
    Error,
    HubStatusCode,
    hub_status_code,
    protocol,
};

/// Delivery generation: issued to each admitted update, strictly increasing.
#[typekin::counter(
    domain = 1..,
    panic_at = arithmetic,
    error = DeliveryGenerationError,
    with = [serde, display],
)]
pub struct DeliveryGeneration(u64);
/// Control revision of a dial: bumped whenever its control binding is
/// invalidated; starts at 1.
#[typekin::counter(
    domain = 1..,
    panic_at = arithmetic,
    error = ControlRevisionError,
    with = [serde, display],
)]
pub struct ControlRevision(u64);
/// `checked_next` found no revision left.
fn revision_exhausted() -> Error {
    Error::DeliveryFailure("revision space exhausted".into())
}
/// Why a dial's control revision last changed.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevisionReason {
    Refreshed,
    DialDisappeared,
    ConfigChanged,
    Provisioned,
    Reset,
    PowerChanged,
    HubDisconnected,
    Shutdown,
}
impl RevisionReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Refreshed => "refreshed",
            Self::DialDisappeared => "dial_disappeared",
            Self::ConfigChanged => "config_changed",
            Self::Provisioned => "provisioned",
            Self::Reset => "reset",
            Self::PowerChanged => "power_changed",
            Self::HubDisconnected => "hub_disconnected",
            Self::Shutdown => "shutdown",
        }
    }
}
impl std::fmt::Display for RevisionReason {
    fn fmt(
        &self,
        f: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Bounded command queue size; also the command channel capacity.
#[typekin::limit(
    domain = 1..=65_536,
    error = QueueCapacityError,
    friend = _(SerialCapacity) -> Within,
    with = serde,
)]
pub struct QueueCapacity(usize);
/// The daemon's `serial_capacity`: a `QueueCapacity` the configuration may
/// choose, proven to lie within it.
#[typekin::limit(domain = 1..=1024, error = SerialCapacityError, with = serde)]
pub struct SerialCapacity(usize);
/// Number of finished delivery results kept for lookup.
#[typekin::limit(
    domain = 1..=1_000_000,
    error = RetainedResultsError,
    friend = _(DeliveryRetention) -> Within,
)]
pub struct RetainedResults(usize);
/// The daemon's `delivery_result_capacity`: a `RetainedResults` the
/// configuration may choose, proven to lie within it.
#[typekin::limit(
    domain = 1..=65_536,
    error = DeliveryRetentionError,
    with = serde,
)]
pub struct DeliveryRetention(usize);
/// Number of dial records kept, online and offline.
#[typekin::limit(domain = 100..=10_000)]
pub struct RetainedDevices(usize);
/// Consecutive failures after which a slot counts as unresponsive.
#[typekin::limit(domain = 1..=32)]
pub struct MaxFailures(u32);
/// Largest reply payload accepted, in bytes.
#[typekin::limit(domain = 100..=65_535)]
pub struct ReplyPayloadLimit(usize);
/// Most bytes drained or received in one transaction.
#[typekin::limit(domain = 1..=16_777_216)]
pub struct DrainLimit(usize);
/// Consecutive delivery failures of one slot.
#[typekin::counter(friend = _(MaxFailures) -> [Within, Rel], with = [serde, display])]
pub struct FailureCount(u32);
const NO_FAILURES: FailureCount = FailureCount::FIRST;
/// Dial receive-buffer size, in bytes.
#[typekin::limit(with = [serde, display])]
pub struct RxBufferBytes(u32);
/// Smallest dial RX buffer holding one image chunk plus its three-byte
/// command header.
const MIN_IMAGE_RX_BUFFER: RxBufferBytes =
    RxBufferBytes::make(protocol::IMAGE_CHUNK as u32 + 3);
/// Which scan last saw a dial.
#[typekin::counter]
struct ScanSequence(u64);
/// Hub status 3 (GAUGE_STATUS_TIMEOUT in the legacy status table): the
/// command's outcome is unknown.
const HUB_STATUS_TIMEOUT: HubStatusCode = hub_status_code!(3);

#[derive(Clone, Debug)]
pub struct ControllerConfig {
    pub update_interval: Duration,
    /// Reply window for percent and backlight writes, which the hub ACKs promptly.
    pub reply_timeout: Duration,
    /// Reply window for every other command: dial-forwarded queries, display
    /// stages, calibration, easing and bus operations (the legacy server allowed 5 s).
    pub command_reply_timeout: Duration,
    /// Upper bound of every command except provisioning. A provision runs up
    /// to ten rounds and can need longer, so only its caller's timeout bounds it.
    pub operation_timeout: Duration,
    pub write_timeout: Duration,
    pub capacity: QueueCapacity,
    pub retained_results: RetainedResults,
    pub retained_devices: RetainedDevices,
    pub retry_initial: Duration,
    pub retry_max: Duration,
    pub max_failures: MaxFailures,
    pub resync_timeout: Duration,
    pub resync_quiet: Duration,
    pub max_reply_bytes: ReplyPayloadLimit,
    pub max_drain_bytes: DrainLimit,
    pub image_chunk_interval: Duration,
    /// Pause after each provisioning round, before the rescan that looks for the
    /// dials it addressed.
    pub provision_interval: Duration,
}
impl Default for ControllerConfig {
    fn default() -> Self {
        Self {
            update_interval: Duration::from_millis(200),
            reply_timeout: Duration::from_millis(500),
            command_reply_timeout: Duration::from_secs(5),
            operation_timeout: Duration::from_secs(10),
            write_timeout: Duration::from_secs(1),
            capacity: queue_capacity!(64),
            retained_results: retained_results!(1024),
            retained_devices: retained_devices!(200),
            retry_initial: Duration::from_secs(1),
            retry_max: Duration::from_secs(30),
            max_failures: max_failures!(5),
            resync_timeout: Duration::from_millis(500),
            resync_quiet: Duration::from_millis(50),
            max_reply_bytes: reply_payload_limit!(5000),
            max_drain_bytes: drain_limit!(20000),
            image_chunk_interval: Duration::from_millis(200),
            provision_interval: Duration::from_millis(200),
        }
    }
}
impl ControllerConfig {
    pub fn validate(&self) -> Result<(), Error> {
        if self.max_drain_bytes < self.max_reply_bytes.raw() * 2 + 10
            || self.reply_timeout.is_zero()
            || self.command_reply_timeout.is_zero()
            || self.write_timeout.is_zero()
            || self.operation_timeout.is_zero()
            || self.retry_initial.is_zero()
            || self.retry_max < self.retry_initial
            || self.resync_quiet.is_zero()
            || self.resync_timeout < self.resync_quiet
        {
            return Err(Error::InvalidInput(
                "invalid bounded serial controller configuration".into(),
            ));
        }
        for duration in [
            self.update_interval,
            self.reply_timeout,
            self.command_reply_timeout,
            self.operation_timeout,
            self.write_timeout,
            self.retry_initial,
            self.retry_max,
            self.resync_timeout,
            self.image_chunk_interval,
            self.provision_interval,
        ] {
            if duration > Duration::from_secs(86400) {
                return Err(Error::InvalidInput(
                    "serial durations must not exceed one day".into(),
                ));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Update {
    Value(Percent),
    Backlight(Rgb),
    Channel {
        channel: Channel,
        value: ColorChannel,
    },
    Image(PreparedImage),
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStatus {
    Accepted,
    Delivered,
    Superseded,
    Failed,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Delivery {
    pub generation: DeliveryGeneration,
    pub status: DeliveryStatus,
    pub error: Option<Error>,
}
impl Delivery {
    pub fn terminal(&self) -> bool {
        self.status != DeliveryStatus::Accepted
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ControllerHealth {
    pub connected: bool,
    pub powered: bool,
    pub stopping: bool,
    pub online_dials: usize,
    pub pending_values: usize,
    pub pending_backlights: usize,
    pub pending_images: usize,
    pub command_capacity: QueueCapacity,
    pub queued_commands: usize,
    pub last_error: Option<Error>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DialSnapshot {
    pub uid: DialUid,
    pub index: DialIndex,
    pub metadata: Option<Metadata>,
    pub easing: Option<EasingConfig>,
    pub revision: ControlRevision,
    pub metadata_fields: MetadataFields,
    pub rx_buffer_bytes: Option<RxBufferBytes>,
    pub desired_value: Option<Percent>,
    pub confirmed_value: Option<Percent>,
    pub desired_backlight: Option<Rgb>,
    pub confirmed_backlight: Option<Rgb>,
    pub value_delivery: Option<Delivery>,
    pub backlight_delivery: Option<Delivery>,
    pub image_delivery: Option<Delivery>,
    pub desired_image_generation: Option<DeliveryGeneration>,
    pub confirmed_image_generation: Option<DeliveryGeneration>,
    pub confirmed_value_generation: Option<DeliveryGeneration>,
    pub confirmed_backlight_generation: Option<DeliveryGeneration>,
    pub value_pending: bool,
    pub backlight_pending: bool,
    pub image_pending: bool,
    pub value_failures: FailureCount,
    pub backlight_failures: FailureCount,
    pub image_failures: FailureCount,
    pub value_unresponsive: bool,
    pub backlight_unresponsive: bool,
    pub image_unresponsive: bool,
    pub value_last_error: Option<Error>,
    pub backlight_last_error: Option<Error>,
    pub image_last_error: Option<Error>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Command {
    Scan,
    Provision,
    Reset,
    Power {
        on: bool,
    },
    I2cScan,
    Reload {
        uid: DialUid,
    },
    Raw {
        uid: DialUid,
        value: RawDialValue,
    },
    Calibrate {
        uid: DialUid,
        value: CalibrationValue,
        half: bool,
    },
    EasingGet {
        uid: DialUid,
    },
    EasingSet {
        uid: DialUid,
        target: EasingTarget,
        step: Option<EasingStep>,
        #[serde(default, with = "period_millis_serde::option")]
        period: Option<Duration>,
    },
    Behavior {
        uid: DialUid,
        preset: Behavior,
    },
    Identify {
        uid: DialUid,
        color: IdentifyColor,
    },
    Reapply {
        uid: DialUid,
    },
    RxBuffer {
        uid: DialUid,
    },
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum CommandResult {
    Done,
    Dials(Vec<DialSnapshot>),
    Dial(Box<DialSnapshot>),
    Easing(EasingConfig),
    Bytes(Vec<u8>),
    Number(RxBufferBytes),
}

struct Slot<T> {
    desired: Option<T>,
    confirmed: Option<T>,
    generation: Option<DeliveryGeneration>,
    confirmed_generation: Option<DeliveryGeneration>,
    delivery: Option<Delivery>,
    pending: bool,
    failures: FailureCount,
    next_retry: Instant,
    inflight: Option<DeliveryGeneration>,
    bound_revision: Option<ControlRevision>,
    last_error: Option<Error>,
}
impl<T> Slot<T> {
    fn new() -> Self {
        Self {
            desired: None,
            confirmed: None,
            generation: None,
            confirmed_generation: None,
            delivery: None,
            pending: false,
            failures: NO_FAILURES,
            next_retry: Instant::now(),
            inflight: None,
            bound_revision: None,
            last_error: None,
        }
    }
}
struct Dial {
    index: Option<DialIndex>,
    easing: Option<EasingConfig>,
    revision: ControlRevision,
    metadata_fields: MetadataFields,
    rx_buffer_bytes: Option<RxBufferBytes>,
    revision_reason: RevisionReason,
    value: Slot<Percent>,
    backlight: Slot<Rgb>,
    image: Slot<PreparedImage>,
    last_seen: ScanSequence,
}
impl Dial {
    fn new(
        index: DialIndex,
        seen: ScanSequence,
    ) -> Self {
        Self {
            index: Some(index),
            metadata_fields: MetadataFields::default(),
            rx_buffer_bytes: None,
            revision_reason: RevisionReason::Refreshed,
            easing: None,
            revision: ControlRevision::FIRST,
            value: Slot::new(),
            backlight: Slot::new(),
            image: Slot::new(),
            last_seen: seen,
        }
    }
    fn snapshot(
        &self,
        uid: DialUid,
        max_failures: MaxFailures,
    ) -> Option<DialSnapshot> {
        Some(DialSnapshot {
            uid,
            index: self.index?,
            metadata: self.metadata_fields.complete(),
            easing: self.easing,
            revision: self.revision,
            metadata_fields: self.metadata_fields.clone(),
            rx_buffer_bytes: self.rx_buffer_bytes,
            desired_value: self.value.desired,
            confirmed_value: self.value.confirmed,
            desired_backlight: self.backlight.desired,
            confirmed_backlight: self.backlight.confirmed,
            value_delivery: self.value.delivery.clone(),
            backlight_delivery: self.backlight.delivery.clone(),
            image_delivery: self.image.delivery.clone(),
            desired_image_generation: self.image.generation,
            confirmed_image_generation: self.image.confirmed_generation,
            confirmed_value_generation: self.value.confirmed_generation,
            confirmed_backlight_generation: self.backlight.confirmed_generation,
            value_last_error: self.value.last_error.clone(),
            backlight_last_error: self.backlight.last_error.clone(),
            image_last_error: self.image.last_error.clone(),
            value_pending: self.value.pending,
            backlight_pending: self.backlight.pending,
            image_pending: self.image.pending,
            value_failures: self.value.failures,
            backlight_failures: self.backlight.failures,
            image_failures: self.image.failures,
            value_unresponsive: self.value.failures >= max_failures,
            backlight_unresponsive: self.backlight.failures >= max_failures,
            image_unresponsive: self.image.failures >= max_failures,
        })
    }
}
struct State {
    dials: BTreeMap<DialUid, Dial>,
    /// Last issued generation; `None` until the first admission.
    generation: Option<DeliveryGeneration>,
    scan: ScanSequence,
    results: BTreeMap<DeliveryGeneration, Delivery>,
    terminal: VecDeque<DeliveryGeneration>,
    stopping: Option<(bool, Instant)>,
    stopped: bool,
    shutdown_error: Option<Error>,
    powered: bool,
    connection_error: Option<Error>,
    last_hub_error: Option<Error>,
}
impl State {
    fn next_generation(&mut self) -> Result<DeliveryGeneration, Error> {
        let next = self
            .generation
            .map_or(Ok(DeliveryGeneration::FIRST), DeliveryGeneration::next)
            .map_err(|_| {
                Error::DeliveryFailure("generation space exhausted".into())
            })?;
        self.generation = Some(next);
        Ok(next)
    }
    fn record(
        &mut self,
        delivery: Delivery,
        cap: RetainedResults,
    ) {
        if self
            .results
            .get(&delivery.generation)
            .is_some_and(Delivery::terminal)
        {
            return;
        }
        if delivery.terminal() {
            self.terminal.push_back(delivery.generation);
        }
        self.results.insert(delivery.generation, delivery);
        while self.terminal.len() > cap {
            if let Some(old) = self.terminal.pop_front() {
                self.results.remove(&old);
            }
        }
    }
    fn lookup(
        &self,
        uid: DialUid,
    ) -> Result<&Dial, Error> {
        let dial = self.dials.get(&uid).ok_or(Error::UnknownDevice(uid))?;
        if dial.index.is_none() {
            return Err(Error::OfflineDevice(uid));
        }
        Ok(dial)
    }
}
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    config: ControllerConfig,
    queued_commands: std::sync::atomic::AtomicUsize,
}
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
struct Request {
    command: Command,
    deadline: Instant,
    reply: SyncSender<Result<CommandResult, Error>>,
}
enum Message {
    Execute(Request),
    Wake,
}
struct Inner {
    shared: Arc<Shared>,
    sender: SyncSender<Message>,
    worker: Mutex<Option<JoinHandle<()>>>,
}
impl Drop for Inner {
    fn drop(&mut self) {
        {
            let mut state = lock(&self.shared.state);
            if !state.stopped && state.stopping.is_none() {
                state.stopping = Some((
                    false,
                    Instant::now() + self.shared.config.operation_timeout,
                ));
            }
        }
        let _ = self.sender.try_send(Message::Wake);
        if let Some(worker) = lock(&self.worker).take() {
            let _ = worker.join();
        }
    }
}
#[derive(Clone)]
pub struct Controller {
    inner: Arc<Inner>,
}
impl Controller {
    pub fn open(
        port: &SerialPortPath,
        config: ControllerConfig,
    ) -> Result<Self, Error> {
        config.validate()?;
        Self::with_transport(crate::serial::os::host().open(port)?, config)
    }
    /// Initializes with read-only device-map and UID queries; never rescans,
    /// changes easing, zeroes needles, or writes backlights at startup.
    pub fn with_transport<T: Transport + 'static>(
        transport: T,
        config: ControllerConfig,
    ) -> Result<Self, Error> {
        config.validate()?;
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                dials: BTreeMap::new(),
                generation: None,
                scan: ScanSequence::FIRST,
                results: BTreeMap::new(),
                terminal: VecDeque::new(),
                stopping: None,
                stopped: false,
                shutdown_error: None,
                powered: true,
                connection_error: None,
                last_hub_error: None,
            }),
            changed: Condvar::new(),
            config,
            queued_commands: std::sync::atomic::AtomicUsize::new(0),
        });
        let (sender, receiver) =
            mpsc::sync_channel(shared.config.capacity.raw());
        let (started_tx, started_rx) = mpsc::sync_channel(1);
        let owner = shared.clone();
        let worker = thread::Builder::new()
            .name("vu1-serial".into())
            .spawn(move || {
                owner_loop(Box::new(transport), owner, receiver, started_tx)
            })
            .map_err(|e| Error::PortUnavailable(e.to_string()))?;
        match started_rx.recv_timeout(
            shared.config.operation_timeout + shared.config.resync_timeout,
        ) {
            Ok(Ok(())) => Ok(Self {
                inner: Arc::new(Inner {
                    shared,
                    sender,
                    worker: Mutex::new(Some(worker)),
                }),
            }),
            Ok(Err(error)) => {
                let _ = worker.join();
                Err(error)
            }
            Err(_) => {
                {
                    lock(&shared.state).stopping =
                        Some((false, Instant::now()));
                }
                let _ = sender.try_send(Message::Wake);
                let _ = worker.join();
                Err(Error::DeadlineExceeded)
            }
        }
    }
    pub fn snapshot(&self) -> Vec<DialSnapshot> {
        let state = lock(&self.inner.shared.state);
        state
            .dials
            .iter()
            .filter_map(|(&uid, dial)| {
                dial.snapshot(uid, self.inner.shared.config.max_failures)
            })
            .collect()
    }
    pub fn health(&self) -> ControllerHealth {
        let shared = &self.inner.shared;
        let state = lock(&shared.state);
        let mut health = ControllerHealth {
            connected: state.connection_error.is_none() && !state.stopped,
            powered: state.powered,
            stopping: state.stopping.is_some() || state.stopped,
            online_dials: 0,
            pending_values: 0,
            pending_backlights: 0,
            pending_images: 0,
            command_capacity: shared.config.capacity,
            queued_commands: shared
                .queued_commands
                .load(std::sync::atomic::Ordering::Relaxed),
            last_error: state.last_hub_error.clone(),
        };
        for dial in state.dials.values().filter(|dial| dial.index.is_some()) {
            health.online_dials += 1;
            health.pending_values += usize::from(dial.value.pending);
            health.pending_backlights += usize::from(dial.backlight.pending);
            health.pending_images += usize::from(dial.image.pending);
        }
        health
    }
    pub fn revision(
        &self,
        uid: DialUid,
    ) -> Result<ControlRevision, Error> {
        let state = lock(&self.inner.shared.state);
        if state.stopping.is_some() || state.stopped {
            return Err(Error::Shutdown);
        }
        if let Some(error) = &state.connection_error {
            return Err(error.clone());
        }
        Ok(state.lookup(uid)?.revision)
    }
    pub fn revision_reason(
        &self,
        uid: DialUid,
        captured: ControlRevision,
    ) -> Result<Option<RevisionReason>, Error> {
        let state = lock(&self.inner.shared.state);
        if state.stopping.is_some() || state.stopped {
            return Ok(Some(RevisionReason::Shutdown));
        }
        if state.connection_error.is_some() {
            return Ok(Some(RevisionReason::HubDisconnected));
        }
        let dial = state.dials.get(&uid).ok_or(Error::UnknownDevice(uid))?;
        Ok(if dial.revision == captured {
            None
        }
        else {
            Some(dial.revision_reason)
        })
    }
    /// Runs `command` on the serial owner and waits for its result.
    pub fn execute(
        &self,
        command: Command,
        timeout: Duration,
    ) -> Result<CommandResult, Error> {
        let (receiver, deadline) = self.submit(command, timeout)?;
        receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => Error::DeadlineExceeded,
                mpsc::RecvTimeoutError::Disconnected => Error::Shutdown,
            })?
    }
    /// `execute` that stops waiting once `stop` is set, with
    /// `Error::Interrupted`. The command itself goes on until the controller
    /// shuts down, which ends a provisioning before its next hub command.
    pub fn execute_until(
        &self,
        command: Command,
        timeout: Duration,
        stop: &std::sync::atomic::AtomicBool,
    ) -> Result<CommandResult, Error> {
        if stop.load(std::sync::atomic::Ordering::Acquire) {
            return Err(Error::Interrupted);
        }
        let (receiver, deadline) = self.submit(command, timeout)?;
        loop {
            if stop.load(std::sync::atomic::Ordering::Acquire) {
                return Err(Error::Interrupted);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(Error::DeadlineExceeded);
            }
            match receiver.recv_timeout(remaining.min(STOP_POLL)) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(Error::Shutdown);
                }
            }
        }
    }
    /// Queues `command` for the serial owner, which replies on the returned
    /// receiver by the returned deadline.
    fn submit(
        &self,
        command: Command,
        timeout: Duration,
    ) -> Result<(Receiver<Result<CommandResult, Error>>, Instant), Error> {
        if timeout.is_zero() {
            return Err(Error::DeadlineExceeded);
        }
        let deadline =
            Instant::now().checked_add(timeout).ok_or_else(|| {
                Error::InvalidInput(
                    "timeout exceeds monotonic clock range".into(),
                )
            })?;
        let (reply, receiver) = mpsc::sync_channel(1);
        let shared = &self.inner.shared;
        let state = lock(&shared.state);
        if state.stopping.is_some() || state.stopped {
            return Err(Error::Shutdown);
        }
        shared
            .queued_commands
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match self.inner.sender.try_send(Message::Execute(Request {
            command,
            deadline,
            reply,
        })) {
            Ok(()) => Ok((receiver, deadline)),
            Err(error) => {
                shared
                    .queued_commands
                    .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                Err(match error {
                    TrySendError::Full(_) => Error::Overloaded,
                    TrySendError::Disconnected(_) => Error::Shutdown,
                })
            }
        }
    }
    pub fn admit(
        &self,
        uid: DialUid,
        update: Update,
        revision: Option<ControlRevision>,
    ) -> Result<DeliveryGeneration, Error> {
        let shared = &self.inner.shared;
        let generation = {
            let mut state = lock(&shared.state);
            admit_locked(&mut state, uid, update, revision, &shared.config)?
        };
        // A full wake channel already guarantees the owner will wake. Updates
        // themselves live in three coalescing slots, not in this bounded queue.
        let _ = self.inner.sender.try_send(Message::Wake);
        shared.changed.notify_all();
        Ok(generation)
    }
    pub fn delivery(
        &self,
        generation: DeliveryGeneration,
    ) -> Result<Delivery, Error> {
        lock(&self.inner.shared.state)
            .results
            .get(&generation)
            .cloned()
            .ok_or_else(|| {
                Error::InvalidInput(
                    "unknown or expired delivery generation".into(),
                )
            })
    }
    pub fn wait(
        &self,
        generation: DeliveryGeneration,
        timeout: Duration,
    ) -> Result<Delivery, Error> {
        let deadline =
            Instant::now().checked_add(timeout).ok_or_else(|| {
                Error::InvalidInput(
                    "timeout exceeds monotonic clock range".into(),
                )
            })?;
        let shared = &self.inner.shared;
        let mut state = lock(&shared.state);
        loop {
            let delivery =
                state.results.get(&generation).cloned().ok_or_else(|| {
                    Error::InvalidInput(
                        "unknown or expired delivery generation".into(),
                    )
                })?;
            if delivery.terminal() {
                return Ok(delivery);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(Error::DeadlineExceeded);
            }
            state = shared
                .changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }
    pub fn shutdown(
        &self,
        zero: bool,
        timeout: Duration,
    ) -> Result<(), Error> {
        let deadline =
            Instant::now().checked_add(timeout).ok_or_else(|| {
                Error::InvalidInput(
                    "timeout exceeds monotonic clock range".into(),
                )
            })?;
        let shared = &self.inner.shared;
        {
            let mut state = lock(&shared.state);
            if state.stopping.is_none() && !state.stopped {
                state.stopping = Some((zero, deadline));
            }
        }
        let _ = self.inner.sender.try_send(Message::Wake);
        let result = {
            let mut state = lock(&shared.state);
            loop {
                if state.stopped {
                    break state.shutdown_error.clone().map_or(Ok(()), Err);
                }
                let remaining =
                    deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(Error::DeadlineExceeded);
                }
                state = shared
                    .changed
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
            }
        };
        if let Some(worker) = lock(&self.inner.worker).take() {
            worker.join().map_err(|_| {
                Error::DeliveryFailure("serial owner panicked".into())
            })?;
        }
        result
    }
}

fn install<T: Clone + PartialEq>(
    slot: &mut Slot<T>,
    desired: T,
    generation: DeliveryGeneration,
    revision: Option<ControlRevision>,
    now: Instant,
    interval: Duration,
) -> [Option<Delivery>; 2] {
    let superseded = slot
        .delivery
        .as_ref()
        .filter(|old| {
            old.status == DeliveryStatus::Accepted
                && slot.inflight != Some(old.generation)
        })
        .map(|old| Delivery {
            generation: old.generation,
            status: DeliveryStatus::Superseded,
            error: None,
        });
    let already_confirmed = slot.confirmed.as_ref() == Some(&desired)
        && slot.inflight.is_none()
        && !slot.pending;
    // A value admitted while an earlier one still waits takes its place in
    // that window rather than restarting it: a stream of values closer than
    // `interval` must still be written.
    let waiting = slot.pending && slot.failures == NO_FAILURES;
    slot.desired = Some(desired);
    slot.generation = Some(generation);
    slot.bound_revision = revision;
    slot.failures = NO_FAILURES;
    slot.last_error = None;
    if !waiting {
        slot.next_retry = now + interval;
    }
    slot.pending = !already_confirmed;
    let delivery = Delivery {
        generation,
        status: if already_confirmed {
            DeliveryStatus::Delivered
        }
        else {
            DeliveryStatus::Accepted
        },
        error: None,
    };
    if already_confirmed {
        slot.confirmed_generation = Some(generation);
    }
    slot.delivery = Some(delivery.clone());
    [
        superseded,
        Some(delivery),
    ]
}
fn admit_locked(
    state: &mut State,
    uid: DialUid,
    update: Update,
    revision: Option<ControlRevision>,
    config: &ControllerConfig,
) -> Result<DeliveryGeneration, Error> {
    if state.stopping.is_some() || state.stopped {
        return Err(Error::Shutdown);
    }
    if let Some(error) = &state.connection_error {
        return Err(error.clone());
    }
    let dial = state.lookup(uid)?;
    if revision.is_some_and(|revision| revision != dial.revision) {
        return Err(Error::DeliveryFailure("stale control revision".into()));
    }
    let generation = state.next_generation()?;
    let dial = state.dials.get_mut(&uid).expect("validated UID");
    let changes = match update {
        Update::Value(value) => install(
            &mut dial.value,
            value,
            generation,
            revision,
            Instant::now(),
            config.update_interval,
        ),
        Update::Backlight(value) => install(
            &mut dial.backlight,
            value,
            generation,
            revision,
            Instant::now(),
            config.update_interval,
        ),
        Update::Channel { channel, value } => {
            let desired = dial
                .backlight
                .desired
                .or(dial.backlight.confirmed)
                .unwrap_or_default()
                .with_channel(channel, value);
            install(
                &mut dial.backlight,
                desired,
                generation,
                revision,
                Instant::now(),
                config.update_interval,
            )
        }
        Update::Image(image) => install(
            &mut dial.image,
            image,
            generation,
            revision,
            Instant::now(),
            config.update_interval,
        ),
    };
    for delivery in changes.into_iter().flatten() {
        state.record(delivery, config.retained_results);
    }
    Ok(generation)
}

#[derive(Clone)]
struct Work {
    uid: DialUid,
    index: DialIndex,
    generation: DeliveryGeneration,
    revision: ControlRevision,
    update: Update,
}
fn select<T: Clone>(
    slot: &mut Slot<T>,
    now: Instant,
    max_failures: MaxFailures,
) -> Option<(DeliveryGeneration, T)> {
    if !slot.pending
        || slot.failures >= max_failures
        || slot.next_retry > now
        || slot.inflight.is_some()
    {
        return None;
    }
    let generation = slot.generation?;
    let value = slot.desired.clone()?;
    slot.inflight = Some(generation);
    Some((generation, value))
}
fn next_work(
    shared: &Shared,
    cursor: &mut Option<(DialUid, u8)>,
) -> Option<Work> {
    let mut state = lock(&shared.state);
    if state.stopping.is_some() || state.connection_error.is_some() {
        return None;
    }
    if !state.powered {
        return None;
    }
    let now = Instant::now();
    let mut first = None;
    let mut after = None;
    for (&uid, dial) in &state.dials {
        if dial.index.is_none() {
            continue;
        }
        for (field, pending, failures, next, inflight) in [
            (
                0,
                dial.value.pending,
                dial.value.failures,
                dial.value.next_retry,
                dial.value.inflight,
            ),
            (
                1,
                dial.backlight.pending,
                dial.backlight.failures,
                dial.backlight.next_retry,
                dial.backlight.inflight,
            ),
            (
                2,
                dial.image.pending,
                dial.image.failures,
                dial.image.next_retry,
                dial.image.inflight,
            ),
        ] {
            if !pending
                || failures >= shared.config.max_failures
                || next > now
                || inflight.is_some()
            {
                continue;
            }
            let key = (uid, field);
            if first.is_none() {
                first = Some(key);
            }
            if after.is_none() && cursor.is_none_or(|last| key > last) {
                after = Some(key);
            }
        }
    }
    let key = after.or(first)?;
    *cursor = Some(key);
    let dial = state.dials.get_mut(&key.0)?;
    let (generation, update) = match key.1 {
        0 => {
            let (g, v) =
                select(&mut dial.value, now, shared.config.max_failures)?;
            (g, Update::Value(v))
        }
        1 => {
            let (g, v) =
                select(&mut dial.backlight, now, shared.config.max_failures)?;
            (g, Update::Backlight(v))
        }
        _ => {
            let (g, v) =
                select(&mut dial.image, now, shared.config.max_failures)?;
            (g, Update::Image(v))
        }
    };
    Some(Work {
        uid: key.0,
        index: dial.index?,
        generation,
        revision: dial.revision,
        update,
    })
}
fn retryable(error: &Error) -> bool {
    match error {
        Error::DeadlineExceeded
        | Error::MalformedReply(_)
        | Error::HubStatus(_) => true,
        Error::Stage { source, .. } => retryable(source),
        _ => false,
    }
}
fn finish_slot<T: Clone + PartialEq>(
    slot: &mut Slot<T>,
    generation: DeliveryGeneration,
    value: &T,
    result: &Result<(), Error>,
    config: &ControllerConfig,
) -> [Option<Delivery>; 2] {
    slot.inflight = None;
    let current = slot.generation == Some(generation);
    let mut caught_up = None;
    let delivery = match result {
        Ok(()) => {
            slot.confirmed = Some(value.clone());
            slot.confirmed_generation = Some(generation);
            // A newer value waiting meanwhile goes out one interval after this one.
            slot.next_retry = Instant::now() + config.update_interval;
            // The same value admitted again while this write was in flight is
            // now on the device too: it is delivered, not written twice.
            let latest = slot
                .generation
                .filter(|_| !current && slot.desired.as_ref() == Some(value));
            if current || latest.is_some() {
                slot.pending = false;
                slot.failures = NO_FAILURES;
                slot.last_error = None;
            }
            if let Some(latest) = latest {
                slot.confirmed_generation = Some(latest);
                let delivery = Delivery {
                    generation: latest,
                    status: DeliveryStatus::Delivered,
                    error: None,
                };
                slot.delivery = Some(delivery.clone());
                caught_up = Some(delivery);
            }
            Delivery {
                generation,
                status: DeliveryStatus::Delivered,
                error: None,
            }
        }
        Err(error) => {
            if current {
                slot.pending = true;
                slot.failures = slot.failures.next();
                slot.last_error = Some(error.clone());
                if !retryable(error) {
                    slot.failures = FailureCount::of(config.max_failures);
                }
                let exponent = slot.failures.raw().saturating_sub(1).min(31);
                slot.next_retry = Instant::now()
                    + config
                        .retry_initial
                        .saturating_mul(1u32 << exponent)
                        .min(config.retry_max);
            }
            let retries_remain = current
                && retryable(error)
                && slot.failures < config.max_failures;
            Delivery {
                generation,
                status: if retries_remain {
                    DeliveryStatus::Accepted
                }
                else {
                    DeliveryStatus::Failed
                },
                error: Some(error.clone()),
            }
        }
    };
    if current {
        slot.delivery = Some(delivery.clone());
    }
    [
        Some(delivery),
        caught_up,
    ]
}
fn finish(
    shared: &Shared,
    work: &Work,
    result: Result<(), Error>,
) {
    let mut state = lock(&shared.state);
    let changes = if let Some(dial) = state.dials.get_mut(&work.uid) {
        match &work.update {
            Update::Value(value) => finish_slot(
                &mut dial.value,
                work.generation,
                value,
                &result,
                &shared.config,
            ),
            Update::Backlight(value) => finish_slot(
                &mut dial.backlight,
                work.generation,
                value,
                &result,
                &shared.config,
            ),
            Update::Image(value) => finish_slot(
                &mut dial.image,
                work.generation,
                value,
                &result,
                &shared.config,
            ),
            Update::Channel { .. } => {
                unreachable!("channels merge during admission")
            }
        }
    }
    else {
        [
            Some(Delivery {
                generation: work.generation,
                status: DeliveryStatus::Failed,
                error: Some(Error::OfflineDevice(work.uid)),
            }),
            None,
        ]
    };
    for delivery in changes.into_iter().flatten() {
        state.record(delivery, shared.config.retained_results);
    }
    state.last_hub_error = result.as_ref().err().cloned();
    if let Err(error) = &result {
        mark_disconnected_locked(&mut state, &shared.config, error);
    }
    drop(state);
    shared.changed.notify_all();
}
fn work_valid(
    shared: &Shared,
    work: &Work,
) -> Result<(), Error> {
    let state = lock(&shared.state);
    if state.stopping.is_some() {
        return Err(Error::Shutdown);
    }
    if let Some(error) = &state.connection_error {
        return Err(error.clone());
    }
    let dial = state.lookup(work.uid)?;
    if dial.revision != work.revision || dial.index != Some(work.index) {
        return Err(Error::DeliveryFailure(
            "stale control revision or device mapping".into(),
        ));
    }
    Ok(())
}
fn send_work(
    tx: &mut Transactions,
    shared: &Shared,
    work: &Work,
    deadline: Instant,
) -> Result<(), Error> {
    work_valid(shared, work)?;
    match &work.update {
        Update::Value(value) => {
            needle::write_percent(tx, work.index, *value, deadline)
        }
        Update::Backlight(color) => {
            backlight::write(tx, work.index, *color, deadline)
        }
        Update::Image(image) => {
            display(tx, shared, work.index, image, deadline)
        }
        Update::Channel { .. } => {
            unreachable!("channels merge during admission")
        }
    }
}
fn stage<T>(
    name: impl Into<String>,
    completed: &mut Vec<String>,
    operation: Result<T, Error>,
) -> Result<T, Error> {
    let name = name.into();
    match operation {
        Ok(value) => {
            completed.push(name);
            Ok(value)
        }
        Err(source) => Err(Error::Stage {
            stage: name,
            completed: completed.clone(),
            source: Box::new(source),
        }),
    }
}
fn display(
    tx: &mut Transactions,
    shared: &Shared,
    index: DialIndex,
    image: &PreparedImage,
    deadline: Instant,
) -> Result<(), Error> {
    let mut completed = Vec::new();
    let capacity = lock(&shared.state)
        .dials
        .values()
        .find(|dial| dial.index == Some(index))
        .and_then(|dial| dial.rx_buffer_bytes);
    if capacity.is_some_and(|bytes| bytes < MIN_IMAGE_RX_BUFFER) {
        return Err(Error::InvalidInput("dial RX buffer cannot hold the supported 1000-byte image chunk plus command header".into()));
    }
    stage(
        "clear",
        &mut completed,
        tx.ack(
            Hub::DisplayClear,
            protocol::SINGLE,
            &[
                index.raw(),
                0,
            ],
            deadline,
        ),
    )?;
    stage(
        "origin",
        &mut completed,
        tx.ack(
            Hub::DisplayOrigin,
            protocol::SINGLE,
            &[
                index.raw(),
                0,
                0,
                0,
                0,
            ],
            deadline,
        ),
    )?;
    let mut payload = [0; protocol::IMAGE_CHUNK + 1];
    payload[0] = index.raw();
    let count = image.bytes().len().div_ceil(protocol::IMAGE_CHUNK);
    for (number, chunk) in
        image.bytes().chunks(protocol::IMAGE_CHUNK).enumerate()
    {
        payload[1..1 + chunk.len()].copy_from_slice(chunk);
        stage(
            format!("chunk_{}", number + 1),
            &mut completed,
            tx.ack(
                Hub::ImageData,
                protocol::SINGLE,
                &payload[..1 + chunk.len()],
                deadline,
            ),
        )?;
        if number + 1 < count {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining < shared.config.image_chunk_interval {
                return Err(Error::Stage {
                    stage: "chunk_spacing".into(),
                    completed,
                    source: Box::new(Error::DeadlineExceeded),
                });
            }
            thread::sleep(shared.config.image_chunk_interval);
        }
        if lock(&shared.state).stopping.is_some() {
            return Err(Error::Stage {
                stage: "transfer_interrupted".into(),
                completed,
                source: Box::new(Error::Shutdown),
            });
        }
    }
    stage(
        "show",
        &mut completed,
        tx.ack(Hub::DisplayShow, protocol::SINGLE, &[index.raw()], deadline),
    )?;
    Ok(())
}
fn publish(
    shared: &Shared,
    found: BTreeMap<DialUid, DialIndex>,
    initial: bool,
) -> Result<(), Error> {
    let mut state = lock(&shared.state);
    state.scan = state.scan.next();
    let scan = state.scan;
    let recovered = state.connection_error.take().is_some();
    let mut rearm = Vec::new();
    let mut offline = Vec::new();
    for (&uid, dial) in &mut state.dials {
        if !found.contains_key(&uid) && dial.index.take().is_some() {
            dial.revision = dial
                .revision
                .checked_next()
                .ok_or_else(revision_exhausted)?;
            dial.revision_reason = RevisionReason::DialDisappeared;
            offline.push(uid);
        }
    }
    for (uid, index) in found {
        match state.dials.get_mut(&uid) {
            Some(dial) => {
                let reappeared = dial.index.is_none();
                dial.index = Some(index);
                dial.last_seen = scan;
                // A verified UID that merely moves index remains the same live
                // control target. Only disappearance/reappearance changes revision.
                if reappeared || recovered {
                    dial.revision = dial
                        .revision
                        .checked_next()
                        .ok_or_else(revision_exhausted)?;
                    dial.revision_reason = RevisionReason::Refreshed;
                }
                if reappeared
                    || recovered
                    || dial.value.failures > NO_FAILURES
                    || dial.backlight.failures > NO_FAILURES
                    || dial.image.failures > NO_FAILURES
                {
                    rearm.push((uid, reappeared || recovered));
                }
            }
            None => {
                tracing::info!(dial = %uid, "discovered dial");
                state.dials.insert(uid, Dial::new(index, scan));
            }
        }
    }
    for uid in offline {
        fail_pending(
            &mut state,
            uid,
            Error::OfflineDevice(uid),
            &shared.config,
        );
    }
    if !initial {
        for (uid, invalidate) in rearm {
            rearm_locked(&mut state, uid, invalidate, &shared.config)?;
        }
    }
    while state.dials.len() > shared.config.retained_devices {
        let oldest = state
            .dials
            .iter()
            .filter(|(_, dial)| dial.index.is_none())
            .min_by_key(|(_, dial)| dial.last_seen)
            .map(|(&uid, _)| uid);
        if let Some(uid) = oldest {
            state.dials.remove(&uid);
        }
        else {
            break;
        }
    }
    drop(state);
    shared.changed.notify_all();
    Ok(())
}
fn invalidate_map(
    shared: &Shared,
    reason: RevisionReason,
) {
    let mut state = lock(&shared.state);
    let mut removed = Vec::new();
    for (&uid, dial) in &mut state.dials {
        if dial.index.take().is_some() {
            dial.revision = dial.revision.saturating_next();
            dial.revision_reason = reason;
            removed.push(uid);
        }
    }
    for uid in removed {
        fail_pending(
            &mut state,
            uid,
            Error::OfflineDevice(uid),
            &shared.config,
        );
    }
    drop(state);
    shared.changed.notify_all();
}
fn outcome_unknown(error: &Error) -> bool {
    match error {
        Error::DeadlineExceeded
        | Error::MalformedReply(_)
        | Error::Disconnected(_)
        | Error::HubStatus(HUB_STATUS_TIMEOUT) => true,
        Error::Stage { source, .. } => outcome_unknown(source),
        _ => false,
    }
}
fn fail_slot<T>(
    slot: &mut Slot<T>,
    error: &Error,
) -> Option<Delivery> {
    slot.pending = false;
    slot.inflight = None;
    let delivery = slot.delivery.as_mut()?;
    if delivery.status != DeliveryStatus::Accepted {
        return None;
    }
    delivery.status = DeliveryStatus::Failed;
    delivery.error = Some(error.clone());
    Some(delivery.clone())
}
fn fail_pending(
    state: &mut State,
    uid: DialUid,
    error: Error,
    config: &ControllerConfig,
) {
    let changes = if let Some(dial) = state.dials.get_mut(&uid) {
        [
            fail_slot(&mut dial.value, &error),
            fail_slot(&mut dial.backlight, &error),
            fail_slot(&mut dial.image, &error),
        ]
    }
    else {
        return;
    };
    for delivery in changes.into_iter().flatten() {
        state.record(delivery, config.retained_results);
    }
}
fn rearm_locked(
    state: &mut State,
    uid: DialUid,
    invalidate: bool,
    config: &ControllerConfig,
) -> Result<(), Error> {
    let dial = state.lookup(uid)?;
    let updates = [
        dial.value.desired.map(Update::Value),
        dial.backlight.desired.map(Update::Backlight),
        dial.image.desired.clone().map(Update::Image),
    ];
    if invalidate {
        let dial = state.dials.get_mut(&uid).expect("validated UID");
        dial.value.confirmed = None;
        dial.value.confirmed_generation = None;
        dial.backlight.confirmed = None;
        dial.backlight.confirmed_generation = None;
        dial.image.confirmed = None;
        dial.image.confirmed_generation = None;
    }
    for update in updates.into_iter().flatten() {
        // Force a fresh accepted generation even when previously ACK-confirmed.
        let dial = state.dials.get_mut(&uid).expect("validated UID");
        match &update {
            Update::Value(_) => dial.value.pending = true,
            Update::Backlight(_) => dial.backlight.pending = true,
            Update::Image(_) => dial.image.pending = true,
            Update::Channel { .. } => {}
        }
        admit_locked(state, uid, update, None, config)?;
    }
    Ok(())
}
fn invalidate_bound<T: Clone>(
    slot: &mut Slot<T>,
    revision: ControlRevision,
) -> Option<Delivery> {
    if slot.bound_revision.is_none_or(|bound| bound == revision) {
        return None;
    }
    let error = Error::DeliveryFailure("stale control revision".into());
    let delivery = fail_slot(slot, &error);
    slot.bound_revision = None;
    delivery
}
fn barrier_inner(
    shared: &Shared,
    uid: Option<DialUid>,
    reason: RevisionReason,
    preserve_desired: bool,
) -> Result<(), Error> {
    let mut state = lock(&shared.state);
    if let Some(uid) = uid {
        state.lookup(uid)?;
    }
    let mut changes = Vec::new();
    for (&key, dial) in &mut state.dials {
        if dial.index.is_none() || uid.is_some_and(|uid| uid != key) {
            continue;
        }
        dial.revision = dial
            .revision
            .checked_next()
            .ok_or_else(revision_exhausted)?;
        dial.revision_reason = reason;
        if !preserve_desired {
            changes.extend(
                [
                    invalidate_bound(&mut dial.value, dial.revision),
                    invalidate_bound(&mut dial.backlight, dial.revision),
                    invalidate_bound(&mut dial.image, dial.revision),
                ]
                .into_iter()
                .flatten(),
            );
        }
    }
    for delivery in changes {
        state.record(delivery, shared.config.retained_results);
    }
    drop(state);
    shared.changed.notify_all();
    Ok(())
}
fn barrier(
    shared: &Shared,
    uid: Option<DialUid>,
    reason: RevisionReason,
) -> Result<(), Error> {
    barrier_inner(shared, uid, reason, false)
}
fn preserving_barrier(
    shared: &Shared,
    uid: Option<DialUid>,
    reason: RevisionReason,
) -> Result<(), Error> {
    barrier_inner(shared, uid, reason, true)
}
fn index(
    shared: &Shared,
    uid: DialUid,
) -> Result<DialIndex, Error> {
    Ok(lock(&shared.state).lookup(uid)?.index.expect("online UID"))
}
fn snapshot_one(
    shared: &Shared,
    uid: DialUid,
) -> Result<DialSnapshot, Error> {
    lock(&shared.state)
        .lookup(uid)?
        .snapshot(uid, shared.config.max_failures)
        .ok_or(Error::OfflineDevice(uid))
}
fn easing_get(
    tx: &mut Transactions,
    shared: &Shared,
    uid: DialUid,
    deadline: Instant,
) -> Result<EasingConfig, Error> {
    let easing = easing::read(tx, index(shared, uid)?, deadline)?;
    let changed = lock(&shared.state)
        .lookup(uid)?
        .easing
        .is_some_and(|previous| previous != easing);
    if changed {
        barrier(shared, Some(uid), RevisionReason::ConfigChanged)?;
    }
    lock(&shared.state)
        .dials
        .get_mut(&uid)
        .expect("owner retains online UID")
        .easing = Some(easing);
    Ok(easing)
}
/// What `easing_set` changes on one target; `None` keeps the value.
struct EasingChange {
    target: EasingTarget,
    step: Option<EasingStep>,
    period_millis: Option<u32>,
}
fn easing_set(
    tx: &mut Transactions,
    shared: &Shared,
    uid: DialUid,
    change: EasingChange,
    deadline: Instant,
    completed: &mut Vec<String>,
) -> Result<(), Error> {
    let EasingChange {
        target,
        step,
        period_millis,
    } = change;
    let index = index(shared, uid)?;
    let prefix = match target {
        EasingTarget::Needle => "needle",
        EasingTarget::Backlight => "backlight",
    };
    if let Some(step) = step {
        stage(
            format!("{prefix}_step"),
            completed,
            easing::set_step(tx, index, target, step, deadline),
        )?;
        if let Some(easing) = lock(&shared.state)
            .dials
            .get_mut(&uid)
            .and_then(|dial| dial.easing.as_mut())
        {
            match target {
                EasingTarget::Needle => easing.needle_step = step,
                EasingTarget::Backlight => easing.backlight_step = step,
            }
        }
    }
    if let Some(millis) = period_millis {
        stage(
            format!("{prefix}_period"),
            completed,
            easing::set_period(tx, index, target, millis, deadline),
        )?;
        let period = Duration::from_millis(u64::from(millis));
        if let Some(easing) = lock(&shared.state)
            .dials
            .get_mut(&uid)
            .and_then(|dial| dial.easing.as_mut())
        {
            match target {
                EasingTarget::Needle => easing.needle_period = period,
                EasingTarget::Backlight => easing.backlight_period = period,
            }
        }
    }
    Ok(())
}
/// Tracing target of progress the caller waits on, such as provisioning. The
/// CLI shows it while otherwise logging only warnings.
pub const PROGRESS_LOG: &str = "vu1ctl::serial::progress";
/// How often `execute_until` checks its stop flag while it waits.
const STOP_POLL: Duration = Duration::from_millis(50);
/// Most provisioning rounds one command sends.
const PROVISION_MAX_ROUNDS: u8 = 10;
/// Consecutive rounds that bring no new dial online before provisioning stops.
const PROVISION_SETTLE_ROUNDS: u8 = 2;
/// One provisioning round does not reliably address every waiting dial, so
/// rounds repeat until the online count stops growing. Each round is followed by
/// a pause, a rescan and a device-map read; UIDs are read once at the end.
/// Returns how many dials are online afterwards. Shutdown stops it before its
/// next hub command; the command in flight still gets its reply, so the hub
/// never sees a cut transaction.
fn provision(
    tx: &mut Transactions,
    shared: &Shared,
    deadline: Instant,
) -> Result<usize, Error> {
    let mut completed = Vec::new();
    let mut online: Option<Vec<DialIndex>> = None;
    let mut settled = 0;
    for round in 1..=PROVISION_MAX_ROUNDS {
        provision_continues(shared, &mut completed)?;
        let provision = tx.ack(Hub::Provision, protocol::NONE, &[], deadline);
        if provision.as_ref().err().is_some_and(outcome_unknown) {
            invalidate_map(shared, RevisionReason::Provisioned);
        }
        stage(format!("provision_{round}"), &mut completed, provision)?;
        provision_continues(shared, &mut completed)?;
        if deadline.saturating_duration_since(Instant::now())
            < shared.config.provision_interval
        {
            return Err(Error::Stage {
                stage: format!("provision_spacing_{round}"),
                completed,
                source: Box::new(Error::DeadlineExceeded),
            });
        }
        thread::sleep(shared.config.provision_interval);
        provision_continues(shared, &mut completed)?;
        let rescan = tx.ack(Hub::Rescan, protocol::NONE, &[], deadline);
        if rescan.is_err() {
            invalidate_map(shared, RevisionReason::Provisioned);
        }
        stage(format!("rescan_{round}"), &mut completed, rescan)?;
        provision_continues(shared, &mut completed)?;
        let devices = device::online(tx, deadline);
        if devices.is_err() {
            invalidate_map(shared, RevisionReason::Provisioned);
        }
        let devices =
            stage(format!("devices_{round}"), &mut completed, devices)?;
        match &online {
            Some(previous) if devices.len() <= previous.len() => settled += 1,
            _ => settled = 0,
        }
        let count = devices.len();
        online = Some(devices);
        if settled == PROVISION_SETTLE_ROUNDS {
            break;
        }
        let more = (PROVISION_SETTLE_ROUNDS - settled)
            .min(PROVISION_MAX_ROUNDS - round);
        if more > 0 {
            tracing::info!(
                target: PROGRESS_LOG,
                "provisioning round {round} done, dials online: {count}; running at least {more} more round(s) to confirm no dial is still waiting"
            );
        }
    }
    let online = online.expect("at least one provisioning round ran");
    provision_continues(shared, &mut completed)?;
    let discovery = device::identify(tx, &online, deadline);
    if discovery.is_err() {
        invalidate_map(shared, RevisionReason::Provisioned);
    }
    let found = stage("discovery", &mut completed, discovery)?;
    let count = found.len();
    publish(shared, found, false)?;
    Ok(count)
}
/// Fails a provisioning that shutdown has begun to stop, naming the steps done.
/// The dial map stays as it was: every command so far got its reply, and a
/// shutdown that zeroes dials still needs their indices.
fn provision_continues(
    shared: &Shared,
    completed: &mut Vec<String>,
) -> Result<(), Error> {
    if lock(&shared.state).stopping.is_none() {
        return Ok(());
    }
    Err(Error::Stage {
        stage: "provision_interrupted".into(),
        completed: std::mem::take(completed),
        source: Box::new(Error::Shutdown),
    })
}
fn command(
    tx: &mut Transactions,
    shared: &Shared,
    command: Command,
    deadline: Instant,
) -> Result<CommandResult, Error> {
    if deadline <= Instant::now() {
        return Err(Error::DeadlineExceeded);
    }
    match command {
        Command::Scan => {
            let mut completed = Vec::new();
            let rescan = tx.ack(Hub::Rescan, protocol::NONE, &[], deadline);
            if rescan.as_ref().err().is_some_and(outcome_unknown) {
                invalidate_map(shared, RevisionReason::Refreshed);
            }
            stage("rescan", &mut completed, rescan)?;
            let discovery = device::discover(tx, deadline);
            if discovery.is_err() {
                invalidate_map(shared, RevisionReason::Refreshed);
            }
            let found = stage("discovery", &mut completed, discovery)?;
            publish(shared, found, false)?;
            let state = lock(&shared.state);
            Ok(CommandResult::Dials(
                state
                    .dials
                    .iter()
                    .filter_map(|(&uid, dial)| {
                        dial.snapshot(uid, shared.config.max_failures)
                    })
                    .collect(),
            ))
        }
        Command::Provision => {
            barrier(shared, None, RevisionReason::Provisioned)?;
            let started = Instant::now();
            tracing::info!(
                target: PROGRESS_LOG,
                "provisioning dials in at least {} rounds; this can take up to {:.1} s",
                PROVISION_SETTLE_ROUNDS + 1,
                deadline.saturating_duration_since(started).as_secs_f64()
            );
            let provisioned = provision(tx, shared, deadline);
            let took = started.elapsed().as_secs_f64();
            match &provisioned {
                Ok(online) => tracing::info!(
                    target: PROGRESS_LOG,
                    "provisioning finished in {took:.1} s; dials online: {online}"
                ),
                Err(Error::Stage { stage, .. })
                    if stage == "provision_interrupted" =>
                {
                    tracing::info!(
                        target: PROGRESS_LOG,
                        "provisioning interrupted after {took:.1} s"
                    )
                }
                Err(_) => tracing::info!(
                    target: PROGRESS_LOG,
                    "provisioning failed after {took:.1} s"
                ),
            }
            provisioned?;
            Ok(CommandResult::Done)
        }
        Command::Reset => {
            tx.ack(Hub::Reset, protocol::NONE, &[], deadline)?;
            preserving_barrier(shared, None, RevisionReason::Reset)?;
            let mut state = lock(&shared.state);
            let uids: Vec<_> = state
                .dials
                .iter()
                .filter(|(_, d)| d.index.is_some())
                .map(|(&uid, _)| uid)
                .collect();
            for uid in uids {
                rearm_locked(&mut state, uid, true, &shared.config)?;
            }
            drop(state);
            shared.changed.notify_all();
            Ok(CommandResult::Done)
        }
        Command::Power { on } => {
            barrier(shared, None, RevisionReason::PowerChanged)?;
            tx.ack(Hub::Power, protocol::SINGLE, &[u8::from(on)], deadline)?;
            let mut state = lock(&shared.state);
            state.powered = on;
            if on {
                let uids: Vec<_> = state
                    .dials
                    .iter()
                    .filter(|(_, dial)| dial.index.is_some())
                    .map(|(&uid, _)| uid)
                    .collect();
                for uid in uids {
                    rearm_locked(&mut state, uid, true, &shared.config)?;
                }
            }
            drop(state);
            shared.changed.notify_all();
            Ok(CommandResult::Done)
        }
        Command::I2cScan => {
            let reply = tx.call(Hub::I2cScan, protocol::NONE, &[], deadline)?;
            if reply.data_type == protocol::STATUS {
                Ok(CommandResult::Done)
            }
            else if reply.data_type == protocol::SINGLE
                || reply.data_type == protocol::MULTIPLE
            {
                Ok(CommandResult::Bytes(tx.payload().to_vec()))
            }
            else {
                Err(Error::MalformedReply(
                    "invalid I2C scan response type".into(),
                ))
            }
        }
        Command::RxBuffer { uid } => {
            let data = tx.query(
                Hub::RxBuffer,
                &[index(shared, uid)?.raw()],
                deadline,
            )?;
            if data.len() != 4 {
                return Err(Error::MalformedReply(
                    "RX buffer size reply must contain four bytes".into(),
                ));
            }
            let bytes = RxBufferBytes::make(u32::from_be_bytes([
                data[0],
                data[1],
                data[2],
                data[3],
            ]));
            lock(&shared.state)
                .dials
                .get_mut(&uid)
                .expect("retained UID")
                .rx_buffer_bytes = Some(bytes);
            Ok(CommandResult::Number(bytes))
        }
        Command::Reload { uid } => {
            let index = index(shared, uid)?;
            let mut completed = Vec::new();
            let identity =
                device::read_uid(tx, index, deadline).and_then(|actual| {
                    if actual == uid {
                        Ok(())
                    }
                    else {
                        Err(Error::MalformedReply(format!(
                            "dial identity changed from {uid} to {actual}"
                        )))
                    }
                });
            if identity.is_err() {
                preserving_barrier(
                    shared,
                    Some(uid),
                    RevisionReason::Refreshed,
                )?;
                let mut state = lock(&shared.state);
                state.dials.get_mut(&uid).expect("retained UID").index = None;
                fail_pending(
                    &mut state,
                    uid,
                    Error::OfflineDevice(uid),
                    &shared.config,
                );
                drop(state);
                shared.changed.notify_all();
            }
            stage("identity", &mut completed, identity)?;
            for (cmd, name) in [
                (Hub::Build, "build"),
                (Hub::Firmware, "firmware"),
                (Hub::Hardware, "hardware"),
                (Hub::Protocol, "protocol"),
            ] {
                let data = device::read_text(tx, index, cmd, deadline);
                let value = stage(name, &mut completed, data)?;
                if cmd == Hub::Protocol
                    && lock(&shared.state)
                        .lookup(uid)?
                        .metadata_fields
                        .protocol
                        .as_ref()
                        .is_some_and(|old| *old != value)
                {
                    barrier(shared, Some(uid), RevisionReason::Refreshed)?;
                }
                let mut state = lock(&shared.state);
                let dial = state.dials.get_mut(&uid).expect("retained UID");
                match cmd {
                    Hub::Build => dial.metadata_fields.build = Some(value),
                    Hub::Firmware => {
                        dial.metadata_fields.firmware = Some(value)
                    }
                    Hub::Hardware => {
                        dial.metadata_fields.hardware = Some(value)
                    }
                    _ => dial.metadata_fields.protocol = Some(value),
                }
            }
            stage(
                "easing",
                &mut completed,
                easing_get(tx, shared, uid, deadline),
            )?;
            Ok(CommandResult::Dial(Box::new(snapshot_one(shared, uid)?)))
        }
        Command::Raw { uid, value } => {
            let index = index(shared, uid)?;
            barrier(shared, Some(uid), RevisionReason::ConfigChanged)?;
            let previous_generation =
                lock(&shared.state).lookup(uid)?.value.generation;
            needle::write_raw(tx, index, value, deadline)?;
            let mut state = lock(&shared.state);
            let dial = state.dials.get_mut(&uid).expect("owner retains UID");
            let failed = if dial.value.generation == previous_generation {
                let failed = fail_slot(
                    &mut dial.value,
                    &Error::DeliveryFailure(
                        "replaced by raw needle command".into(),
                    ),
                );
                dial.value.desired = None;
                failed
            }
            else {
                None
            };
            dial.value.confirmed = None;
            dial.value.confirmed_generation = None;
            if let Some(delivery) = failed {
                state.record(delivery, shared.config.retained_results);
            }
            drop(state);
            shared.changed.notify_all();
            Ok(CommandResult::Done)
        }
        Command::Calibrate { uid, value, half } => {
            let index = index(shared, uid)?;
            barrier(shared, Some(uid), RevisionReason::ConfigChanged)?;
            needle::calibrate(tx, index, value, half, deadline)?;
            Ok(CommandResult::Done)
        }
        Command::EasingGet { uid } => Ok(CommandResult::Easing(easing_get(
            tx,
            shared,
            uid,
            deadline,
        )?)),
        Command::EasingSet {
            uid,
            target,
            step,
            period,
        } => {
            if step.is_none() && period.is_none() {
                return Err(Error::InvalidInput(
                    "easing set requires step or period".into(),
                ));
            }
            let period_millis =
                period.map(easing::period_millis).transpose()?;
            barrier(shared, Some(uid), RevisionReason::ConfigChanged)?;
            let mut completed = Vec::new();
            easing_set(
                tx,
                shared,
                uid,
                EasingChange {
                    target,
                    step,
                    period_millis,
                },
                deadline,
                &mut completed,
            )?;
            Ok(CommandResult::Easing(stage(
                "easing_readback",
                &mut completed,
                easing_get(tx, shared, uid, deadline),
            )?))
        }
        Command::Behavior { uid, preset } => {
            let settings = preset.config();
            let needle_period = easing::period_millis(settings.needle_period)?;
            let backlight_period =
                easing::period_millis(settings.backlight_period)?;
            barrier(shared, Some(uid), RevisionReason::ConfigChanged)?;
            let mut completed = Vec::new();
            easing_set(
                tx,
                shared,
                uid,
                EasingChange {
                    target: EasingTarget::Needle,
                    step: Some(settings.needle_step),
                    period_millis: Some(needle_period),
                },
                deadline,
                &mut completed,
            )?;
            easing_set(
                tx,
                shared,
                uid,
                EasingChange {
                    target: EasingTarget::Backlight,
                    step: Some(settings.backlight_step),
                    period_millis: Some(backlight_period),
                },
                deadline,
                &mut completed,
            )?;
            Ok(CommandResult::Easing(stage(
                "easing_readback",
                &mut completed,
                easing_get(tx, shared, uid, deadline),
            )?))
        }
        Command::Identify { uid, color } => {
            let updates = [
                Update::Backlight(Rgb::identify(color)),
                Update::Value(if color == IdentifyColor::Off {
                    percent!(0)
                }
                else {
                    percent!(50)
                }),
            ];
            let mut completed = Vec::new();
            for (label, update) in [
                "backlight",
                "needle",
            ]
            .into_iter()
            .zip(updates)
            {
                let work = {
                    let mut state = lock(&shared.state);
                    let generation = admit_locked(
                        &mut state,
                        uid,
                        update.clone(),
                        None,
                        &shared.config,
                    )?;
                    let dial =
                        state.dials.get_mut(&uid).expect("validated UID");
                    match &update {
                        Update::Value(_) => {
                            dial.value.inflight = Some(generation)
                        }
                        Update::Backlight(_) => {
                            dial.backlight.inflight = Some(generation)
                        }
                        _ => unreachable!("identify fields"),
                    }
                    Work {
                        uid,
                        index: dial.index.expect("online UID"),
                        generation,
                        revision: dial.revision,
                        update,
                    }
                };
                let result = send_work(tx, shared, &work, deadline);
                finish(shared, &work, result.clone());
                stage(label, &mut completed, result)?;
            }
            Ok(CommandResult::Dial(Box::new(snapshot_one(shared, uid)?)))
        }
        Command::Reapply { uid } => {
            preserving_barrier(shared, Some(uid), RevisionReason::Reset)?;
            {
                rearm_locked(
                    &mut lock(&shared.state),
                    uid,
                    true,
                    &shared.config,
                )?;
            }
            shared.changed.notify_all();
            Ok(CommandResult::Dial(Box::new(snapshot_one(shared, uid)?)))
        }
    }
}
fn next_delay(shared: &Shared) -> Duration {
    let state = lock(&shared.state);
    let now = Instant::now();
    let mut delay = Duration::from_millis(50);
    if !state.powered {
        return delay;
    }
    for dial in state.dials.values().filter(|dial| dial.index.is_some()) {
        for (pending, failures, next) in [
            (
                dial.value.pending,
                dial.value.failures,
                dial.value.next_retry,
            ),
            (
                dial.backlight.pending,
                dial.backlight.failures,
                dial.backlight.next_retry,
            ),
            (
                dial.image.pending,
                dial.image.failures,
                dial.image.next_retry,
            ),
        ] {
            if pending && failures < shared.config.max_failures {
                delay = delay.min(next.saturating_duration_since(now));
            }
        }
    }
    delay
}
fn owner_loop(
    transport: Box<dyn Transport>,
    shared: Arc<Shared>,
    receiver: Receiver<Message>,
    started: SyncSender<Result<(), Error>>,
) {
    let mut tx = Transactions::new(transport, &shared.config);
    let initial = device::discover(
        &mut tx,
        Instant::now() + shared.config.operation_timeout,
    )
    .and_then(|found| publish(&shared, found, true));
    let failed = initial.is_err();
    let _ = started.send(initial);
    if failed {
        return;
    }
    let mut cursor = None;
    loop {
        let stop = lock(&shared.state).stopping;
        if let Some((zero, deadline)) = stop {
            let mut error = None;
            if zero {
                let dials: Vec<_> = lock(&shared.state)
                    .dials
                    .iter()
                    .filter_map(|(&uid, dial)| {
                        dial.index.map(|index| (uid, index))
                    })
                    .collect();
                let mut completed = Vec::new();
                let mut failure = None;
                for (uid, index) in dials {
                    let zero = percent!(0);
                    let label = format!("zero_{uid}");
                    match needle::write_percent(&mut tx, index, zero, deadline)
                    {
                        Ok(()) => {
                            completed.push(label);
                            let mut state = lock(&shared.state);
                            let dial = state
                                .dials
                                .get_mut(&uid)
                                .expect("retained UID");
                            dial.value.confirmed = Some(zero);
                            dial.value.confirmed_generation = None;
                        }
                        Err(source) => {
                            if failure.is_none() {
                                failure = Some((label, source));
                            }
                        }
                    }
                    let off = Rgb::default();
                    let label = format!("off_{uid}");
                    match backlight::write(&mut tx, index, off, deadline) {
                        Ok(()) => {
                            completed.push(label);
                            let mut state = lock(&shared.state);
                            let dial = state
                                .dials
                                .get_mut(&uid)
                                .expect("retained UID");
                            dial.backlight.confirmed = Some(off);
                            dial.backlight.confirmed_generation = None;
                        }
                        Err(source) => {
                            if failure.is_none() {
                                failure = Some((label, source));
                            }
                        }
                    }
                    if Instant::now() >= deadline {
                        break;
                    }
                }
                error = failure.map(|(stage, source)| Error::Stage {
                    stage,
                    completed,
                    source: Box::new(source),
                });
            }
            while let Ok(message) = receiver.try_recv() {
                if let Message::Execute(request) = message {
                    shared
                        .queued_commands
                        .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                    let _ = request.reply.send(Err(Error::Shutdown));
                }
            }
            drop(tx);
            let mut state = lock(&shared.state);
            let uids: Vec<_> = state.dials.keys().copied().collect();
            for uid in uids {
                fail_pending(&mut state, uid, Error::Shutdown, &shared.config);
            }
            state.stopped = true;
            state.shutdown_error = error;
            drop(state);
            shared.changed.notify_all();
            return;
        }
        match receiver.try_recv() {
            Ok(Message::Execute(request)) => {
                execute_request(&mut tx, &shared, request);
            }
            Ok(Message::Wake) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                lock(&shared.state).stopping = Some((false, Instant::now()));
                continue;
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
        if let Some(work) = next_work(&shared, &mut cursor) {
            let result = send_work(
                &mut tx,
                &shared,
                &work,
                Instant::now() + shared.config.operation_timeout,
            );
            finish(&shared, &work, result);
            continue;
        }
        match receiver.recv_timeout(next_delay(&shared)) {
            Ok(Message::Execute(request)) => {
                execute_request(&mut tx, &shared, request);
                if let Some(work) = next_work(&shared, &mut cursor) {
                    let result = send_work(
                        &mut tx,
                        &shared,
                        &work,
                        Instant::now() + shared.config.operation_timeout,
                    );
                    finish(&shared, &work, result);
                }
            }
            Ok(Message::Wake) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                lock(&shared.state).stopping = Some((false, Instant::now()));
            }
        }
    }
}

fn disconnection(error: &Error) -> Option<&Error> {
    match error {
        Error::Disconnected(_) => Some(error),
        Error::Stage { source, .. } => disconnection(source),
        _ => None,
    }
}
fn disconnect_slot<T>(
    slot: &mut Slot<T>,
    error: &Error,
    max_failures: MaxFailures,
) -> Option<Delivery> {
    if !slot.pending {
        return None;
    }
    slot.failures = FailureCount::of(max_failures);
    slot.last_error = Some(error.clone());
    let delivery = slot.delivery.as_mut()?;
    if delivery.status != DeliveryStatus::Accepted {
        return None;
    }
    delivery.status = DeliveryStatus::Failed;
    delivery.error = Some(error.clone());
    Some(delivery.clone())
}
fn mark_disconnected_locked(
    state: &mut State,
    config: &ControllerConfig,
    error: &Error,
) {
    let Some(source) = disconnection(error)
    else {
        return;
    };
    if state.connection_error.is_some() {
        return;
    }
    state.connection_error = Some(source.clone());
    let mut changes = Vec::new();
    for dial in state.dials.values_mut().filter(|dial| dial.index.is_some()) {
        dial.revision = dial.revision.saturating_next();
        dial.revision_reason = RevisionReason::HubDisconnected;
        changes.extend(
            [
                disconnect_slot(&mut dial.value, source, config.max_failures),
                disconnect_slot(
                    &mut dial.backlight,
                    source,
                    config.max_failures,
                ),
                disconnect_slot(&mut dial.image, source, config.max_failures),
            ]
            .into_iter()
            .flatten(),
        );
    }
    for delivery in changes {
        state.record(delivery, config.retained_results);
    }
}
fn execute_request(
    tx: &mut Transactions,
    shared: &Shared,
    request: Request,
) {
    shared
        .queued_commands
        .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    let deadline = match request.command {
        Command::Provision => request.deadline,
        _ => request
            .deadline
            .min(Instant::now() + shared.config.operation_timeout),
    };
    let hardware = !matches!(&request.command, Command::Reapply { .. });
    let result = command(tx, shared, request.command, deadline);
    {
        let mut state = lock(&shared.state);
        if hardware {
            state.last_hub_error = result.as_ref().err().cloned();
        }
        if let Err(error) = &result {
            mark_disconnected_locked(&mut state, &shared.config, error);
        }
    }
    shared.changed.notify_all();
    let _ = request.reply.send(result);
}
