//! Delivery of needle, backlight and background updates to one selected target.
use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::{
    Value,
    json,
};

use crate::delivery::{
    generation,
    request,
    wait_delivery,
};
use crate::serial::backlight::Rgb;
use crate::serial::controller::{
    Command,
    Controller,
    ControllerConfig,
    DeliveryGeneration,
    DeliveryStatus,
    Update,
};
use crate::serial::device::{
    DialIndex,
    DialUid,
};
use crate::serial::needle::Percent;
use crate::server::client::Client;
use crate::server::rpc::{
    Request,
    RpcError,
};
use crate::server::stream::serial_error;
use crate::server::target::Target;

/// Where updates go: the daemon over one persistent socket, or an embedded
/// controller that owns the serial port for the whole run.
pub enum Output {
    Socket {
        target: Target,
        client: Option<Box<Client>>,
        timeout: Duration,
    },
    Direct {
        controller: Controller,
        timeout: Duration,
    },
}

impl Output {
    /// Direct targets open the port immediately; socket targets connect in `connect`.
    pub fn open(
        target: Target,
        timeout: Duration,
    ) -> Result<Self, RpcError> {
        match target {
            Target::Udp { .. } => Err(RpcError::validation(
                "UDP targets carry selected-dial streams only; needle, backlight and face updates need RPC or serial",
            )),
            Target::Serial(identity) => {
                let controller = Controller::open(
                    identity.name(),
                    ControllerConfig {
                        operation_timeout: timeout,
                        ..Default::default()
                    },
                )
                .map_err(serial_error)?;
                Ok(Self::Direct {
                    controller,
                    timeout,
                })
            }
            target => Ok(Self::Socket {
                target,
                client: None,
                timeout,
            }),
        }
    }
    pub fn direct(&self) -> bool {
        matches!(self, Self::Direct { .. })
    }
    pub fn connected(&self) -> bool {
        match self {
            Self::Socket { client, .. } => client.is_some(),
            Self::Direct { .. } => true,
        }
    }
    pub fn connect(&mut self) -> Result<(), RpcError> {
        if let Self::Socket {
            target,
            client,
            timeout,
        } = self
            && client.is_none()
        {
            *client = Some(Box::new(Client::connect(target, *timeout)?));
        }
        Ok(())
    }
    /// UIDs of the dials that are online now.
    pub fn online(&mut self) -> Result<BTreeSet<DialUid>, RpcError> {
        Ok(self.listed()?.into_iter().map(|(_, uid)| uid).collect())
    }
    /// The online dials with their bus index, lowest index first.
    pub fn listed(&mut self) -> Result<Vec<(DialIndex, DialUid)>, RpcError> {
        let mut listed = if let Self::Direct { controller, .. } = self {
            controller
                .snapshot()
                .into_iter()
                .map(|dial| (dial.index, dial.uid))
                .collect()
        }
        else {
            let result = self.call(request("dial.list", json!({})))?;
            let malformed =
                |message: &str| RpcError::new("malformed_reply", message);
            result
                .get("dials")
                .and_then(Value::as_array)
                .ok_or_else(|| malformed("dial.list returned no dial array"))?
                .iter()
                .map(|dial| {
                    let uid = dial
                        .get("uid")
                        .and_then(Value::as_str)
                        .ok_or_else(|| malformed("listed dial has no UID"))?
                        .parse::<DialUid>()
                        .map_err(|e| malformed(&e.to_string()))?;
                    let index = dial
                        .get("index")
                        .and_then(|index| DialIndex::deserialize(index).ok())
                        .ok_or_else(|| malformed("listed dial has no index"))?;
                    Ok((index, uid))
                })
                .collect::<Result<Vec<_>, RpcError>>()?
        };
        listed.sort();
        Ok(listed)
    }
    /// Direct mode brings missing dials back itself: a rescan cannot find dials
    /// that lost their bus address, provisioning can. The daemon provisions at
    /// its own startup. `stop` ends the wait at once; closing the output then
    /// stops the provisioning before its next hub command.
    pub fn provision(
        &mut self,
        stop: &AtomicBool,
    ) -> Result<(), RpcError> {
        if let Self::Direct {
            controller,
            timeout,
        } = self
        {
            controller
                .execute_until(Command::Provision, *timeout, stop)
                .map_err(serial_error)?;
        }
        Ok(())
    }
    /// Admits a needle update and returns its generation.
    pub fn set_value(
        &mut self,
        uid: DialUid,
        value: Percent,
    ) -> Result<DeliveryGeneration, RpcError> {
        if let Self::Direct { controller, .. } = self {
            return controller
                .admit(uid, Update::Value(value), None)
                .map_err(serial_error);
        }
        self.admitted(request("dial.set", json!({"uid": uid, "value": value})))
    }
    /// Admits a backlight update and returns its generation.
    pub fn set_backlight(
        &mut self,
        uid: DialUid,
        color: Rgb,
    ) -> Result<DeliveryGeneration, RpcError> {
        if let Self::Direct { controller, .. } = self {
            return controller
                .admit(uid, Update::Backlight(color), None)
                .map_err(serial_error);
        }
        self.admitted(request("dial.backlight", json!({"uid": uid, "red": color.red, "green": color.green, "blue": color.blue})))
    }
    /// Admits a background image (PNG source bytes). Returns no generation when the
    /// daemon already displays these exact bytes.
    pub fn set_image(
        &mut self,
        uid: DialUid,
        png: &[u8],
    ) -> Result<Option<DeliveryGeneration>, RpcError> {
        if let Self::Direct { controller, .. } = self {
            let prepared =
                crate::serial::image::prepare(png).map_err(serial_error)?;
            return controller
                .admit(uid, Update::Image(prepared), None)
                .map(Some)
                .map_err(serial_error);
        }
        let result = self.call(request("dial.image.set", json!({"uid": uid, "source_base64": STANDARD.encode(png), "force": false})))?;
        generation(&result)
    }
    /// Waits until an admitted generation is delivered; failure, supersession and timeout are errors.
    pub fn wait(
        &mut self,
        generation: DeliveryGeneration,
        timeout: Duration,
        stop: &AtomicBool,
    ) -> Result<(), RpcError> {
        match self {
            Self::Socket { client, .. } => {
                let client = client.as_mut().ok_or_else(|| {
                    RpcError::new("disconnected", "not connected to the daemon")
                })?;
                wait_delivery(
                    client,
                    json!({"generation": generation}),
                    timeout,
                    stop,
                )
                .map(|_| ())
            }
            Self::Direct { controller, .. } => {
                let delivery = controller
                    .wait(generation, timeout)
                    .map_err(serial_error)?;
                match delivery.status {
                    DeliveryStatus::Delivered => Ok(()),
                    DeliveryStatus::Failed => Err(delivery
                        .error
                        .map(serial_error)
                        .unwrap_or_else(|| {
                            RpcError::new(
                                "delivery_failure",
                                format!("generation {generation} failed"),
                            )
                        })),
                    DeliveryStatus::Superseded => Err(RpcError::new(
                        "superseded",
                        format!("generation {generation} was superseded"),
                    )),
                    DeliveryStatus::Accepted => Err(RpcError::new(
                        "deadline_exceeded",
                        "delivery wait expired; queued hardware work was not cancelled",
                    )),
                }
            }
        }
    }
    /// Releases the target. Direct mode shuts the controller down without zeroing dials.
    pub fn close(self) -> Result<(), RpcError> {
        match self {
            Self::Direct {
                controller,
                timeout,
            } => controller.shutdown(false, timeout).map_err(serial_error),
            Self::Socket { .. } => Ok(()),
        }
    }
    /// One socket request. A transport failure drops the connection so a later tick reconnects;
    /// a service error keeps it.
    fn call(
        &mut self,
        request: Request,
    ) -> Result<Value, RpcError> {
        let Self::Socket { client: slot, .. } = self
        else {
            return Err(RpcError::new(
                "internal",
                "socket request on a direct target",
            ));
        };
        let client = slot.as_mut().ok_or_else(|| {
            RpcError::new("disconnected", "not connected to the daemon")
        })?;
        match client.request(request) {
            Ok(response) => response.into_result(),
            Err(error) => {
                *slot = None;
                Err(error)
            }
        }
    }
    fn admitted(
        &mut self,
        request: Request,
    ) -> Result<DeliveryGeneration, RpcError> {
        generation(&self.call(request)?)?.ok_or_else(|| {
            RpcError::new("malformed_reply", "admission returned no generation")
        })
    }
}
