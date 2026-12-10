//! Delivery of needle, backlight and background updates to the hub.
use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::control::error::CommandError;
use crate::control::operation::hardware;
use crate::control::target::Target;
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

/// An embedded controller that owns the hub's serial port for the whole run.
pub struct Output {
    controller: Controller,
    timeout: Duration,
}

impl Output {
    /// Opens the port.
    pub fn open(
        target: Target,
        timeout: Duration,
    ) -> Result<Self, CommandError> {
        let controller = Controller::open(
            target.port(),
            ControllerConfig {
                operation_timeout: timeout,
                ..Default::default()
            },
        )
        .map_err(hardware)?;
        Ok(Self {
            controller,
            timeout,
        })
    }
    /// UIDs of the dials that are online now.
    pub fn online(&self) -> BTreeSet<DialUid> {
        self.listed().into_iter().map(|(_, uid)| uid).collect()
    }
    /// The online dials with their bus index, lowest index first.
    pub fn listed(&self) -> Vec<(DialIndex, DialUid)> {
        let mut listed: Vec<_> = self
            .controller
            .snapshot()
            .into_iter()
            .map(|dial| (dial.index, dial.uid))
            .collect();
        listed.sort();
        listed
    }
    /// Brings missing dials back: a rescan cannot find dials that lost their
    /// bus address, provisioning can. `stop` ends the wait at once; closing
    /// the output then stops the provisioning before its next hub command.
    pub fn provision(
        &self,
        stop: &AtomicBool,
    ) -> Result<(), CommandError> {
        self.controller
            .execute_until(Command::Provision, self.timeout, stop)
            .map(|_| ())
            .map_err(hardware)
    }
    /// Admits a needle update and returns its generation.
    pub fn set_value(
        &self,
        uid: DialUid,
        value: Percent,
    ) -> Result<DeliveryGeneration, CommandError> {
        self.controller
            .admit(uid, Update::Value(value), None)
            .map_err(hardware)
    }
    /// Admits a backlight update and returns its generation.
    pub fn set_backlight(
        &self,
        uid: DialUid,
        color: Rgb,
    ) -> Result<DeliveryGeneration, CommandError> {
        self.controller
            .admit(uid, Update::Backlight(color), None)
            .map_err(hardware)
    }
    /// Admits a background image (PNG source bytes) and returns its generation.
    pub fn set_image(
        &self,
        uid: DialUid,
        png: &[u8],
    ) -> Result<DeliveryGeneration, CommandError> {
        let prepared = crate::serial::image::prepare(png).map_err(hardware)?;
        self.controller
            .admit(uid, Update::Image(prepared), None)
            .map_err(hardware)
    }
    /// Waits until an admitted generation is delivered; failure, supersession and timeout are errors.
    pub fn wait(
        &self,
        generation: DeliveryGeneration,
        timeout: Duration,
    ) -> Result<(), CommandError> {
        let delivery = self
            .controller
            .wait(generation, timeout)
            .map_err(hardware)?;
        match delivery.status {
            DeliveryStatus::Delivered => Ok(()),
            DeliveryStatus::Failed => {
                Err(delivery.error.map(hardware).unwrap_or_else(|| {
                    CommandError::new(
                        "delivery_failure",
                        format!("generation {generation} failed"),
                    )
                }))
            }
            DeliveryStatus::Superseded => Err(CommandError::new(
                "superseded",
                format!("generation {generation} was superseded"),
            )),
            DeliveryStatus::Accepted => Err(CommandError::new(
                "deadline_exceeded",
                "delivery wait expired; queued hardware work was not cancelled",
            )),
        }
    }
    /// Releases the port, shutting the controller down without zeroing dials.
    pub fn close(self) -> Result<(), CommandError> {
        self.controller
            .shutdown(false, self.timeout)
            .map_err(hardware)
    }
}
