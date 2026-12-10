use std::io::{
    BufRead,
    Read,
};
use std::sync::atomic::AtomicBool;
use std::time::{
    Duration,
    Instant,
};

use serde_json::{
    Value,
    json,
};

use crate::control::error::CommandError;
use crate::control::operation::{
    self,
    Operation,
    hardware,
    require_delivery,
    validation,
    value,
};
use crate::serial::backlight::{
    Channel,
    ColorChannel,
};
use crate::serial::controller::{
    CommandResult,
    Controller,
    ControllerConfig,
    Update,
};
use crate::serial::device::DialUid;
use crate::serial::image;
use crate::serial::needle::Percent;
use crate::serial::transport::SerialPortPath;

/// One command for the hub: an operation name and its JSON arguments, as
/// `operation::parse` reads them.
#[derive(Clone, Debug)]
pub struct Request {
    pub operation: String,
    pub arguments: Value,
}

impl Request {
    pub fn new(
        operation: impl Into<String>,
        arguments: Value,
    ) -> Self {
        Self {
            operation: operation.into(),
            arguments,
        }
    }
}

/// What a stdin stream drives: the needle or one backlight channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Needle,
    Red,
    Green,
    Blue,
}

/// Fails unless `request` names a known operation with valid arguments.
pub fn validate(request: &Request) -> Result<(), CommandError> {
    parse(request).map(|_| ())
}
fn parse(request: &Request) -> Result<Operation, CommandError> {
    let operation = operation::parse(&request.operation, &request.arguments)?;
    match &operation {
        Operation::Reset(_, updates) if updates.is_empty() => Err(validation(
            "dial reset requires explicit --value, RGB channels (omitted channels are zero), or --image",
        )),
        _ => Ok(operation),
    }
}
/// Runs one request over its own serial session. `stop` interrupts a hardware
/// command's wait; shutting the session down then stops a provisioning before
/// its next hub command.
pub fn execute(
    port: &SerialPortPath,
    request: Request,
    timeout: Duration,
    stop: &AtomicBool,
) -> Result<Value, CommandError> {
    let operation = parse(&request)?;
    let controller = Controller::open(
        port,
        ControllerConfig {
            operation_timeout: timeout,
            ..Default::default()
        },
    )
    .map_err(hardware)?;
    let result = dispatch(&controller, operation, timeout, stop);
    let cleanup = controller.shutdown(false, timeout).map_err(hardware);
    finish(result, cleanup)
}
/// One dial's result in a run over every dial.
pub type DialOutcome = (DialUid, Result<Value, CommandError>);
/// Runs one request per online dial over a single serial session. Each dial's
/// failure is returned with it; only opening and closing the port fail the call.
pub fn execute_each(
    port: &SerialPortPath,
    request: impl Fn(DialUid) -> Result<Request, CommandError>,
    timeout: Duration,
    stop: &AtomicBool,
) -> Result<Vec<DialOutcome>, CommandError> {
    let controller = Controller::open(
        port,
        ControllerConfig {
            operation_timeout: timeout,
            ..Default::default()
        },
    )
    .map_err(hardware)?;
    let outcomes = controller
        .snapshot()
        .into_iter()
        .map(|dial| {
            (
                dial.uid,
                request(dial.uid)
                    .and_then(|request| parse(&request))
                    .and_then(|operation| {
                        dispatch(&controller, operation, timeout, stop)
                    }),
            )
        })
        .collect();
    controller.shutdown(false, timeout).map_err(hardware)?;
    Ok(outcomes)
}
fn finish(
    result: Result<Value, CommandError>,
    cleanup: Result<(), CommandError>,
) -> Result<Value, CommandError> {
    match (result, cleanup) {
        (Ok(result), Ok(())) => Ok(result),
        (Err(error), Ok(())) | (Ok(_), Err(error)) => Err(error),
        (Err(mut error), Err(cleanup)) => {
            error.details =
                Some(json!({"operation":error.details,"cleanup":cleanup}));
            Err(error)
        }
    }
}
fn live(
    controller: &Controller,
    uid: DialUid,
) -> Result<Value, CommandError> {
    let dial = controller
        .snapshot()
        .into_iter()
        .find(|dial| dial.uid == uid)
        .ok_or_else(|| hardware(crate::serial::Error::UnknownDevice(uid)))?;
    let mut result = value(&dial)?;
    if let Some(object) = result.as_object_mut() {
        object.insert("hub_attached".into(), json!(dial.index == 0));
    }
    Ok(result)
}
fn dispatch(
    controller: &Controller,
    operation: Operation,
    timeout: Duration,
    stop: &AtomicBool,
) -> Result<Value, CommandError> {
    match operation {
        Operation::Hardware(command) => {
            let deadline = Instant::now() + timeout;
            let result = controller
                .execute_until(command, timeout, stop)
                .map_err(hardware)?;
            // Commands such as successful rediscovery/reset/power-on may re-arm cached fields.
            for dial in controller.snapshot() {
                for delivery in [
                    dial.value_delivery,
                    dial.backlight_delivery,
                    dial.image_delivery,
                ]
                .into_iter()
                .flatten()
                {
                    if delivery.status
                        == crate::serial::controller::DeliveryStatus::Accepted
                    {
                        let remaining = deadline
                            .checked_duration_since(Instant::now())
                            .ok_or_else(|| {
                                hardware(crate::serial::Error::DeadlineExceeded)
                            })?;
                        require_delivery(
                            controller,
                            delivery.generation,
                            remaining,
                        )?;
                    }
                }
            }
            match result {
                CommandResult::Dial(dial) => live(controller, dial.uid),
                CommandResult::Dials(dials) => {
                    Ok(json!({"count":dials.len(),"dials":dials}))
                }
                result => value(result),
            }
        }
        Operation::List => {
            let dials = controller.snapshot();
            Ok(json!({"count":dials.len(),"dials":dials}))
        }
        Operation::Show(uid) => {
            controller
                .execute(
                    crate::serial::controller::Command::Reload { uid },
                    timeout,
                )
                .map_err(hardware)?;
            live(controller, uid)
        }
        Operation::Set(uid, update) => {
            let generation =
                controller.admit(uid, update, None).map_err(hardware)?;
            require_delivery(controller, generation, timeout)
        }
        Operation::ImageSet(uid, source) => {
            let prepared = image::prepare(&source).map_err(hardware)?;
            let generation = controller
                .admit(uid, Update::Image(prepared), None)
                .map_err(hardware)?;
            require_delivery(controller, generation, timeout)
        }
        Operation::Reset(uid, updates) => {
            let deadline = Instant::now() + timeout;
            let mut completed = Vec::new();
            for update in updates {
                let stage = match &update {
                    Update::Value(_) => "value",
                    Update::Backlight(_) => "backlight",
                    Update::Image(_) => "image",
                    Update::Channel { .. } => "channel",
                };
                let remaining = deadline
                    .checked_duration_since(Instant::now())
                    .ok_or_else(|| {
                        hardware(crate::serial::Error::DeadlineExceeded)
                    })?;
                let result = controller
                    .admit(uid, update, None)
                    .map_err(hardware)
                    .and_then(|generation| {
                        require_delivery(controller, generation, remaining)
                    });
                match result {
                    Ok(_) => completed.push(stage),
                    Err(mut error) => {
                        error.details = Some(
                            json!({"stage":stage,"completed":completed,"cause":error.details}),
                        );
                        return Err(error);
                    }
                }
            }
            Ok(json!({"kind":"software_reapplication","completed":completed}))
        }
    }
}
/// Streams newline-separated numbers from `input` to `field` of dial `uid`,
/// holding the port throughout; the controller coalesces unsent samples.
/// Incomplete or invalid lines are errors, not zero samples.
pub fn stream_stdin(
    port: &SerialPortPath,
    uid: DialUid,
    field: Field,
    mut input: impl BufRead,
    timeout: Duration,
) -> Result<Value, CommandError> {
    let controller = Controller::open(
        port,
        ControllerConfig {
            operation_timeout: timeout,
            ..Default::default()
        },
    )
    .map_err(hardware)?;
    let result =
        stream_controller(&controller, uid, field, &mut input, timeout);
    let cleanup = controller.shutdown(false, timeout).map_err(hardware);
    finish(result, cleanup)
}
pub fn stream_controller(
    controller: &Controller,
    uid: DialUid,
    field: Field,
    input: &mut impl BufRead,
    timeout: Duration,
) -> Result<Value, CommandError> {
    let revision = controller.revision(uid).map_err(hardware)?;
    let mut line = Vec::with_capacity(32);
    let mut generation = None;
    let mut count = 0u64;
    loop {
        line.clear();
        // Bound a text line before allocating.
        let mut limited = (&mut *input).take(65);
        let read =
            limited
                .read_until(b'\n', &mut line)
                .map_err(|e| CommandError {
                    code: "input".into(),
                    message: e.to_string(),
                    details: None,
                })?;
        if read == 0 {
            break;
        }
        if line.len() > 64 || (line.len() == 65 && line.last() != Some(&b'\n'))
        {
            return Err(validation("stdin numeric line exceeds 64 bytes"));
        }
        let text = std::str::from_utf8(&line)
            .map_err(|_| {
                validation("stdin must contain decimal ASCII numbers")
            })?
            .trim_end_matches([
                '\r',
                '\n',
            ]);
        if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
            return Err(validation(
                "stdin must contain one unsigned decimal number per line",
            ));
        }
        let number: u32 = text
            .parse()
            .map_err(|_| validation("stdin numeric value overflow"))?;
        let update = match field {
            Field::Needle => Update::Value(
                Percent::try_make(
                    u8::try_from(number)
                        .map_err(|_| validation("needle must be 0..=100"))?,
                )
                .map_err(|e| validation(e.to_string()))?,
            ),
            field => {
                let channel = match field {
                    Field::Red => Channel::Red,
                    Field::Green => Channel::Green,
                    Field::Blue => Channel::Blue,
                    Field::Needle => unreachable!(),
                };
                let value =
                    ColorChannel::make(u8::try_from(number).map_err(|_| {
                        validation("RGB channel must be 0..=255")
                    })?);
                Update::Channel { channel, value }
            }
        };
        generation = Some(
            controller
                .admit(uid, update, Some(revision))
                .map_err(hardware)?,
        );
        count = count
            .checked_add(1)
            .ok_or_else(|| validation("stdin sample count overflow"))?;
    }
    let delivery = match generation {
        Some(generation) => {
            Some(require_delivery(controller, generation, timeout)?)
        }
        None => None,
    };
    Ok(json!({"samples":count,"delivery":delivery}))
}
