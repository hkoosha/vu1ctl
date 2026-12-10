use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{
    Map,
    Value,
    json,
};

use crate::control::error::CommandError;
use crate::control::store::MAX_SOURCE_BYTES;
use crate::serial::backlight::{
    IdentifyColor,
    Rgb,
};
use crate::serial::controller::{
    Command,
    Controller,
    DeliveryGeneration,
    DeliveryStatus,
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
};

pub(crate) fn validation(message: impl Into<String>) -> CommandError {
    CommandError::validation(message)
}
pub(crate) fn hardware(error: crate::serial::Error) -> CommandError {
    CommandError {
        code: error.code().into(),
        message: error.to_string(),
        details: serde_json::to_value(error).ok(),
    }
}
pub(crate) fn value<T: Serialize>(result: T) -> Result<Value, CommandError> {
    serde_json::to_value(result).map_err(|e| CommandError {
        code: "internal".into(),
        message: e.to_string(),
        details: None,
    })
}
pub(crate) enum Operation {
    Hardware(Command),
    List,
    Show(DialUid),
    Set(DialUid, Update),
    ImageSet(DialUid, Vec<u8>),
    Reset(DialUid, Vec<Update>),
}
struct Arguments<'a>(&'a Map<String, Value>);
impl<'a> Arguments<'a> {
    fn required<T: DeserializeOwned>(
        &self,
        key: &str,
    ) -> Result<T, CommandError> {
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
    ) -> Result<Option<T>, CommandError> {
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
    ) -> Result<(), CommandError> {
        if let Some(key) = self.0.keys().find(|k| !names.contains(&k.as_str()))
        {
            return Err(validation(format!("unknown argument {key}")));
        }
        Ok(())
    }
    fn source(&self) -> Result<Vec<u8>, CommandError> {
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
) -> Result<Operation, CommandError> {
    let object = arguments
        .as_object()
        .ok_or_else(|| validation("arguments must be an object"))?;
    let a = Arguments(object);
    let keys: &[&str] = match operation {
        "hub.scan" | "hub.provision" | "hub.reset" | "hub.i2c_scan"
        | "dial.list" => &[],
        "hub.power" => &["on"],
        "dial.show" | "dial.reload" | "dial.easing.get" | "dial.rx_buffer" => {
            &["uid"]
        }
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
        ],
        "dial.reset" => &[
            "uid",
            "value",
            "red",
            "green",
            "blue",
            "source_base64",
        ],
        _ => {
            return Err(CommandError {
                code: "unknown_operation".into(),
                message: format!("unknown operation {operation}"),
                details: None,
            });
        }
    };
    a.only(keys)?;
    let uid = || a.required::<DialUid>("uid");
    let color = || -> Result<Rgb, CommandError> {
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
        "dial.image.set" => Operation::ImageSet(uid()?, a.source()?),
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
        _ => unreachable!("operation validated above"),
    })
}
pub(crate) fn require_delivery(
    controller: &Controller,
    generation: DeliveryGeneration,
    timeout: Duration,
) -> Result<Value, CommandError> {
    let delivery = controller.wait(generation, timeout).map_err(hardware)?;
    match delivery.status {
        DeliveryStatus::Delivered => value(delivery),
        DeliveryStatus::Failed => Err(delivery
            .error
            .map(hardware)
            .unwrap_or_else(|| CommandError {
                code: "delivery_failure".into(),
                message: "delivery failed".into(),
                details: Some(json!({"generation":generation})),
            })),
        DeliveryStatus::Superseded => Err(CommandError {
            code: "superseded".into(),
            message: "requested generation was superseded".into(),
            details: Some(json!({"generation":generation})),
        }),
        DeliveryStatus::Accepted => {
            Err(hardware(crate::serial::Error::DeadlineExceeded))
        }
    }
}
