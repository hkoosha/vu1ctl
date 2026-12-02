use std::collections::BTreeMap;
use std::io::{
    self,
    Read,
    Write,
};
use std::sync::atomic::{
    AtomicBool,
    Ordering,
};
use std::sync::{
    Arc,
    Mutex,
};
use std::time::{
    Duration,
    Instant,
};

use serde::{
    Deserialize,
    Serialize,
};
use serde_json::{
    Value,
    json,
};

use crate::serial::backlight::{
    Channel,
    ColorChannel,
};
use crate::serial::controller::{
    ControlRevision,
    Controller,
    DeliveryGeneration,
    RevisionReason,
    Update,
};
use crate::serial::device::DialUid;
use crate::serial::needle::Percent;
use crate::server::config::{
    Config,
    SessionLimit,
    config_millis_serde,
};
use crate::server::rpc::RpcError;

/// Stream session id; the first session is 1.
#[typekin::counter(
    domain = 1..,
    panic_at = arithmetic,
    error = StreamIdError,
    with = [serde, display],
)]
pub struct StreamId(u64);
/// Frame delimiter byte of a numeric stream. Which bytes are usable depends
/// on the encoding: `Selection::validate` checks that.
#[typekin::nominal(
    with = [
        serde,
        from_str,
        display,
        core_ascii,
        partial_ord,
        self_friend_rel,
    ],
)]
pub struct Delimiter(u8);
/// One numeric stream sample. The selected field bounds it further: needle
/// percent up to 100, RGB channel up to 255 (`Selection::maximum`).
#[typekin::int(friend = [_(Percent) -> Within, _(ColorChannel) -> Within], with = [serde, display])]
pub struct SampleValue(u8);
const NEEDLE_MAXIMUM: SampleValue = SampleValue::make(Percent::MAX.raw());
const CHANNEL_MAXIMUM: SampleValue = SampleValue::make(u8::MAX);

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    #[default]
    Needle,
    Red,
    Green,
    Blue,
}
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Encoding {
    #[default]
    Binary,
    Decimal,
}
fn default_delimiter() -> Delimiter {
    Delimiter::make(255)
}
fn default_keepalive() -> bool {
    true
}

#[derive(Clone, Debug, Serialize)]
pub struct Selection {
    pub uid: DialUid,
    pub field: Field,
    pub encoding: Encoding,
    pub delimiter: Delimiter,
    pub keepalive: bool,
}
impl<'de> Deserialize<'de> for Selection {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D
    ) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Input {
            uid: DialUid,
            #[serde(default)]
            field: Field,
            encoding: Option<Encoding>,
            #[serde(default = "default_delimiter")]
            delimiter: Delimiter,
            #[serde(default = "default_keepalive")]
            keepalive: bool,
        }
        let input = Input::deserialize(deserializer)?;
        Ok(Self {
            uid: input.uid,
            field: input.field,
            encoding: input.encoding.unwrap_or(
                if input.field == Field::Needle {
                    Encoding::Binary
                }
                else {
                    Encoding::Decimal
                },
            ),
            delimiter: input.delimiter,
            keepalive: input.keepalive,
        })
    }
}
impl Selection {
    pub fn validate(&self) -> Result<(), RpcError> {
        match self.encoding {
            Encoding::Binary if self.field != Field::Needle => {
                Err(RpcError::validation(
                    "binary RGB cannot represent its full domain with a reserved delimiter; use decimal",
                ))
            }
            Encoding::Binary if self.delimiter <= 100 => {
                Err(RpcError::validation(
                    "binary needle delimiter collides with the 0..100 domain",
                ))
            }
            Encoding::Decimal if self.delimiter.is_ascii_digit() => Err(
                RpcError::validation("decimal delimiter must not be a digit"),
            ),
            _ => Ok(()),
        }
    }
    pub fn maximum(&self) -> SampleValue {
        if self.field == Field::Needle {
            NEEDLE_MAXIMUM
        }
        else {
            CHANNEL_MAXIMUM
        }
    }
    pub fn encode(
        &self,
        value: SampleValue,
        output: &mut [u8; 9],
    ) -> Result<usize, RpcError> {
        if value > self.maximum() {
            return Err(RpcError::validation(
                "sample outside selected field domain",
            ));
        }
        let value = value.raw();
        let length = match self.encoding {
            Encoding::Binary => {
                output[0] = value;
                1
            }
            Encoding::Decimal => {
                if value >= 100 {
                    output[0] = b'0' + value / 100;
                    output[1] = b'0' + (value / 10) % 10;
                    output[2] = b'0' + value % 10;
                    3
                }
                else if value >= 10 {
                    output[0] = b'0' + value / 10;
                    output[1] = b'0' + value % 10;
                    2
                }
                else {
                    output[0] = b'0' + value;
                    1
                }
            }
        };
        output[length] = self.delimiter.raw();
        Ok(length + 1)
    }
    fn update(
        &self,
        value: SampleValue,
    ) -> Result<Update, RpcError> {
        if self.field == Field::Needle {
            return Ok(Update::Value(
                Percent::try_make(value.raw())
                    .map_err(|e| RpcError::validation(e.to_string()))?,
            ));
        }
        let channel = match self.field {
            Field::Red => Channel::Red,
            Field::Green => Channel::Green,
            Field::Blue => Channel::Blue,
            Field::Needle => unreachable!(),
        };
        Ok(Update::Channel {
            channel,
            value: ColorChannel::make(value.raw()),
        })
    }
}

