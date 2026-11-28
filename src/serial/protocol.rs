use crate::serial::backlight::{
    ColorChannel,
    Rgb,
};
use crate::serial::device::DialIndex;
use crate::serial::{
    Error,
    HubStatusCode,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub(crate) enum DataType {
    None = 1,
    Single = 2,
    Multiple = 3,
    KeyValue = 4,
    Status = 5,
}
impl DataType {
    fn decode(raw: u8) -> Result<Self, Error> {
        match raw {
            1 => Ok(Self::None),
            2 => Ok(Self::Single),
            3 => Ok(Self::Multiple),
            4 => Ok(Self::KeyValue),
            5 => Ok(Self::Status),
            _ => Err(Error::MalformedReply(format!("unknown data type {raw}"))),
        }
    }
}
pub(crate) const NONE: DataType = DataType::None;
pub(crate) const SINGLE: DataType = DataType::Single;
pub(crate) const MULTIPLE: DataType = DataType::Multiple;
pub(crate) const KEY_VALUE: DataType = DataType::KeyValue;
pub(crate) const STATUS: DataType = DataType::Status;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub(crate) enum HubCommand {
    Raw = 0x01,
    Percent = 0x03,
    CalibrateMax = 0x05,
    CalibrateHalf = 0x06,
    Devices = 0x07,
    Provision = 0x08,
    Reset = 0x09,
    Power = 0x0a,
    Uid = 0x0b,
    Rescan = 0x0c,
    DisplayClear = 0x0d,
    DisplayOrigin = 0x0e,
    ImageData = 0x0f,
    DisplayShow = 0x10,
    RxBuffer = 0x11,
    Backlight = 0x13,
    NeedleEasingStep = 0x14,
    NeedleEasingPeriod = 0x15,
    BacklightEasingStep = 0x16,
    BacklightEasingPeriod = 0x17,
    Easing = 0x18,
    Build = 0x19,
    Firmware = 0x20,
    Hardware = 0x21,
    Protocol = 0x22,
    I2cScan = 0xf3,
}
enum HubStatus {
    Success,
    Failure(HubStatusCode),
}
impl HubStatus {
    fn decode(hex: &[u8]) -> Result<Self, Error> {
        let mut code = 0u32;
        for pair in hex.as_chunks::<2>().0 {
            code = (code << 8) | u32::from(hex_byte(pair)?);
        }
        Ok(HubStatusCode::try_make(code).map_or(Self::Success, Self::Failure))
    }
}
pub(crate) const IMAGE_CHUNK: usize = 1000;

/// Public RGB requests are eight-bit; VU1 firmware accepts percentage channels,
/// so each channel's 0–255 maps onto 0–100, rounding half away from zero.
/// ACK confirms this quantized request, not measured brightness.
#[typekin::int(domain = 0..=100, friend = _(ColorChannel) -> Rescale)]
struct WireChannelPercent(u8);
/// The backlight command's fifth byte is a white channel that VU1 dials do not
/// light. Only the five-byte form is known to be accepted, so it is always sent,
/// at its maximum.
const WHITE_WIRE: WireChannelPercent = WireChannelPercent::MAX;
pub(crate) fn color_payload(
    index: DialIndex,
    color: Rgb,
) -> [u8; 5] {
    [
        index.raw(),
        WireChannelPercent::rescale(color.red).raw(),
        WireChannelPercent::rescale(color.green).raw(),
        WireChannelPercent::rescale(color.blue).raw(),
        WHITE_WIRE.raw(),
    ]
}

pub(crate) fn indexed_u32(
    index: DialIndex,
    value: u32,
) -> [u8; 5] {
    let bytes = value.to_be_bytes();
    [
        index.raw(),
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
    ]
}

#[derive(Debug)]
pub(crate) struct Reply {
    pub data_type: DataType,
}

fn nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}
fn hex_byte(bytes: &[u8]) -> Result<u8, Error> {
    nibble(bytes[0])
        .and_then(|a| nibble(bytes[1]).map(|b| a * 16 + b))
        .ok_or_else(|| Error::MalformedReply("non-hexadecimal frame".into()))
}
fn push_hex(
    buffer: &mut Vec<u8>,
    value: u8,
) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    buffer.push(HEX[usize::from(value >> 4)]);
    buffer.push(HEX[usize::from(value & 15)]);
}
pub(crate) fn encode(
    buffer: &mut Vec<u8>,
    command: HubCommand,
    data_type: DataType,
    payload: &[u8],
    cap: usize,
) -> Result<(), Error> {
    if payload.len() > cap || payload.len() > usize::from(u16::MAX) {
        return Err(Error::InvalidInput(
            "serial payload exceeds bounded capacity".into(),
        ));
    }
    buffer.clear();
    buffer.push(b'>');
    push_hex(buffer, command as u8);
    push_hex(buffer, data_type as u8);
    for byte in (payload.len() as u16).to_be_bytes() {
        push_hex(buffer, byte);
    }
    for &byte in payload {
        push_hex(buffer, byte);
    }
    buffer.extend_from_slice(b"\r\n");
    Ok(())
}

pub(crate) fn parse(
    line: &[u8],
    expected: HubCommand,
    cap: crate::serial::controller::ReplyPayloadLimit,
    payload: &mut Vec<u8>,
) -> Result<Option<Reply>, Error> {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    if line.first() != Some(&b'<') {
        return Ok(None);
    }
    if line.len() < 3 {
        return Err(Error::MalformedReply("truncated command echo".into()));
    }
    let command = hex_byte(&line[1..3])?;
    if command != expected as u8 {
        return Ok(None);
    }
    if line.len() < 9 {
        return Err(Error::MalformedReply("truncated frame header".into()));
    }
    let data_type = DataType::decode(hex_byte(&line[3..5])?)?;
    let len = usize::from(u16::from_be_bytes([
        hex_byte(&line[5..7])?,
        hex_byte(&line[7..9])?,
    ]));
    if len > cap || line.len() != 9 + len * 2 {
        return Err(Error::MalformedReply(
            "declared payload length does not match bounded frame".into(),
        ));
    }
    if data_type == NONE && len != 0 {
        return Err(Error::MalformedReply(
            "none-type reply must have an empty payload".into(),
        ));
    }
    payload.clear();
    if data_type == STATUS {
        // Captured VU1 replies use four-byte status; generated constants are u16.
        if len != 2 && len != 4 {
            return Err(Error::MalformedReply(
                "status must contain two or four bytes".into(),
            ));
        }
        if let HubStatus::Failure(code) = HubStatus::decode(&line[9..])? {
            return Err(Error::HubStatus(code));
        }
    }
    else {
        for pair in line[9..].as_chunks::<2>().0 {
            payload.push(hex_byte(pair)?);
        }
    }
    Ok(Some(Reply { data_type }))
}

pub(crate) fn ack(reply: Reply) -> Result<(), Error> {
    if reply.data_type != STATUS {
        return Err(Error::MalformedReply(
            "command requires a status ACK".into(),
        ));
    }
    Ok(())
}
