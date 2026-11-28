use std::fmt;
use std::io::{
    self,
    Read,
    Write,
};

use serde::{
    Deserialize,
    Serialize,
};
use serde_json::Value;

/// RPC protocol version. Unknown versions still deserialize, so the server
/// can answer them with its typed version error.
#[typekin::version(
    supported = {1},
    current = 1,
    noun = "RPC",
    with = [serde, display],
)]
pub struct RpcVersion(u16);
/// RPC correlation id: a response echoes the id of its request.
#[typekin::counter(with = [serde, display])]
pub struct RequestId(u64);
/// Id of responses no request asked for: unsolicited stream closure status
/// and errors raised before a request (and its id) was read.
pub const UNSOLICITED_ID: RequestId = RequestId::make(0);
pub const MAX_FRAME: usize = 8 * 1024 * 1024;
pub const MAX_UPLOAD: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub version: RpcVersion,
    pub id: RequestId,
    pub operation: String,
    #[serde(default)]
    pub arguments: Value,
}

impl Request {
    pub fn new(
        id: RequestId,
        operation: impl Into<String>,
        arguments: Value,
    ) -> Self {
        Self {
            version: RpcVersion::CURRENT,
            id,
            operation: operation.into(),
            arguments,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub version: RpcVersion,
    pub id: RequestId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl Response {
    pub fn success(
        id: RequestId,
        result: Value,
    ) -> Self {
        Self {
            version: RpcVersion::CURRENT,
            id,
            result: Some(result),
            error: None,
        }
    }
    pub fn failure(
        id: RequestId,
        error: RpcError,
    ) -> Self {
        Self {
            version: RpcVersion::CURRENT,
            id,
            result: None,
            error: Some(error),
        }
    }
    pub fn into_result(self) -> Result<Value, RpcError> {
        match (self.result, self.error) {
            (Some(value), None) => Ok(value),
            (None, Some(error)) => Err(error),
            _ => Err(RpcError::new(
                "malformed_response",
                "response must contain exactly one result or error",
            )),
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

pub fn read_frame<T: serde::de::DeserializeOwned>(
    reader: &mut impl Read
) -> Result<Option<T>, RpcError> {
    let mut prefix = [0; 4];
    loop {
        match reader.read(&mut prefix[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                continue;
            }
            Err(error) => return Err(error.into()),
        }
    }
    reader.read_exact(&mut prefix[1..])?;
    read_payload(reader, prefix).map(Some)
}

pub fn read_payload<T: serde::de::DeserializeOwned>(
    reader: &mut impl Read,
    prefix: [u8; 4],
) -> Result<T, RpcError> {
    let length = u32::from_be_bytes(prefix) as usize;
    if length == 0 || length > MAX_FRAME {
        return Err(RpcError::new(
            "frame_too_large",
            "frame length must be between 1 and 8 MiB",
        ));
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    Ok(serde_json::from_slice(&body)?)
}

/// Serialize directly into a capped buffer, rejecting oversized strings before
/// copying them rather than allocating an unbounded intermediate JSON document.
pub fn encode_json<T: Serialize>(
    value: &T,
    cap: usize,
) -> Result<Vec<u8>, RpcError> {
    struct Buffer {
        bytes: Vec<u8>,
        cap: usize,
        exceeded: bool,
    }
    impl Write for Buffer {
        fn write(
            &mut self,
            bytes: &[u8],
        ) -> io::Result<usize> {
            let end = self
                .bytes
                .len()
                .checked_add(bytes.len())
                .filter(|end| *end <= self.cap);
            let Some(end) = end
            else {
                self.exceeded = true;
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "JSON wire cap exceeded",
                ));
            };
            if end > self.bytes.capacity() {
                let capacity = end.next_power_of_two().min(self.cap);
                self.bytes.reserve_exact(capacity - self.bytes.len());
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut buffer = Buffer {
        bytes: Vec::with_capacity(cap.min(1024)),
        cap: cap.min(MAX_FRAME),
        exceeded: false,
    };
    if let Err(error) = serde_json::to_writer(&mut buffer, value) {
        return Err(if buffer.exceeded {
            RpcError::new("frame_too_large", "serialized JSON exceeds wire cap")
        }
        else {
            error.into()
        });
    }
    Ok(buffer.bytes)
}

pub fn write_frame<T: Serialize>(
    writer: &mut impl Write,
    value: &T,
) -> Result<(), RpcError> {
    let body = encode_json(value, MAX_FRAME)?;
    if body.is_empty() || body.len() > MAX_FRAME {
        return Err(RpcError::new(
            "frame_too_large",
            "serialized frame exceeds 8 MiB",
        ));
    }
    writer.write_all(&(body.len() as u32).to_be_bytes())?;
    writer.write_all(&body)?;
    writer.flush()?;
    Ok(())
}
