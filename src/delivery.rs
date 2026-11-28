//! Socket request helpers shared by one-shot commands and sensor streaming.
use std::sync::atomic::{
    AtomicBool,
    Ordering,
};
use std::time::{
    Duration,
    Instant,
};

use serde::Deserialize;
use serde_json::{
    Value,
    json,
};

use crate::serial::controller::DeliveryGeneration;
use crate::server::client::Client;
use crate::server::rpc::{
    Request,
    RequestId,
    RpcError,
    RpcVersion,
};

fn error(
    code: &str,
    message: impl Into<String>,
) -> RpcError {
    RpcError::new(code, message)
}
pub fn request(
    operation: &str,
    arguments: Value,
) -> Request {
    Request {
        version: RpcVersion::CURRENT,
        id: RequestId::make(1),
        operation: operation.into(),
        arguments,
    }
}

/// Sends one request and returns its result; a service error is returned as `Err` like a transport error.
pub fn send(
    client: &mut Client,
    request: Request,
) -> Result<Value, RpcError> {
    let response = client.request(request)?;
    match (response.result, response.error) {
        (Some(result), None) => Ok(result),
        (_, Some(error)) => Err(error),
        _ => Err(self::error("malformed_reply", "missing command result")),
    }
}

/// The delivery generation of an admission result; `None` when the result
/// carries none, e.g. an image the dial already shows.
pub fn generation(
    result: &Value
) -> Result<Option<DeliveryGeneration>, RpcError> {
    result.get("generation").map_or(Ok(None), |generation| {
        Option::<DeliveryGeneration>::deserialize(generation).map_err(|e| {
            error(
                "malformed_reply",
                format!("invalid delivery generation: {e}"),
            )
        })
    })
}

/// Polls `delivery.get` for an admitted generation until it is terminal or the
/// deadline passes. A timeout or interruption never claims hardware work was cancelled.
pub fn wait_delivery(
    client: &mut Client,
    result: Value,
    timeout: Duration,
    stop: &AtomicBool,
) -> Result<Value, RpcError> {
    let Some(generation) = self::generation(&result)?
    else {
        return Ok(result);
    };
    let deadline = Instant::now() + timeout;
    loop {
        if stop.load(Ordering::Acquire) {
            return Err(RpcError {code:"interrupted".into(),message:"delivery wait interrupted; queued hardware work was not cancelled".into(),details:Some(json!({"generation":generation}))});
        }
        let remaining=deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()).ok_or_else(||error("deadline_exceeded","delivery wait expired; queued hardware work was not cancelled"))?;
        client.set_timeout(remaining)?;
        let delivery = send(
            client,
            request("delivery.get", json!({"generation":generation})),
        )?;
        match delivery.get("status").and_then(Value::as_str) {
            Some("delivered") => {
                return Ok(json!({"admission":result,"delivery":delivery}));
            }
            Some("failed") => {
                return Err(RpcError {
                    code: "delivery_failure".into(),
                    message: format!("generation {generation} failed"),
                    details: Some(delivery),
                });
            }
            Some("superseded") => {
                return Err(error(
                    "superseded",
                    format!("generation {generation} was superseded"),
                ));
            }
            Some("accepted") => {}
            _ => {
                return Err(error(
                    "malformed_reply",
                    "invalid delivery status",
                ));
            }
        }
        let remaining=deadline.checked_duration_since(Instant::now()).ok_or_else(||error("deadline_exceeded","delivery wait expired; queued hardware work was not cancelled"))?;
        std::thread::sleep(remaining.min(Duration::from_millis(20)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_is_typed_and_optional() {
        assert_eq!(generation(&json!({})).unwrap(), None);
        assert_eq!(generation(&json!({"generation": null})).unwrap(), None);
        assert_eq!(
            generation(&json!({"generation": 7}))
                .unwrap()
                .map(DeliveryGeneration::raw),
            Some(7)
        );
        for invalid in [
            json!(0),
            json!(-1),
            json!("7"),
        ] {
            assert_eq!(
                generation(&json!({"generation": invalid}))
                    .unwrap_err()
                    .code,
                "malformed_reply"
            );
        }
    }
}
