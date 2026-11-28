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

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{
    Map,
    Value,
    json,
};

use crate::serial::backlight::{
    IdentifyColor,
    Rgb,
};
use crate::serial::controller::{
    Command,
    CommandResult,
    Controller,
    DeliveryGeneration,
    DeliveryStatus,
    DialSnapshot,
    Update,
};
use crate::serial::device::DialUid;
use crate::serial::easing::{
    Behavior,
    EasingStep,
    EasingTarget,
};
use crate::serial::image;
use crate::serial::needle::{
    CalibrationValue,
    Percent,
    RawDialValue,
    percent,
};
use crate::server::rpc::{
    Request,
    Response,
    RpcError,
    RpcVersion,
};
use crate::server::store::{
    Crc32,
    DialName,
    MAX_SOURCE_BYTES,
    RecordPatch,
    Store,
};

pub(crate) fn validation(message: impl Into<String>) -> RpcError {
    RpcError::validation(message)
}
pub(crate) fn hardware(error: crate::serial::Error) -> RpcError {
    RpcError {
        code: error.code().into(),
        message: error.to_string(),
        details: serde_json::to_value(error).ok(),
    }
}
pub(crate) fn value<T: Serialize>(result: T) -> Result<Value, RpcError> {
    serde_json::to_value(result).map_err(|e| RpcError {
        code: "internal".into(),
        message: e.to_string(),
        details: None,
    })
}
pub(crate) enum Operation {
    Hardware(Command),
    List,
    Show(DialUid),
    Name(DialUid, DialName),
    Set(DialUid, Update),
    ImageSet(DialUid, Vec<u8>, bool),
    ImageGet(DialUid),
    ImageCrc(DialUid),
    Reset(DialUid, Vec<Update>),
    Status,
    Delivery(DeliveryGeneration),
}
struct Arguments<'a>(&'a Map<String, Value>);
impl<'a> Arguments<'a> {
    fn required<T: DeserializeOwned>(
        &self,
        key: &str,
    ) -> Result<T, RpcError> {
        let value = self
            .0
            .get(key)
            .ok_or_else(|| validation(format!("missing argument {key}")))?;
        T::deserialize(value)
            .map_err(|e| validation(format!("invalid {key}: {e}")))
    }
    fn optional<T: DeserializeOwned>(
        &self,
        key: &str,
    ) -> Result<Option<T>, RpcError> {
        self.0
            .get(key)
            .map(|v| {
                T::deserialize(v)
                    .map_err(|e| validation(format!("invalid {key}: {e}")))
            })
            .transpose()
    }
    fn only(
        &self,
        names: &[&str],
    ) -> Result<(), RpcError> {
        if let Some(key) = self.0.keys().find(|k| !names.contains(&k.as_str()))
        {
            return Err(validation(format!("unknown argument {key}")));
        }
        Ok(())
    }
    fn source(&self) -> Result<Vec<u8>, RpcError> {
        let encoded = self
            .0
            .get("source_base64")
            .and_then(Value::as_str)
            .ok_or_else(|| validation("source_base64 must be a string"))?;
        if encoded.len() > MAX_SOURCE_BYTES.div_ceil(3) * 4 {
            return Err(validation("image source exceeds 4 MiB"));
        }
        let source = STANDARD
            .decode(encoded)
            .map_err(|e| validation(format!("invalid source_base64: {e}")))?;
        if source.len() > MAX_SOURCE_BYTES {
            return Err(validation("image source exceeds 4 MiB"));
        }
        Ok(source)
    }
}
pub(crate) fn parse(
    operation: &str,
    arguments: &Value,
) -> Result<Operation, RpcError> {
    let object = arguments
        .as_object()
        .ok_or_else(|| validation("arguments must be an object"))?;
    let a = Arguments(object);
    let keys: &[&str] = match operation {
        "hub.scan" | "hub.provision" | "hub.reset" | "hub.i2c_scan"
        | "dial.list" | "server.status" => &[],
        "hub.power" => &["on"],
        "dial.show" | "dial.reload" | "dial.easing.get" | "dial.rx_buffer"
        | "dial.image.get" | "dial.image.crc" => &["uid"],
        "dial.name" => &[
            "uid",
            "name",
        ],
        "dial.identify" => &[
            "uid",
            "color",
        ],
        "dial.behavior" => &[
            "uid",
            "preset",
        ],
        "dial.set" | "dial.raw" => &[
            "uid",
            "value",
        ],
        "dial.backlight" => &[
            "uid",
            "red",
            "green",
            "blue",
        ],
        "dial.calibrate" => &[
            "uid",
            "value",
            "half",
        ],
        "dial.easing.set" => &[
            "uid",
            "target",
            "step",
            "period_ms",
        ],
        "dial.image.set" => &[
            "uid",
            "source_base64",
            "force",
        ],
        "dial.reset" => &[
            "uid",
            "value",
            "red",
            "green",
            "blue",
            "source_base64",
        ],
        "delivery.get" => &["generation"],
        _ => {
            return Err(RpcError {
                code: "unknown_operation".into(),
                message: format!("unknown operation {operation}"),
                details: None,
            });
        }
    };
    a.only(keys)?;
    let uid = || a.required::<DialUid>("uid");
    let color = || -> Result<Rgb, RpcError> {
        Ok(Rgb {
            red: a.required("red")?,
            green: a.required("green")?,
            blue: a.required("blue")?,
        })
    };
    Ok(match operation {
        "hub.scan" => Operation::Hardware(Command::Scan),
        "hub.provision" => Operation::Hardware(Command::Provision),
        "hub.reset" => Operation::Hardware(Command::Reset),
        "hub.power" => Operation::Hardware(Command::Power {
            on: a.required("on")?,
        }),
        "hub.i2c_scan" => Operation::Hardware(Command::I2cScan),
        "dial.list" => Operation::List,
        "dial.show" => Operation::Show(uid()?),
        "dial.reload" => Operation::Hardware(Command::Reload { uid: uid()? }),
        "dial.name" => Operation::Name(uid()?, a.required("name")?),
        "dial.identify" => {
            let color: IdentifyColor = a.required("color")?;
            Operation::Hardware(Command::Identify { uid: uid()?, color })
        }
        "dial.behavior" => {
            let preset: Behavior = a.required("preset")?;
            Operation::Hardware(Command::Behavior {
                uid: uid()?,
                preset,
            })
        }
        "dial.set" => Operation::Set(
            uid()?,
            Update::Value(a.required::<Percent>("value")?),
        ),
        "dial.raw" => Operation::Hardware(Command::Raw {
            uid: uid()?,
            value: a.required::<RawDialValue>("value")?,
        }),
        "dial.backlight" => Operation::Set(uid()?, Update::Backlight(color()?)),
        "dial.calibrate" => Operation::Hardware(Command::Calibrate {
            uid: uid()?,
            value: a.required::<CalibrationValue>("value")?,
            half: a.required("half")?,
        }),
        "dial.easing.get" => {
            Operation::Hardware(Command::EasingGet { uid: uid()? })
        }
        "dial.easing.set" => {
            let step = a.optional::<EasingStep>("step")?;
            let period = a
                .optional::<u32>("period_ms")?
                .map(|millis| Duration::from_millis(u64::from(millis)));
            if step.is_none() && period.is_none() {
                return Err(validation(
                    "easing set requires step or period_ms",
                ));
            }
            Operation::Hardware(Command::EasingSet {
                uid: uid()?,
                target: a.required::<EasingTarget>("target")?,
                step,
                period,
            })
        }
        "dial.rx_buffer" => {
            Operation::Hardware(Command::RxBuffer { uid: uid()? })
        }
        "dial.image.get" => Operation::ImageGet(uid()?),
        "dial.image.crc" => Operation::ImageCrc(uid()?),
        "dial.image.set" => Operation::ImageSet(
            uid()?,
            a.source()?,
            a.optional("force")?.unwrap_or(false),
        ),
        "dial.reset" => {
            let mut updates = Vec::new();
            if let Some(value) = a.optional::<Percent>("value")? {
                updates.push(Update::Value(value));
            }
            if [
                "red",
                "green",
                "blue",
            ]
            .iter()
            .any(|k| object.contains_key(*k))
            {
                let mut rgb = Rgb::default();
                if let Some(channel) = a.optional("red")? {
                    rgb.red = channel;
                }
                if let Some(channel) = a.optional("green")? {
                    rgb.green = channel;
                }
                if let Some(channel) = a.optional("blue")? {
                    rgb.blue = channel;
                }
                updates.push(Update::Backlight(rgb));
            }
            if object.contains_key("source_base64") {
                updates.push(Update::Image(
                    image::prepare(&a.source()?).map_err(hardware)?,
                ));
            }
            Operation::Reset(uid()?, updates)
        }
        "server.status" => Operation::Status,
        "delivery.get" => Operation::Delivery(a.required("generation")?),
        _ => unreachable!("operation validated above"),
    })
}
#[derive(Clone)]
pub struct Service {
    controller: Controller,
    store: Store,
    timeout: Duration,
    uploads: Arc<Mutex<()>>,
}
impl Service {
    pub fn new(
        controller: Controller,
        store: Store,
    ) -> Self {
        Self::with_timeout(controller, store, Duration::from_secs(10))
    }
    pub fn with_timeout(
        controller: Controller,
        store: Store,
        timeout: Duration,
    ) -> Self {
        Self {
            controller,
            store,
            timeout,
            uploads: Arc::new(Mutex::new(())),
        }
    }
    pub fn controller(&self) -> &Controller {
        &self.controller
    }
    pub fn handle(
        &self,
        request: Request,
    ) -> Response {
        let result = request
            .version
            .require_supported()
            .map_err(|e| validation(e.to_string()))
            .and_then(|_| parse(&request.operation, &request.arguments))
            .and_then(|operation| self.dispatch(operation));
        match result {
            Ok(result) => Response {
                version: RpcVersion::CURRENT,
                id: request.id,
                result: Some(result),
                error: None,
            },
            Err(error) => Response {
                version: RpcVersion::CURRENT,
                id: request.id,
                result: None,
                error: Some(error),
            },
        }
    }
    fn live(
        &self,
        uid: DialUid,
    ) -> Result<DialSnapshot, RpcError> {
        self.controller
            .snapshot()
            .into_iter()
            .find(|dial| dial.uid == uid)
            .ok_or_else(|| hardware(crate::serial::Error::UnknownDevice(uid)))
    }
    fn detail(
        &self,
        dial: DialSnapshot,
    ) -> Result<Value, RpcError> {
        let stored = self.store.record(dial.uid)?;
        let mut result = value(&dial)?;
        let object = result
            .as_object_mut()
            .ok_or_else(|| validation("invalid dial snapshot"))?;
        object.insert("hub_attached".into(), json!(dial.index == 0));
        object.insert("name".into(), json!(stored.as_ref().map(|r| &r.name)));
        object.insert(
            "stored_metadata".into(),
            json!(stored.as_ref().map(|r| &r.metadata)),
        );
        object.insert(
            "stored_easing".into(),
            json!(stored.as_ref().and_then(|r| r.easing.as_ref())),
        );
        Ok(result)
    }
    fn dispatch(
        &self,
        operation: Operation,
    ) -> Result<Value, RpcError> {
        match operation {
            Operation::Hardware(command) => self.command(command),
            Operation::List => {
                let dials = self
                    .controller
                    .snapshot()
                    .into_iter()
                    .map(|d| self.detail(d))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(json!({"count": dials.len(), "dials": dials}))
            }
            Operation::Show(uid) => self.detail(self.live(uid)?),
            Operation::Name(uid, name) => {
                self.live(uid)?;
                value(self.store.patch(
                    uid,
                    RecordPatch {
                        name: Some(name),
                        ..Default::default()
                    },
                )?)
            }
            Operation::Set(uid, update) => {
                let generation = self
                    .controller
                    .admit(uid, update, None)
                    .map_err(hardware)?;
                Ok(json!({"generation": generation, "status": "accepted"}))
            }
            Operation::ImageSet(uid, source, force) => {
                self.upload(uid, source, force)
            }
            Operation::ImageGet(uid) => {
                self.live(uid)?;
                let saved = self.store.image(uid)?;
                let source = match &saved {
                    Some(image) => image.source.clone(),
                    None => Arc::new(image::blank_source().map_err(hardware)?),
                };
                Ok(
                    json!({"uid": uid, "exists": saved.is_some(), "source": if saved.is_some() {"uploaded"} else {"blank"},
                    "source_base64": STANDARD.encode(source.as_slice()), "displayed": self.live(uid)?.image_delivery}),
                )
            }
            Operation::ImageCrc(uid) => {
                self.live(uid)?;
                let saved = self.store.image(uid)?;
                let crc =
                    saved.as_ref().map_or(Crc32::make(0), |image| image.crc);
                Ok(
                    json!({"uid": uid, "exists": saved.is_some(), "crc32": format!("{crc:08x}")}),
                )
            }
            Operation::Reset(uid, updates) => {
                if !updates.is_empty() {
                    return Err(validation(
                        "explicit reset state is direct-mode only; socket reset re-applies daemon desired state",
                    ));
                }
                self.command(Command::Reapply { uid })
            }
            Operation::Status => {
                let dials = self.controller.snapshot();
                Ok(
                    json!({"online_count":dials.len(),"health":self.controller.health(),"dials":dials}),
                )
            }
            Operation::Delivery(generation) => {
                value(self.controller.delivery(generation).map_err(hardware)?)
            }
        }
    }
    fn command(
        &self,
        command: Command,
    ) -> Result<Value, RpcError> {
        let persist = match &command {
            Command::Reload { uid }
            | Command::EasingGet { uid }
            | Command::EasingSet { uid, .. }
            | Command::Behavior { uid, .. } => Some(*uid),
            _ => None,
        };
        let reload = matches!(&command, Command::Reload { .. });
        let result = match self.controller.execute(command, self.timeout) {
            Ok(result) => result,
            Err(error) => {
                let mut error = hardware(error);
                // Reload publishes only ACK-validated fields incrementally; retain those even if a later query failed.
                if reload
                    && let Some(uid) = persist
                    && let Ok(snapshot) = self.live(uid)
                {
                    let patch = RecordPatch {
                        metadata: snapshot.metadata_fields,
                        easing: snapshot.easing,
                        ..Default::default()
                    };
                    if ([
                        &patch.metadata.build,
                        &patch.metadata.firmware,
                        &patch.metadata.hardware,
                        &patch.metadata.protocol,
                    ]
                    .iter()
                    .any(|field| field.is_some())
                        || patch.easing.is_some())
                        && let Err(storage) = self.store.patch(uid, patch)
                    {
                        error.details = Some(
                            json!({"hardware":error.details,"storage":storage}),
                        );
                    }
                }
                return Err(error);
            }
        };
        if let Some(uid) = persist {
            let patch = match &result {
                CommandResult::Dial(dial) => RecordPatch {
                    metadata: dial.metadata_fields.clone(),
                    easing: dial.easing,
                    ..Default::default()
                },
                CommandResult::Easing(easing) => RecordPatch {
                    easing: Some(*easing),
                    ..Default::default()
                },
                _ => {
                    let easing = match self
                        .controller
                        .execute(Command::EasingGet { uid }, self.timeout)
                        .map_err(hardware)?
                    {
                        CommandResult::Easing(easing) => easing,
                        _ => {
                            return Err(validation(
                                "hardware returned no easing configuration",
                            ));
                        }
                    };
                    RecordPatch {
                        easing: Some(easing),
                        ..Default::default()
                    }
                }
            };
            self.store.patch(uid, patch).map_err(|mut error| { error.details = Some(json!({"hardware_applied": true, "durable": false, "result": result})); error })?;
        }
        match result {
            CommandResult::Dial(dial) => self.detail(*dial),
            CommandResult::Dials(dials) => {
                let dials = dials
                    .into_iter()
                    .map(|d| self.detail(d))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(json!({"count":dials.len(), "dials":dials}))
            }
            other => value(other),
        }
    }
    pub fn upload(
        &self,
        uid: DialUid,
        source: Vec<u8>,
        force: bool,
    ) -> Result<Value, RpcError> {
        self.live(uid)?;
        if source.len() > MAX_SOURCE_BYTES {
            return Err(validation("image source exceeds 4 MiB"));
        }
        // Only publication/admission of uploads is serialized; snapshots and all unrelated requests remain independent.
        let _upload = self.uploads.try_lock().map_err(|_| RpcError {
            code: "overloaded".into(),
            message: "another image publication/admission is in progress"
                .into(),
            details: None,
        })?;
        let existing = self.store.image(uid)?;
        let (saved, changed) = if let Some(saved) =
            existing.filter(|i| i.source.as_slice() == source.as_slice())
        {
            if force {
                self.store
                    .publish_image(uid, source, saved.prepared, true)?
            }
            else {
                (saved, false)
            }
        }
        else {
            let prepared = image::prepare(&source).map_err(hardware)?;
            self.store.publish_image(uid, source, prepared, force)?
        };
        if !changed
            && self
                .live(uid)?
                .image_delivery
                .as_ref()
                .is_some_and(|d| d.status == DeliveryStatus::Delivered)
        {
            return Ok(
                json!({"uid":uid,"exists":true,"crc32":format!("{:08x}",saved.crc),"skipped":true,"status":"delivered"}),
            );
        }
        let generation = self.controller.admit(uid, Update::Image(saved.prepared), None).map_err(|error| {
            RpcError { code:error.code().into(),message:error.to_string(),details:Some(json!({"source_persisted":true,"admission_failed":true,"error":error})) }
        })?;
        Ok(
            json!({"uid":uid,"generation":generation,"status":"accepted","source_generation":saved.generation,
            "exists":true,"crc32":format!("{:08x}",saved.crc),"skipped":false}),
        )
    }
    pub fn startup(
        &self,
        provision: Option<Duration>,
        timeout: Duration,
    ) -> Result<(), RpcError> {
        self.startup_interruptible(provision, timeout, &AtomicBool::new(false))
    }
    /// Dials that lost power wait unaddressed until provisioned, and a rescan
    /// cannot find them. The hub's own dial is always online, so the bus is never
    /// empty: provisioning runs whenever enabled, not only on an empty bus.
    /// `provision` is the longest provisioning may take, `None` to skip it;
    /// `timeout` bounds the whole startup, provisioning included.
    pub fn startup_interruptible(
        &self,
        provision: Option<Duration>,
        timeout: Duration,
        stop: &AtomicBool,
    ) -> Result<(), RpcError> {
        let deadline = Instant::now() + timeout;
        self.startup_budget(deadline, stop)?;
        if let Some(limit) = provision {
            self.controller
                .execute(
                    Command::Provision,
                    startup_bound(deadline, stop, limit)?,
                )
                .map_err(hardware)?;
        }
        let dials = self.controller.snapshot();
        if dials.is_empty() {
            return Err(RpcError {
                code: "empty_bus".into(),
                message: "hub reports no dials".into(),
                details: None,
            });
        }
        let mut blank = None;
        for dial in dials {
            self.startup_budget(deadline, stop)?;
            let uid = dial.uid;
            let stored = self.store.record(uid)?;
            if let Some(easing) = stored.as_ref().and_then(|r| r.easing) {
                for (target, step, period) in [
                    (
                        EasingTarget::Needle,
                        easing.needle_step,
                        easing.needle_period,
                    ),
                    (
                        EasingTarget::Backlight,
                        easing.backlight_step,
                        easing.backlight_period,
                    ),
                ] {
                    self.controller
                        .execute(
                            Command::EasingSet {
                                uid,
                                target,
                                step: Some(step),
                                period: Some(period),
                            },
                            self.startup_budget(deadline, stop)?,
                        )
                        .map_err(hardware)?;
                }
            }
            let refreshed = self
                .controller
                .execute(
                    Command::Reload { uid },
                    self.startup_budget(deadline, stop)?,
                )
                .map_err(hardware)?;
            if let CommandResult::Dial(snapshot) = refreshed {
                self.store.patch(
                    uid,
                    RecordPatch {
                        metadata: snapshot.metadata_fields,
                        easing: snapshot.easing,
                        ..Default::default()
                    },
                )?;
            }
            else {
                return Err(validation(
                    "reload did not return a live dial snapshot",
                ));
            }
            let source = match self.store.image(uid)? {
                Some(saved) => saved.prepared,
                None => {
                    if blank.is_none() {
                        blank = Some(
                            image::prepare(
                                &image::blank_source().map_err(hardware)?,
                            )
                            .map_err(hardware)?,
                        );
                    }
                    blank
                        .as_ref()
                        .ok_or_else(|| validation("blank image unavailable"))?
                        .clone()
                }
            };
            for update in [
                Update::Value(percent!(0)),
                Update::Backlight(Rgb::default()),
                Update::Image(source),
            ] {
                self.startup_budget(deadline, stop)?;
                let generation = self
                    .controller
                    .admit(uid, update, None)
                    .map_err(hardware)?;
                let delivery_deadline =
                    Instant::now() + self.startup_budget(deadline, stop)?;
                loop {
                    self.startup_budget(deadline, stop)?;
                    let remaining = remaining(delivery_deadline)?;
                    let delivery = self
                        .controller
                        .delivery(generation)
                        .map_err(hardware)?;
                    if delivery.status != DeliveryStatus::Accepted {
                        require_delivery(
                            &self.controller,
                            generation,
                            remaining,
                        )?;
                        break;
                    }
                    std::thread::sleep(
                        remaining.min(Duration::from_millis(20)),
                    );
                }
            }
        }
        Ok(())
    }
    fn startup_budget(
        &self,
        deadline: Instant,
        stop: &AtomicBool,
    ) -> Result<Duration, RpcError> {
        startup_bound(deadline, stop, self.timeout)
    }
}
/// What is left of the startup `deadline`, at most `limit`.
fn startup_bound(
    deadline: Instant,
    stop: &AtomicBool,
    limit: Duration,
) -> Result<Duration, RpcError> {
    if stop.load(Ordering::Acquire) {
        return Err(hardware(crate::serial::Error::Shutdown));
    }
    Ok(remaining(deadline)?.min(limit))
}
fn remaining(deadline: Instant) -> Result<Duration, RpcError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| hardware(crate::serial::Error::DeadlineExceeded))
}
pub(crate) fn require_delivery(
    controller: &Controller,
    generation: DeliveryGeneration,
    timeout: Duration,
) -> Result<Value, RpcError> {
    let delivery = controller.wait(generation, timeout).map_err(hardware)?;
    match delivery.status {
        DeliveryStatus::Delivered => value(delivery),
        DeliveryStatus::Failed => {
            Err(delivery.error.map(hardware).unwrap_or_else(|| RpcError {
                code: "delivery_failure".into(),
                message: "delivery failed".into(),
                details: Some(json!({"generation":generation})),
            }))
        }
        DeliveryStatus::Superseded => Err(RpcError {
            code: "superseded".into(),
            message: "requested generation was superseded".into(),
            details: Some(json!({"generation":generation})),
        }),
        DeliveryStatus::Accepted => {
            Err(hardware(crate::serial::Error::DeadlineExceeded))
        }
    }
}
