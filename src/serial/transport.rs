use std::io;
use std::time::{
    Duration,
    Instant,
};

use crate::serial::Error;
use crate::serial::controller::{
    DrainLimit,
    ReplyPayloadLimit,
};
use crate::serial::os::{
    self,
    SerialPorts,
    UsbId,
};
use crate::serial::protocol::{
    self,
    DataType,
    HubCommand,
    Reply,
};

/// Blocking transport injection point. Implementations must obey each supplied
/// timeout, returning TimedOut/WouldBlock on expiry; zero-length reads mean EOF.
pub trait Transport: Send {
    fn read(
        &mut self,
        buffer: &mut [u8],
        timeout: Duration,
    ) -> io::Result<usize>;
    fn write(
        &mut self,
        bytes: &[u8],
        timeout: Duration,
    ) -> io::Result<usize>;
    fn clear_input(&mut self) -> io::Result<()>;
}
impl<T: Transport + ?Sized> Transport for Box<T> {
    fn read(
        &mut self,
        buffer: &mut [u8],
        timeout: Duration,
    ) -> io::Result<usize> {
        (**self).read(buffer, timeout)
    }
    fn write(
        &mut self,
        bytes: &[u8],
        timeout: Duration,
    ) -> io::Result<usize> {
        (**self).write(bytes, timeout)
    }
    fn clear_input(&mut self) -> io::Result<()> {
        (**self).clear_input()
    }
}

/// Serial port name: non-empty, without NUL. Which names are ports is the
/// OS's call (`os::SerialPorts::parse_name`).
#[typekin::text(
    len = 1..,
    forbid = '\0',
    error = SerialPortPathError,
    with = serde,
)]
pub struct SerialPortPath(String);
const HUB_USB: UsbId = UsbId {
    vid: 0x0403,
    pid: 0x6015,
};

