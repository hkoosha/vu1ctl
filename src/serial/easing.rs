use std::time::Duration;

use serde::{
    Deserialize,
    Serialize,
};

use crate::serial::protocol::HubCommand as Hub;

#[typekin::int(with = [serde])]
pub struct EasingStep(u32);
/// An easing period: the hub keeps it as whole milliseconds in a `u32`.
/// Fields keep a plain `Duration` and read and write it through
/// `period_millis_serde`.
#[typekin::duration(
    unit = millis,
    domain = ..=4_294_967_295,
    error = PeriodMillisError,
    with = serde,
)]
pub struct PeriodMillis(Duration);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EasingConfig {
    pub needle_step: EasingStep,
    #[serde(with = "period_millis_serde")]
    pub needle_period: Duration,
    pub backlight_step: EasingStep,
    #[serde(with = "period_millis_serde")]
    pub backlight_period: Duration,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EasingTarget {
    Needle,
    Backlight,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Behavior {
    Responsive,
    Balanced,
    Smooth,
}
impl Behavior {
    pub fn config(self) -> EasingConfig {
        let (needle, backlight) = match self {
            Self::Responsive => (20, 20),
            Self::Balanced => (5, 10),
            Self::Smooth => (1, 5),
        };
        EasingConfig {
            needle_step: EasingStep::make(needle),
            needle_period: Duration::from_millis(50),
            backlight_step: EasingStep::make(backlight),
            backlight_period: Duration::from_millis(50),
        }
    }
}
/// `period` as the hub's whole milliseconds.
pub(crate) fn period_millis(
    period: Duration
) -> Result<u32, crate::serial::Error> {
    let millis = PeriodMillis::try_make(period)
        .map_err(|e| crate::serial::Error::InvalidInput(e.to_string()))?
        .count();
    Ok(u32::try_from(millis).expect("PeriodMillis admits u32 counts only"))
}

pub(crate) fn read(
    tx: &mut crate::serial::transport::Transactions,
    index: crate::serial::device::DialIndex,
    deadline: std::time::Instant,
) -> Result<EasingConfig, crate::serial::Error> {
    let data = tx.query(Hub::Easing, &[index.raw()], deadline)?;
    if data.len() != 16 {
        return Err(crate::serial::Error::MalformedReply(
            "easing reply must contain exactly sixteen bytes".into(),
        ));
    }
    let number = |at: usize| {
        u32::from_be_bytes([
            data[at],
            data[at + 1],
            data[at + 2],
            data[at + 3],
        ])
    };
    let period = |at: usize| Duration::from_millis(u64::from(number(at)));
    Ok(EasingConfig {
        needle_step: EasingStep::make(number(0)),
        needle_period: period(4),
        backlight_step: EasingStep::make(number(8)),
        backlight_period: period(12),
    })
}
pub(crate) fn set_step(
    tx: &mut crate::serial::transport::Transactions,
    index: crate::serial::device::DialIndex,
    target: EasingTarget,
    value: EasingStep,
    deadline: std::time::Instant,
) -> Result<(), crate::serial::Error> {
    tx.ack(
        match target {
            EasingTarget::Needle => Hub::NeedleEasingStep,
            EasingTarget::Backlight => Hub::BacklightEasingStep,
        },
        crate::serial::protocol::SINGLE,
        &crate::serial::protocol::indexed_u32(index, value.raw()),
        deadline,
    )
}
pub(crate) fn set_period(
    tx: &mut crate::serial::transport::Transactions,
    index: crate::serial::device::DialIndex,
    target: EasingTarget,
    millis: u32,
    deadline: std::time::Instant,
) -> Result<(), crate::serial::Error> {
    tx.ack(
        match target {
            EasingTarget::Needle => Hub::NeedleEasingPeriod,
            EasingTarget::Backlight => Hub::BacklightEasingPeriod,
        },
        crate::serial::protocol::SINGLE,
        &crate::serial::protocol::indexed_u32(index, millis),
        deadline,
    )
}
