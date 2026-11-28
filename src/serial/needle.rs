use crate::serial::protocol::HubCommand as Hub;

#[typekin::int(domain = 0..=100, error = PercentError, with = [serde, display])]
pub struct Percent(u8);

#[typekin::int(with = [serde])]
pub struct RawDialValue(u16);

#[typekin::int(with = [serde])]
pub struct CalibrationValue(u32);

pub(crate) fn write_percent(
    tx: &mut crate::serial::transport::Transactions,
    index: crate::serial::device::DialIndex,
    value: Percent,
    deadline: std::time::Instant,
) -> Result<(), crate::serial::Error> {
    tx.ack(
        Hub::Percent,
        crate::serial::protocol::KEY_VALUE,
        &[
            index.raw(),
            value.raw(),
        ],
        deadline,
    )
}
pub(crate) fn write_raw(
    tx: &mut crate::serial::transport::Transactions,
    index: crate::serial::device::DialIndex,
    value: RawDialValue,
    deadline: std::time::Instant,
) -> Result<(), crate::serial::Error> {
    let bytes = value.to_be_bytes();
    tx.ack(
        Hub::Raw,
        crate::serial::protocol::KEY_VALUE,
        &[
            index.raw(),
            bytes[0],
            bytes[1],
        ],
        deadline,
    )
}
pub(crate) fn calibrate(
    tx: &mut crate::serial::transport::Transactions,
    index: crate::serial::device::DialIndex,
    value: CalibrationValue,
    half: bool,
    deadline: std::time::Instant,
) -> Result<(), crate::serial::Error> {
    tx.ack(
        if half {
            Hub::CalibrateHalf
        }
        else {
            Hub::CalibrateMax
        },
        crate::serial::protocol::KEY_VALUE,
        &crate::serial::protocol::indexed_u32(index, value.raw()),
        deadline,
    )
}