/// Enumerates serial ports and returns the single attached VU1 hub. Absence
/// and ambiguity are errors: this never picks one of several hubs.
pub fn find_hub_port() -> Result<SerialPortPath, Error> {
    let mut hubs = os::host().find_usb(HUB_USB)?;
    match hubs.len() {
        0 => Err(Error::PortUnavailable(
            "no VU1 hub (USB 0403:6015) found".into(),
        )),
        1 => Ok(hubs.swap_remove(0)),
        _ => Err(Error::InvalidInput(format!(
            "several VU1 hubs found ({}); select one explicitly",
            hubs.iter()
                .map(SerialPortPath::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

pub(crate) struct Transactions {
    transport: Box<dyn Transport>,
    tx: Vec<u8>,
    line: Vec<u8>,
    reply: Vec<u8>,
    read_timeout: Duration,
    command_timeout: Duration,
    write_timeout: Duration,
    resync_timeout: Duration,
    resync_quiet: Duration,
    max_payload: ReplyPayloadLimit,
    max_drain_bytes: DrainLimit,
    dirty: bool,
}
impl Transactions {
    pub(crate) fn new(
        transport: Box<dyn Transport>,
        config: &crate::serial::controller::ControllerConfig,
    ) -> Self {
        Self {
            transport,
            tx: Vec::with_capacity(2013),
            line: Vec::with_capacity(config.max_reply_bytes.raw() * 2 + 10),
            reply: Vec::with_capacity(config.max_reply_bytes.raw()),
            read_timeout: config.reply_timeout,
            command_timeout: config.command_reply_timeout,
            write_timeout: config.write_timeout,
            resync_timeout: config.resync_timeout,
            resync_quiet: config.resync_quiet,
            max_payload: config.max_reply_bytes,
            max_drain_bytes: config.max_drain_bytes,
            dirty: false,
        }
    }
    fn remaining(deadline: Instant) -> Result<Duration, Error> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            Err(Error::DeadlineExceeded)
        }
        else {
            Ok(remaining)
        }
    }
    fn io(error: io::Error) -> Error {
        match error.kind() {
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => {
                Error::DeadlineExceeded
            }
            _ => Error::Disconnected(error.to_string()),
        }
    }
    fn resync(
        &mut self,
        operation_deadline: Instant,
    ) -> Result<(), Error> {
        self.line.clear();
        if self.dirty {
            // No request IDs exist: a quiet bounded drain reduces, but cannot
            // eliminate, ambiguity from late ACKs for the same command byte.
            let end =
                operation_deadline.min(Instant::now() + self.resync_timeout);
            let mut drained = 0;
            let mut buffer = [0; 256];
            loop {
                let Ok(remaining) = Self::remaining(end)
                else {
                    tracing::debug!(
                        drained,
                        "serial input never went quiet during resynchronization"
                    );
                    return Err(Error::DeadlineExceeded);
                };
                let timeout = remaining.min(self.resync_quiet);
                match self.transport.read(&mut buffer, timeout) {
                    Ok(0) => {
                        return Err(Error::Disconnected(
                            "EOF during resynchronization".into(),
                        ));
                    }
                    Ok(n) => {
                        drained += n;
                        if drained >= self.max_drain_bytes {
                            self.transport.clear_input().map_err(Self::io)?;
                            return Err(Error::MalformedReply(
                                "stale drain limit exceeded".into(),
                            ));
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                        ) =>
                    {
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                        continue;
                    }
                    Err(e) => return Err(Self::io(e)),
                }
            }
            if drained > 0 {
                tracing::debug!(drained, "discarded stale serial input");
            }
        }
        self.transport.clear_input().map_err(Self::io)?;
        self.dirty = false;
        Ok(())
    }
    pub(crate) fn call(
        &mut self,
        command: HubCommand,
        data_type: DataType,
        payload: &[u8],
        deadline: Instant,
    ) -> Result<Reply, Error> {
        let result = self.call_inner(command, data_type, payload, deadline);
        if result
            .as_ref()
            .err()
            .is_some_and(|error| !matches!(error, Error::HubStatus(_)))
        {
            self.dirty = true;
        }
        result
    }
    fn call_inner(
        &mut self,
        command: HubCommand,
        data_type: DataType,
        payload: &[u8],
        deadline: Instant,
    ) -> Result<Reply, Error> {
        self.resync(deadline)?;
        protocol::encode(
            &mut self.tx,
            command,
            data_type,
            payload,
            protocol::IMAGE_CHUNK + 1,
        )?;
        tracing::debug!(tx=%self.tx.trim_ascii_end().escape_ascii(),"serial send");
        let write_end = deadline.min(Instant::now() + self.write_timeout);
        let mut sent = 0;
        while sent < self.tx.len() {
            match self
                .transport
                .write(&self.tx[sent..], Self::remaining(write_end)?)
            {
                Ok(0) => {
                    return Err(Error::Disconnected(
                        "zero-length serial write".into(),
                    ));
                }
                Ok(n) => sent += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(Self::io(e)),
            }
        }
        // Percent/backlight writes ACK promptly; everything else may wait on the
        // dial or on slow hub work, so it gets the longer command window.
        let window =
            if matches!(command, HubCommand::Percent | HubCommand::Backlight) {
                self.read_timeout
            }
            else {
                self.command_timeout
            };
        let reply_end = deadline.min(Instant::now() + window);
        let mut buffer = [0; 256];
        let mut received = 0usize;
        loop {
            let Ok(timeout) = Self::remaining(reply_end)
            else {
                tracing::debug!(?command,window_ms=window.as_millis() as u64,partial=%self.line.escape_ascii(),"no matching serial reply before deadline");
                return Err(Error::DeadlineExceeded);
            };
            let n = match self.transport.read(&mut buffer, timeout) {
                Ok(0) => return Err(Error::Disconnected("serial EOF".into())),
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    continue;
                }
                Err(e) => return Err(Self::io(e)),
            };
            received += n;
            if received > self.max_drain_bytes {
                return Err(Error::MalformedReply(
                    "transaction byte budget exceeded".into(),
                ));
            }
            for &byte in &buffer[..n] {
                if byte == b'\n' {
                    tracing::debug!(rx=%self.line.trim_ascii_end().escape_ascii(),"serial receive");
                    let result = protocol::parse(
                        &self.line,
                        command,
                        self.max_payload,
                        &mut self.reply,
                    );
                    self.line.clear();
                    if let Some(reply) = result? {
                        return Ok(reply);
                    }
                }
                else {
                    if self.line.len() > 9 + self.max_payload.raw() * 2 {
                        return Err(Error::MalformedReply(
                            "reply line exceeds bounded capacity".into(),
                        ));
                    }
                    self.line.push(byte);
                }
            }
        }
    }
    pub(crate) fn ack(
        &mut self,
        command: HubCommand,
        data_type: DataType,
        payload: &[u8],
        deadline: Instant,
    ) -> Result<(), Error> {
        let result =
            protocol::ack(self.call(command, data_type, payload, deadline)?);
        if result.is_err() {
            self.dirty = true;
        }
        result
    }
    pub(crate) fn payload(&self) -> &[u8] {
        &self.reply
    }
    pub(crate) fn query(
        &mut self,
        command: HubCommand,
        payload: &[u8],
        deadline: Instant,
    ) -> Result<&[u8], Error> {
        let reply = self.call(
            command,
            if payload.is_empty() {
                protocol::NONE
            }
            else {
                protocol::SINGLE
            },
            payload,
            deadline,
        )?;
        if reply.data_type != protocol::SINGLE
            && reply.data_type != protocol::MULTIPLE
        {
            return Err(Error::MalformedReply(
                "query requires single/multiple-value reply, not status ACK"
                    .into(),
            ));
        }
        Ok(self.payload())
    }
}