/// Incremental numbers-only decoder. Overflow discards the entire frame.
#[derive(Clone, Debug)]
pub struct Parser {
    bytes: [u8; 8],
    length: usize,
    consecutive: usize,
    garbage: bool,
    selection: Selection,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sample {
    Number(SampleValue),
    Keepalive,
}
impl Parser {
    pub fn new(selection: Selection) -> Result<Self, RpcError> {
        selection.validate()?;
        Ok(Self {
            bytes: [0; 8],
            length: 0,
            consecutive: 0,
            garbage: false,
            selection,
        })
    }
    pub fn feed(
        &mut self,
        bytes: &[u8],
        mut emit: impl FnMut(Sample) -> Result<(), RpcError>,
    ) -> Result<(), RpcError> {
        for &byte in bytes {
            if byte == self.selection.delimiter {
                let number = if self.garbage || self.length == 0 {
                    None
                }
                else {
                    self.decode()
                };
                let keepalive = !self.garbage
                    && self.length == 0
                    && self.selection.keepalive;
                self.length = 0;
                self.consecutive = 0;
                self.garbage = false;
                if let Some(number) = number {
                    emit(Sample::Number(number))?;
                }
                else if keepalive {
                    emit(Sample::Keepalive)?;
                }
            }
            else {
                self.consecutive += 1;
                if self.consecutive >= 1000 {
                    return Err(RpcError::new(
                        "delimiter_missing",
                        "1000 consecutive bytes without the negotiated delimiter",
                    ));
                }
                if !self.garbage {
                    if self.length == 8 {
                        self.length = 0;
                        self.garbage = true;
                    }
                    else {
                        self.bytes[self.length] = byte;
                        self.length += 1;
                    }
                }
            }
        }
        Ok(())
    }
    fn decode(&self) -> Option<SampleValue> {
        let mut value = 0u64;
        for &byte in &self.bytes[..self.length] {
            match self.selection.encoding {
                Encoding::Binary => value = (value << 8) | u64::from(byte),
                Encoding::Decimal => {
                    if !byte.is_ascii_digit() {
                        return None;
                    }
                    value = value
                        .checked_mul(10)?
                        .checked_add(u64::from(byte - b'0'))?;
                }
            }
        }
        u8::try_from(value)
            .ok()
            .map(SampleValue::make)
            .filter(|value| *value <= self.selection.maximum())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Agreement {
    pub stream_id: StreamId,
    pub revision: ControlRevision,
    pub selection: Selection,
    #[serde(rename = "keepalive_ms", with = "config_millis_serde")]
    pub keepalive_interval: Duration,
    #[serde(rename = "idle_timeout_ms", with = "config_millis_serde")]
    pub idle_timeout: Duration,
    #[serde(rename = "delivery_timeout_ms", with = "config_millis_serde")]
    pub delivery_timeout: Duration,
}
#[derive(Clone)]
pub struct Registry {
    inner: Arc<Inner>,
}
struct Inner {
    controller: Controller,
    sessions: Mutex<State>,
    sweep_ids: Mutex<Vec<StreamId>>,
    stop: Arc<AtomicBool>,
    max_sessions: SessionLimit,
    idle: Duration,
    keepalive: Duration,
    delivery: Duration,
}
struct State {
    next_id: StreamId,
    sessions: BTreeMap<StreamId, Session>,
}
struct Session {
    agreement: Agreement,
    parser: Parser,
    last_seen: Instant,
    closed_at: Option<Instant>,
    reason: Option<RpcError>,
    generation: Option<DeliveryGeneration>,
    accepted_value: Option<SampleValue>,
    delivery: Option<Value>,
    wait_error: Option<RpcError>,
    overloads: u8,
}
impl Registry {
    pub fn new(
        controller: Controller,
        config: &Config,
        stop: Arc<AtomicBool>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                controller,
                sessions: Mutex::new(State {
                    next_id: StreamId::FIRST,
                    sessions: BTreeMap::new(),
                }),
                stop,
                sweep_ids: Mutex::new(Vec::with_capacity(
                    config.max_sessions.raw(),
                )),
                max_sessions: config.max_sessions,
                idle: config.idle_timeout,
                keepalive: config.keepalive_interval,
                delivery: config.delivery_timeout,
            }),
        }
    }
    pub fn open(
        &self,
        selection: Selection,
    ) -> Result<Agreement, RpcError> {
        selection.validate()?;
        if self.inner.stop.load(Ordering::Acquire) {
            return Err(RpcError::new("shutdown", "server is stopping"));
        }
        let revision = self
            .inner
            .controller
            .revision(selection.uid)
            .map_err(serial_error)?;
        let mut state = self
            .inner
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.prune(&mut state);
        let open = state
            .sessions
            .values()
            .filter(|s| s.closed_at.is_none())
            .count();
        if open >= self.inner.max_sessions {
            return Err(RpcError::new(
                "overloaded",
                "stream session cap reached",
            ));
        }
        let id = state.next_id;
        state.next_id = id.next().map_err(|_| {
            RpcError::new("overloaded", "stream ID space exhausted")
        })?;
        let agreement = Agreement {
            stream_id: id,
            revision,
            selection: selection.clone(),
            keepalive_interval: self.inner.keepalive,
            idle_timeout: self.inner.idle,
            delivery_timeout: self.inner.delivery,
        };
        state.sessions.insert(
            id,
            Session {
                agreement: agreement.clone(),
                parser: Parser::new(selection)?,
                last_seen: Instant::now(),
                closed_at: None,
                reason: None,
                generation: None,
                accepted_value: None,
                delivery: None,
                wait_error: None,
                overloads: 0,
            },
        );
        Ok(agreement)
    }
    fn prune(
        &self,
        state: &mut State,
    ) {
        let retention =
            self.inner.idle.max(self.inner.delivery).saturating_mul(2);
        state.sessions.retain(|_, s| {
            s.closed_at.is_none_or(|time| time.elapsed() < retention)
        });
        while state.sessions.len()
            >= self.inner.max_sessions.raw().saturating_mul(2).max(1)
        {
            let oldest = state
                .sessions
                .iter()
                .filter_map(|(id, s)| s.closed_at.map(|t| (*id, t)))
                .min_by_key(|(_, t)| *t)
                .map(|(id, _)| id);
            if let Some(id) = oldest {
                state.sessions.remove(&id);
            }
            else {
                break;
            }
        }
    }
    pub fn tick(
        &self,
        id: StreamId,
    ) -> Result<(), RpcError> {
        let (uid, revision, last_seen) = {
            let state = self
                .inner
                .sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let session = state.sessions.get(&id).ok_or_else(|| {
                RpcError::new(
                    "unknown_stream",
                    "stream result expired or ID unknown",
                )
            })?;
            if session.closed_at.is_some() {
                return Err(session.reason.clone().unwrap_or_else(|| {
                    RpcError::new("finished", "stream admission finished")
                }));
            }
            (
                session.agreement.selection.uid,
                session.agreement.revision,
                session.last_seen,
            )
        };
        let error = if self.inner.stop.load(Ordering::Acquire) {
            Some(RpcError::new("shutdown", "server is stopping"))
        }
        else if last_seen.elapsed() >= self.inner.idle {
            Some(RpcError::new("idle_expired", "peer idle deadline expired"))
        }
        else {
            match self.inner.controller.revision_reason(uid, revision) {
                Ok(None) => None,
                Ok(Some(reason)) => Some(RpcError::new(
                    if reason == RevisionReason::Refreshed {
                        "dial_refreshed"
                    }
                    else {
                        reason.as_str()
                    },
                    "dial control revision invalidated",
                )),
                Err(error) => Some(serial_error(error)),
            }
        };
        if let Some(error) = error {
            self.close(id, error.clone());
            Err(error)
        }
        else {
            Ok(())
        }
    }
    pub fn sweep(&self) {
        let mut ids = self
            .inner
            .sweep_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        ids.clear();
        ids.extend(
            self.inner
                .sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .sessions
                .iter()
                .filter(|(_, s)| s.closed_at.is_none())
                .map(|(id, _)| *id),
        );
        for &id in ids.iter() {
            let _ = self.tick(id);
        }
        self.prune(
            &mut self
                .inner
                .sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
    }
    pub fn feed(
        &self,
        id: StreamId,
        bytes: &[u8],
    ) -> Result<(), RpcError> {
        self.tick(id)?;
        let mut state = self
            .inner
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let session = state
            .sessions
            .get_mut(&id)
            .ok_or_else(|| RpcError::new("unknown_stream", "unknown stream"))?;
        if session.closed_at.is_some() {
            return Err(RpcError::new(
                "finished",
                "stream no longer accepts data",
            ));
        }
        let selection = session.agreement.selection.clone();
        let revision = session.agreement.revision;
        let Session {
            parser,
            last_seen,
            generation,
            accepted_value,
            overloads,
            ..
        } = session;
        let result = parser.feed(bytes, |sample| {
            match sample {
                Sample::Keepalive => *last_seen = Instant::now(),
                Sample::Number(value) => {
                    match self.inner.controller.admit(
                        selection.uid,
                        selection.update(value)?,
                        Some(revision),
                    ) {
                        Ok(admitted) => {
                            *generation = Some(admitted);
                            *accepted_value = Some(value);
                            *last_seen = Instant::now();
                            *overloads = 0;
                        }
                        Err(error) if error.code() == "overloaded" => {
                            *overloads = overloads.saturating_add(1);
                            if *overloads >= 8 {
                                return Err(RpcError::new(
                                    "overloaded",
                                    "sustained sample admission overload",
                                ));
                            }
                        }
                        Err(error) => return Err(serial_error(error)),
                    }
                }
            }
            Ok(())
        });
        if let Err(error) = &result {
            session.closed_at = Some(Instant::now());
            session.reason = Some(error.clone());
        }
        result
    }
    pub fn close(
        &self,
        id: StreamId,
        reason: RpcError,
    ) {
        if let Some(session) = self
            .inner
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sessions
            .get_mut(&id)
            && session.closed_at.is_none()
        {
            session.closed_at = Some(Instant::now());
            session.reason = Some(reason);
        }
    }
    pub fn stop_admission(
        &self,
        id: StreamId,
    ) -> Result<Value, RpcError> {
        {
            let mut state = self
                .inner
                .sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let session = state.sessions.get_mut(&id).ok_or_else(|| {
                RpcError::new("unknown_stream", "unknown or expired stream")
            })?;
            if session.closed_at.is_none() {
                session.closed_at = Some(Instant::now());
            }
        }
        self.status(id)
    }
    pub fn finish(
        &self,
        id: StreamId,
    ) -> Result<Value, RpcError> {
        let generation = {
            let mut state = self
                .inner
                .sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let session = state.sessions.get_mut(&id).ok_or_else(|| {
                RpcError::new("unknown_stream", "unknown or expired stream")
            })?;
            if session.closed_at.is_none() {
                session.closed_at = Some(Instant::now());
            }
            if session.reason.is_some() || session.delivery.is_some() {
                drop(state);
                return self.status(id);
            }
            session.generation
        };
        if let Some(generation) = generation {
            let deadline = Instant::now() + self.inner.delivery;
            let result = loop {
                if self.inner.stop.load(Ordering::Acquire) {
                    break Err(crate::serial::Error::Shutdown);
                }
                let remaining =
                    deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break Err(crate::serial::Error::DeadlineExceeded);
                }
                match self
                    .inner
                    .controller
                    .wait(generation, remaining.min(Duration::from_millis(50)))
                {
                    Err(crate::serial::Error::DeadlineExceeded) => continue,
                    result => break result,
                }
            };
            if let Some(session) = self
                .inner
                .sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .sessions
                .get_mut(&id)
            {
                match result {
                    Ok(delivery) => {
                        session.delivery = Some(serde_json::to_value(delivery)?)
                    }
                    Err(error) => {
                        session.wait_error = Some(serial_error(error))
                    }
                }
            }
        }
        self.status(id)
    }
    pub fn status(
        &self,
        id: StreamId,
    ) -> Result<Value, RpcError> {
        let _ = self.tick(id);
        let state = self
            .inner
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let session = state.sessions.get(&id).ok_or_else(|| {
            RpcError::new("unknown_stream", "unknown or expired stream")
        })?;
        let (delivery, delivery_error) = if let Some(delivery) =
            &session.delivery
        {
            (Some(delivery.clone()), None)
        }
        else if let Some(generation) = session.generation {
            match self.inner.controller.delivery(generation) {
                Ok(delivery) => (Some(serde_json::to_value(delivery)?), None),
                Err(error) => (None, Some(serial_error(error))),
            }
        }
        else {
            (None, None)
        };
        let confirmed_value = self
            .inner
            .controller
            .snapshot()
            .into_iter()
            .find(|dial| dial.uid == session.agreement.selection.uid)
            .and_then(|dial| match session.agreement.selection.field {
                Field::Needle => dial.confirmed_value.map(SampleValue::of),
                field => dial.confirmed_backlight.map(|color| {
                    SampleValue::of(match field {
                        Field::Red => color.red,
                        Field::Green => color.green,
                        Field::Blue => color.blue,
                        Field::Needle => unreachable!(),
                    })
                }),
            });
        Ok(
            json!({ "stream_id": id, "revision": session.agreement.revision, "selection": session.agreement.selection, "open": session.closed_at.is_none(), "reason": session.reason, "accepted_value": session.accepted_value, "confirmed_value": confirmed_value, "generation": session.generation, "delivery": delivery, "delivery_error": delivery_error, "wait_error": session.wait_error, "uncertain": session.wait_error.is_some() || delivery_error.is_some() }),
        )
    }
    pub fn control(
        &self,
        operation: &str,
        arguments: Value,
    ) -> Result<Value, RpcError> {
        let id = stream_id_argument(&arguments)?;
        match operation {
            "stream.status" => self.status(id),
            "stream.finish" => self.finish(id),
            _ => Err(RpcError::new(
                "unknown_operation",
                "unknown stream control operation",
            )),
        }
    }
}
/// The `stream_id` argument of a stream control request. No session has id
/// 0, so it is an unknown stream rather than a malformed request.
pub(crate) fn stream_id_argument(
    arguments: &Value
) -> Result<StreamId, RpcError> {
    let raw = arguments
        .get("stream_id")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            RpcError::validation("stream_id must be an unsigned integer")
        })?;
    StreamId::try_make(raw).map_err(|_| {
        RpcError::new("unknown_stream", "unknown or expired stream")
    })
}
pub fn serial_error(error: crate::serial::Error) -> RpcError {
    let mut result = RpcError::new(error.code(), error.to_string());
    result.details = serde_json::to_value(error).ok();
    result
}

pub fn serve_numeric(
    io: &mut (impl Read + Write),
    registry: &Registry,
    agreement: &Agreement,
) -> Result<(), RpcError> {
    let mut buffer = [0; 1024];
    let mut last_write = Instant::now();
    loop {
        registry.tick(agreement.stream_id)?;
        if agreement.selection.keepalive
            && last_write.elapsed() >= agreement.keepalive_interval
        {
            if let Err(error) = io
                .write_all(&[agreement.selection.delimiter.raw()])
                .and_then(|_| io.flush())
            {
                let error = RpcError::io(error);
                registry.close(agreement.stream_id, error.clone());
                return Err(error);
            }
            last_write = Instant::now();
        }
        match io.read(&mut buffer) {
            Ok(0) => {
                registry.finish(agreement.stream_id)?;
                return Ok(());
            }
            Ok(length) => {
                registry.feed(agreement.stream_id, &buffer[..length])?
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(error) => {
                let error = RpcError::io(error);
                registry.close(agreement.stream_id, error.clone());
                return Err(error);
            }
        }
    }
}
