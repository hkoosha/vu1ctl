pub mod backlight;
pub mod controller;
pub mod device;
pub mod easing;
pub mod image;
pub mod needle;
pub mod os;
mod protocol;
pub mod transport;

pub use controller::{
    Command,
    CommandResult,
    Controller,
    ControllerConfig,
    ControllerHealth,
    Delivery,
    DeliveryStatus,
    DialSnapshot,
    Update,
};

/// Nonzero status reported by the hub; zero is success and never an error.
#[typekin::nominal(
    domain = 1..,
    error = HubStatusCodeError,
    with = [serde, fmt_hex_lower, display],
)]
pub struct HubStatusCode(u32);

#[derive(
    Clone,
    Debug,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    thiserror::Error,
)]
#[serde(tag = "code", content = "details", rename_all = "snake_case")]
pub enum Error {
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("serial port unavailable: {0}")]
    PortUnavailable(String),
    #[error("serial port busy: {0}")]
    PortBusy(String),
    #[error("serial disconnected: {0}")]
    Disconnected(String),
    #[error("deadline exceeded")]
    DeadlineExceeded,
    #[error("malformed hub reply: {0}")]
    MalformedReply(String),
    #[error("hub status 0x{0:08x}")]
    HubStatus(HubStatusCode),
    #[error("unknown dial {0}")]
    UnknownDevice(device::DialUid),
    #[error("offline dial {0}")]
    OfflineDevice(device::DialUid),
    #[error("bounded command queue is full")]
    Overloaded,
    #[error("delivery failed: {0}")]
    DeliveryFailure(String),
    #[error("{stage} failed after {completed:?}: {source}")]
    Stage {
        stage: String,
        completed: Vec<String>,
        source: Box<Error>,
    },
    #[error("controller is shut down")]
    Shutdown,
    #[error(
        "interrupted while waiting; the hub work in flight was not cancelled"
    )]
    Interrupted,
}
impl Error {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidInput(_) => "invalid_input",
            Self::PortUnavailable(_) => "port_unavailable",
            Self::PortBusy(_) => "port_busy",
            Self::Disconnected(_) => "disconnected",
            Self::DeadlineExceeded => "deadline_exceeded",
            Self::MalformedReply(_) => "malformed_reply",
            Self::HubStatus(_) => "hub_status",
            Self::UnknownDevice(_) => "unknown_device",
            Self::OfflineDevice(_) => "offline_device",
            Self::Overloaded => "overloaded",
            Self::DeliveryFailure(_) => "delivery_failure",
            Self::Stage { .. } => "stage",
            Self::Shutdown => "shutdown",
            Self::Interrupted => "interrupted",
        }
    }
}
