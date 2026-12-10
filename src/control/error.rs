use std::{
    fmt,
    io,
};

use serde::{
    Deserialize,
    Serialize,
};
use serde_json::Value;

/// One command for the hub: an operation name and its JSON arguments, as
/// `service::parse` reads them.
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

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RpcError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

impl RpcError {
    pub fn new(
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            details: None,
        }
    }
    pub fn validation(message: impl Into<String>) -> Self {
        Self::new("validation", message)
    }
    pub fn io(error: io::Error) -> Self {
        let code = match error.kind() {
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => {
                "deadline_exceeded"
            }
            io::ErrorKind::UnexpectedEof => "truncated",
            io::ErrorKind::ConnectionReset
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionAborted => "disconnected",
            _ => "transport_unavailable",
        };
        Self::new(code, error.to_string())
    }
}
impl fmt::Display for RpcError {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for RpcError {}
impl From<io::Error> for RpcError {
    fn from(error: io::Error) -> Self {
        Self::io(error)
    }
}
impl From<serde_json::Error> for RpcError {
    fn from(error: serde_json::Error) -> Self {
        Self::new("malformed_json", error.to_string())
    }
}
