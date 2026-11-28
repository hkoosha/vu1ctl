use serde::{
    Deserialize,
    Serialize,
};

use crate::serial::protocol::HubCommand as Hub;

#[typekin::int(with = [serde])]
#[derive(Default)]
pub struct ColorChannel(u8);

#[derive(
    Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize,
)]
#[serde(deny_unknown_fields)]
pub struct Rgb {
    pub red: ColorChannel,
    pub green: ColorChannel,
    pub blue: ColorChannel,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    Red,
    Green,
    Blue,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentifyColor {
    Red,
    Green,
    Blue,
    Off,
}

impl Rgb {
    pub fn with_channel(
        mut self,
        channel: Channel,
        value: ColorChannel,
    ) -> Self {
        match channel {
            Channel::Red => self.red = value,
            Channel::Green => self.green = value,
            Channel::Blue => self.blue = value,
        }
        self
    }
    pub fn identify(color: IdentifyColor) -> Self {
        let mut value = Self::default();
        let full = ColorChannel::make(255);
        match color {
            IdentifyColor::Red => value.red = full,
            IdentifyColor::Green => value.green = full,
            IdentifyColor::Blue => value.blue = full,
            IdentifyColor::Off => {}
        }
        value
    }
}

pub(crate) fn write(
    tx: &mut crate::serial::transport::Transactions,
    index: crate::serial::device::DialIndex,
    color: Rgb,
    deadline: std::time::Instant,
) -> Result<(), crate::serial::Error> {
    tx.ack(
        Hub::Backlight,
        crate::serial::protocol::MULTIPLE,
        &crate::serial::protocol::color_payload(index, color),
        deadline,
    )
}
