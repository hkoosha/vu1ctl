use std::collections::BTreeMap;
use std::io::{
    self,
    BufRead,
    BufReader,
    Read,
    Write,
};
use std::net::{
    Shutdown,
    TcpStream,
    ToSocketAddrs,
    UdpSocket,
};
use std::str::FromStr;
use std::sync::atomic::{
    AtomicBool,
    AtomicUsize,
    Ordering,
};
use std::sync::{
    Arc,
    mpsc,
};
use std::thread;
use std::time::{
    Duration,
    Instant,
};

use serde_json::{
    Value,
    json,
};

use crate::server::config::ConfigMillis;
use crate::server::http::{
    self,
    HeaderName,
    HeaderValue,
    HttpStatus,
    http_status,
};
use crate::server::os::{
    self,
    LocalSockets,
    LocalStream,
    Stdin,
};
use crate::server::rpc::{
    self,
    MAX_FRAME,
    Request,
    RequestId,
    Response,
    RpcError,
};
use crate::server::stream::{
    Agreement,
    Delimiter,
    SampleValue,
    Selection,
};
use crate::server::target::{
    Host,
    Port,
    Target,
};
use crate::server::udp::MAX_DATAGRAM;

static INPUT_WORKERS: AtomicUsize = AtomicUsize::new(0);
const MAX_INPUT_WORKERS: usize = 16;
/// Id of a stream's `stream.open` request; its status requests count up
/// from `FIRST_STATUS_ID`.
const OPEN_ID: RequestId = RequestId::make(1);
const FIRST_STATUS_ID: RequestId = RequestId::make(2);
enum Wire {
    Tcp(TcpStream),
    Local(Box<dyn LocalStream>),
    #[cfg(feature = "tls")]
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}
impl Read for Wire {
    fn read(
        &mut self,
        bytes: &mut [u8],
    ) -> io::Result<usize> {
        match self {
            Self::Tcp(io) => io.read(bytes),
            Self::Local(io) => io.read(bytes),
            #[cfg(feature = "tls")]
            Self::Tls(io) => io.read(bytes),
        }
    }
}
impl Write for Wire {
    fn write(
        &mut self,
        bytes: &[u8],
    ) -> io::Result<usize> {
        match self {
            Self::Tcp(io) => io.write(bytes),
            Self::Local(io) => io.write(bytes),
            #[cfg(feature = "tls")]
            Self::Tls(io) => io.write(bytes),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Tcp(io) => io.flush(),
            Self::Local(io) => io.flush(),
            #[cfg(feature = "tls")]
            Self::Tls(io) => io.flush(),
        }
    }
}
impl Wire {
    fn timeout(
        &self,
        duration: Duration,
    ) -> io::Result<()> {
        match self {
            Self::Tcp(io) => {
                io.set_read_timeout(Some(duration))?;
                io.set_write_timeout(Some(duration))
            }
            Self::Local(io) => {
                io.set_read_timeout(Some(duration))?;
                io.set_write_timeout(Some(duration))
            }
            #[cfg(feature = "tls")]
            Self::Tls(io) => {
                io.sock.set_read_timeout(Some(duration))?;
                io.sock.set_write_timeout(Some(duration))
            }
        }
    }
    fn finish(&mut self) -> io::Result<()> {
        match self {
            Self::Tcp(io) => io.shutdown(Shutdown::Write),
            Self::Local(io) => io.shutdown_write(),
            #[cfg(feature = "tls")]
            Self::Tls(io) => {
                io.conn.send_close_notify();
                io.flush()?;
                io.sock.shutdown(Shutdown::Write)
            }
        }
    }
}
struct Bounded<T> {
    io: T,
    deadline: Instant,
}
impl<T> Bounded<T> {
    fn check(&self) -> io::Result<()> {
        if Instant::now() >= self.deadline {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "client transaction deadline exceeded",
            ))
        }
        else {
            Ok(())
        }
    }
}
impl<T: Read> Read for Bounded<T> {
    fn read(
        &mut self,
        bytes: &mut [u8],
    ) -> io::Result<usize> {
        self.check()?;
        self.io.read(bytes)
    }
}
impl<T: BufRead> BufRead for Bounded<T> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.check()?;
        self.io.fill_buf()
    }
    fn consume(
        &mut self,
        count: usize,
    ) {
        self.io.consume(count);
    }
}
impl<T: Write> Write for Bounded<T> {
    fn write(
        &mut self,
        bytes: &[u8],
    ) -> io::Result<usize> {
        self.check()?;
        self.io.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.check()?;
        self.io.flush()
    }
}
#[derive(Clone)]
enum Mode {
    Framed,
    Http { authority: String },
}
pub struct Client {
    io: BufReader<Wire>,
    mode: Mode,
    timeout: Duration,
}
impl Client {
    fn validate_timeout(timeout: Duration) -> Result<(), RpcError> {
        if timeout.is_zero() || timeout > Duration::from_secs(86400) {
            return Err(RpcError::validation(
                "client timeout must be positive and at most one day",
            ));
        }
        Ok(())
    }
    pub fn connect(
        target: &Target,
        timeout: Duration,
    ) -> Result<Self, RpcError> {
        Self::validate_timeout(timeout)?;
        target.revalidate()?;
        let (wire, mode) = match target {
            Target::Tcp { host, port } => {
                (Wire::Tcp(connect_tcp(host, *port, timeout)?), Mode::Framed)
            }
            Target::Http { host, port, tls } => {
                #[cfg(not(feature = "tls"))]
                if *tls {
                    return Err(RpcError::new(
                        "tls_feature_required",
                        "HTTPS requires building with the tls feature",
                    ));
                }
                let socket = connect_tcp(host, *port, timeout)?;
                let authority = if host.contains(':') {
                    format!("[{host}]:{port}")
                }
                else {
                    format!("{host}:{port}")
                };
                #[cfg(feature = "tls")]
                let wire = if *tls {
                    let provider =
                        Arc::new(rustls::crypto::ring::default_provider());
                    let roots = rustls::RootCertStore {
                        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
                    };
                    let config =
                        rustls::ClientConfig::builder_with_provider(provider)
                            .with_safe_default_protocol_versions()
                            .map_err(|e| RpcError::new("tls", e.to_string()))?
                            .with_root_certificates(roots)
                            .with_no_client_auth();
                    let name = rustls::pki_types::ServerName::try_from(
                        host.as_str().to_owned(),
                    )
                    .map_err(|e| RpcError::validation(e.to_string()))?;
                    let connection =
                        rustls::ClientConnection::new(Arc::new(config), name)
                            .map_err(|e| RpcError::new("tls", e.to_string()))?;
                    let mut wire = rustls::StreamOwned::new(connection, socket);
                    let deadline = Instant::now() + timeout;
                    while wire.conn.is_handshaking() {
                        if Instant::now() >= deadline {
                            return Err(RpcError::new(
                                "deadline_exceeded",
                                "TLS handshake deadline exceeded",
                            ));
                        }
                        wire.sock.set_read_timeout(Some(
                            deadline
                                .saturating_duration_since(Instant::now())
                                .max(Duration::from_millis(1)),
                        ))?;
                        wire.conn
                            .complete_io(&mut Bounded {
                                io: &mut wire.sock,
                                deadline,
                            })
                            .map_err(|e| RpcError::new("tls", e.to_string()))?;
                    }
                    Wire::Tls(Box::new(wire))
                }
                else {
                    Wire::Tcp(socket)
                };
                #[cfg(not(feature = "tls"))]
                let wire = Wire::Tcp(socket);
                (wire, Mode::Http { authority })
            }
            Target::Unix(path) => (
                Wire::Local(os::host().connect(path, timeout)?),
                Mode::Framed,
            ),
            Target::Udp { .. } => {
                return Err(RpcError::new(
                    "unsupported_transport",
                    "UDP targets support selected-dial streaming only",
                ));
            }
            Target::Serial(_) => {
                return Err(RpcError::new(
                    "unsupported_transport",
                    "serial targets require direct mode",
                ));
            }
        };
        wire.timeout(timeout)?;
        Ok(Self {
            io: BufReader::with_capacity(4096, wire),
            mode,
            timeout,
        })
    }
    pub fn set_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<(), RpcError> {
        Self::validate_timeout(timeout)?;
        self.io.get_ref().timeout(timeout)?;
        self.timeout = timeout;
        Ok(())
    }
    pub fn request(
        &mut self,
        request: Request,
    ) -> Result<Response, RpcError> {
        self.io.get_ref().timeout(self.timeout)?;
        let deadline = Instant::now() + self.timeout;
        let response: Response = match &self.mode {
            Mode::Framed => {
                rpc::write_frame(
                    &mut Bounded {
                        io: self.io.get_mut(),
                        deadline,
                    },
                    &request,
                )?;
                rpc::read_frame(&mut Bounded {
                    io: &mut self.io,
                    deadline,
                })?
                .ok_or_else(|| {
                    RpcError::new(
                        "disconnected",
                        "server closed before response",
                    )
                })?
            }
            Mode::Http { authority } => {
                let body = rpc::encode_json(&request, MAX_FRAME)?;
                let mut writer = Bounded {
                    io: self.io.get_mut(),
                    deadline,
                };
                write!(
                    writer,
                    "POST /v1/command HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                    body.len()
                )?;
                writer.write_all(&body)?;
                writer.flush()?;
                let mut reader = Bounded {
                    io: &mut self.io,
                    deadline,
                };
                let (status, headers) = read_response_headers(&mut reader)?;
                if status == http_status!(101) {
                    return Err(RpcError::new(
                        "malformed_response",
                        "unexpected HTTP upgrade",
                    ));
                }
                if http::content_type(
                    headers.get("content-type").map(HeaderValue::as_str),
                )? != http::ContentType::Json
                {
                    return Err(RpcError::new(
                        "malformed_response",
                        "HTTP command response must be JSON",
                    ));
                }
                if headers.contains_key("transfer-encoding") {
                    return Err(RpcError::new(
                        "malformed_response",
                        "server response must use bounded Content-Length",
                    ));
                }
                let length = headers
                    .get("content-length")
                    .and_then(|s| s.parse::<usize>().ok())
                    .filter(|n| *n <= MAX_FRAME)
                    .ok_or_else(|| {
                        RpcError::new(
                            "malformed_response",
                            "missing/oversized HTTP response length",
                        )
                    })?;
                let mut body = vec![0; length];
                reader.read_exact(&mut body)?;
                let response: Response = serde_json::from_slice(&body)?;
                if status >= http_status!(400) && response.error.is_none() {
                    return Err(RpcError::new(
                        "malformed_response",
                        "HTTP error missing typed RPC error",
                    ));
                }
                response
            }
        };
        if !response.version.is_supported()
            || response.id != request.id
            || response.result.is_some() == response.error.is_some()
        {
            return Err(RpcError::new(
                "malformed_response",
                "response version/id/result does not match request",
            ));
        }
        Ok(response)
    }
    fn open_stream(
        &mut self,
        selection: &Selection,
    ) -> Result<Agreement, RpcError> {
        selection.validate()?;
        match self.mode.clone() {
            Mode::Framed => {
                let response = self.request(Request::new(
                    OPEN_ID,
                    "stream.open",
                    serde_json::to_value(selection)?,
                ))?;
                let agreement: Agreement =
                    serde_json::from_value(response.into_result()?)?;
                agreement.selection.validate()?;
                if serde_json::to_value(&agreement.selection)?
                    != serde_json::to_value(selection)?
                {
                    return Err(RpcError::new(
                        "malformed_response",
                        "stream selection agreement changed",
                    ));
                }
                Ok(agreement)
            }
            Mode::Http { authority } => {
                let body = serde_json::to_vec(selection)?;
                let deadline = Instant::now() + self.timeout;
                let mut writer = Bounded {
                    io: self.io.get_mut(),
                    deadline,
                };
                write!(
                    writer,
                    "POST /v1/streams HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: Upgrade\r\nUpgrade: vu1-stream\r\n\r\n",
                    body.len()
                )?;
                writer.write_all(&body)?;
                writer.flush()?;
                let mut reader = Bounded {
                    io: &mut self.io,
                    deadline,
                };
                let (status, headers) = read_response_headers(&mut reader)?;
                if status != http_status!(101) {
                    let length = headers
                        .get("content-length")
                        .and_then(|s| s.parse::<usize>().ok())
                        .filter(|n| *n <= MAX_FRAME)
                        .ok_or_else(|| {
                            RpcError::new(
                                "malformed_response",
                                "upgrade refusal missing bounded length",
                            )
                        })?;
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body)?;
                    let response: Response = serde_json::from_slice(&body)?;
                    return Err(response.error.unwrap_or_else(|| {
                        RpcError::new(
                            "malformed_response",
                            "server refused stream upgrade",
                        )
                    }));
                }
                let header = |name: &str| {
                    headers.get(name).map(HeaderValue::as_str).ok_or_else(
                        || {
                            RpcError::new(
                                "malformed_response",
                                format!("upgrade missing {name}"),
                            )
                        },
                    )
                };
                if !header("upgrade")?.eq_ignore_ascii_case("vu1-stream")
                    || !header("connection")?
                        .split(',')
                        .any(|v| v.trim().eq_ignore_ascii_case("upgrade"))
                    || header("vu1-byte-order")? != "big-endian"
                {
                    return Err(RpcError::new(
                        "malformed_response",
                        "invalid stream upgrade agreement",
                    ));
                }
                let agreed: Selection = serde_json::from_value(
                    json!({"uid": header("vu1-uid")?, "field": header("vu1-field")?, "encoding": header("vu1-encoding")?, "delimiter": upgrade_value::<Delimiter>(&headers, "vu1-delimiter")?, "keepalive": header("vu1-keepalive")?.parse::<bool>().map_err(|_| RpcError::new("malformed_response", "invalid keepalive agreement"))?}),
                )?;
                if serde_json::to_value(&agreed)?
                    != serde_json::to_value(selection)?
                {
                    return Err(RpcError::new(
                        "malformed_response",
                        "server changed stream selection",
                    ));
                }
                Ok(Agreement {
                    stream_id: upgrade_value(&headers, "vu1-stream-id")?,
                    revision: upgrade_value(&headers, "vu1-revision")?,
                    selection: agreed,
                    keepalive_interval: upgrade_millis(
                        &headers,
                        "vu1-keepalive-ms",
                    )?,
                    idle_timeout: upgrade_millis(
                        &headers,
                        "vu1-idle-timeout-ms",
                    )?,
                    delivery_timeout: upgrade_millis(
                        &headers,
                        "vu1-delivery-timeout-ms",
                    )?,
                })
            }
        }
    }
}
/// One typed value of an HTTP stream upgrade agreement.
fn upgrade_value<T: FromStr>(
    headers: &BTreeMap<HeaderName, HeaderValue>,
    name: &str,
) -> Result<T, RpcError> {
    let malformed = |message| RpcError::new("malformed_response", message);
    headers
        .get(name)
        .ok_or_else(|| malformed(format!("upgrade missing {name}")))?
        .parse()
        .map_err(|_| malformed(format!("invalid {name}")))
}
/// One duration of an HTTP stream upgrade agreement, in milliseconds.
fn upgrade_millis(
    headers: &BTreeMap<HeaderName, HeaderValue>,
    name: &str,
) -> Result<Duration, RpcError> {
    ConfigMillis::try_from_count(upgrade_value(headers, name)?)
        .map(Duration::from)
        .map_err(|_| {
            RpcError::new("malformed_response", format!("invalid {name}"))
        })
}
fn connect_tcp(
    host: &Host,
    port: Port,
    timeout: Duration,
) -> Result<TcpStream, RpcError> {
    let deadline = Instant::now() + timeout;
    let addresses = (host.as_str(), port.raw()).to_socket_addrs()?;
    let mut last = None;
    for address in addresses {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match TcpStream::connect_timeout(&address, remaining) {
            Ok(socket) => {
                socket.set_nodelay(true)?;
                socket.set_read_timeout(Some(timeout))?;
                socket.set_write_timeout(Some(timeout))?;
                return Ok(socket);
            }
            Err(error) => last = Some(error),
        }
    }
    Err(last.map(RpcError::io).unwrap_or_else(|| {
        RpcError::new(
            "transport_unavailable",
            "target resolved no usable addresses within deadline",
        )
    }))
}
fn read_response_headers(
    reader: &mut impl BufRead
) -> Result<(HttpStatus, BTreeMap<HeaderName, HeaderValue>), RpcError> {
    let mut budget = 16384;
    let line = http::read_line(reader, &mut budget)?.ok_or_else(|| {
        RpcError::new("disconnected", "server closed before HTTP response")
    })?;
    let line = std::str::from_utf8(&line).map_err(|_| {
        RpcError::new("malformed_response", "invalid HTTP status line")
    })?;
    let mut parts = line.splitn(3, ' ');
    if parts.next() != Some("HTTP/1.1") {
        return Err(RpcError::new(
            "malformed_response",
            "expected HTTP/1.1 response",
        ));
    }
    let status = parts
        .next()
        .and_then(|s| s.parse().ok())
        .and_then(|status| HttpStatus::try_make(status).ok())
        .ok_or_else(|| {
            RpcError::new("malformed_response", "invalid HTTP status")
        })?;
    let mut headers = BTreeMap::new();
    loop {
        let line = http::read_line(reader, &mut budget)?.ok_or_else(|| {
            RpcError::new("truncated", "incomplete response headers")
        })?;
        if line.is_empty() {
            break;
        }
        let (name, value) = http::header_line(&line).map_err(|_| {
            RpcError::new("malformed_response", "invalid response header")
        })?;
        if headers.insert(name, value).is_some() {
            return Err(RpcError::new(
                "malformed_response",
                "duplicate response headers",
            ));
        }
    }
    Ok((status, headers))
}

struct InputPermit;
impl Drop for InputPermit {
    fn drop(&mut self) {
        INPUT_WORKERS.fetch_sub(1, Ordering::AcqRel);
    }
}
struct InputWorker {
    values: mpsc::Receiver<Result<SampleValue, RpcError>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}
impl Drop for InputWorker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}
fn input_worker(
    input: std::fs::File,
    selection: Selection,
    external: Arc<AtomicBool>,
) -> Result<InputWorker, RpcError> {
    INPUT_WORKERS
        .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < MAX_INPUT_WORKERS).then_some(n + 1)
        })
        .map_err(|_| RpcError::new("overloaded", "stdin worker cap reached"))?;
    let permit = InputPermit;
    let (sender, values) = mpsc::sync_channel(8);
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = stop.clone();
    let mut input = os::host().interruptible(
        input,
        vec![
            stop.clone(),
            external.clone(),
        ],
    )?;
    let handle =
        thread::Builder::new()
            .name("vu1-stdin".into())
            .spawn(move || {
                let _permit = permit;
                while !worker_stop.load(Ordering::Acquire)
                    && !external.load(Ordering::Acquire)
                {
                    let value = match read_input_number(
                        &mut input,
                        selection.maximum(),
                    ) {
                        Ok(Some(value)) => Ok(value),
                        Ok(None) => break,
                        Err(error) => Err(error),
                    };
                    let failed = value.is_err();
                    let mut value = value;
                    loop {
                        if worker_stop.load(Ordering::Acquire)
                            || external.load(Ordering::Acquire)
                        {
                            return;
                        }
                        match sender.try_send(value) {
                            Ok(()) => break,
                            Err(mpsc::TrySendError::Full(returned)) => {
                                value = returned;
                                thread::sleep(Duration::from_millis(5));
                            }
                            Err(mpsc::TrySendError::Disconnected(_)) => return,
                        }
                    }
                    if failed {
                        break;
                    }
                }
            })?;
    Ok(InputWorker {
        values,
        stop,
        handle: Some(handle),
    })
}
/// Reads one decimal sample line, at most `maximum`.
fn read_input_number(
    input: &mut impl BufRead,
    maximum: SampleValue,
) -> Result<Option<SampleValue>, RpcError> {
    let mut value = 0u8;
    let mut length = 0usize;
    let mut cr = false;
    loop {
        let bytes = input.fill_buf()?;
        if bytes.is_empty() {
            return if length == 0 {
                Ok(None)
            }
            else if cr {
                Err(RpcError::validation("stdin trailing CR requires newline"))
            }
            else {
                Ok(Some(SampleValue::make(value)))
            };
        }
        let byte = bytes[0];
        input.consume(1);
        if byte == b'\n' {
            if length == 0 {
                return Err(RpcError::validation(
                    "stdin samples must be nonempty decimal integers",
                ));
            }
            return Ok(Some(SampleValue::make(value)));
        }
        if byte == b'\r' && !cr && length != 0 {
            cr = true;
            continue;
        }
        if cr || !byte.is_ascii_digit() {
            return Err(RpcError::validation(
                "stdin samples must contain decimal digits only",
            ));
        }
        length += 1;
        if length > 8 {
            return Err(RpcError::validation(
                "stdin numeric sample exceeds eight bytes",
            ));
        }
        value = value
            .checked_mul(10)
            .and_then(|v| v.checked_add(byte - b'0'))
            .filter(|v| SampleValue::make(*v) <= maximum)
            .ok_or_else(|| {
                RpcError::validation(
                    "stdin value outside selected field domain",
                )
            })?;
    }
}

pub fn stream_stdin(
    target: &Target,
    selection: Selection,
    input: std::fs::File,
    timeout: Duration,
    stop: Arc<AtomicBool>,
) -> Result<Value, RpcError> {
    selection.validate()?;
    if let Target::Udp { host, port } = target {
        return stream_udp(host, *port, selection, input, timeout, stop);
    }
    let mut stream = Client::connect(target, timeout)?;
    let agreement = stream.open_stream(&selection)?;
    validate_timing(&agreement)?;
    let input = input_worker(input, selection.clone(), stop.clone())?;
    stream.io.get_ref().timeout(Duration::from_millis(25))?;
    let mut control = Client::connect(target, timeout)?;
    let mut request_id = FIRST_STATUS_ID;
    let mut last_keepalive = Instant::now();
    let mut last_status = Instant::now();
    let mut bytes = [0; 9];
    let mut pongs = [0; 256];
    let mut done = false;
    while !done {
        if stop.load(Ordering::Acquire) {
            return Err(RpcError::new(
                "interrupted",
                "stream interrupted; pending delivery is uncertain",
            ));
        }
        for _ in 0..8 {
            match input.values.try_recv() {
                Ok(Ok(value)) => {
                    let length = selection.encode(value, &mut bytes)?;
                    stream.io.get_mut().write_all(&bytes[..length])?;
                    stream.io.get_mut().flush()?;
                    last_keepalive = Instant::now();
                }
                Ok(Err(error)) => return Err(error),
                Err(mpsc::TryRecvError::Disconnected) => {
                    done = true;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if selection.keepalive
            && last_keepalive.elapsed() >= agreement.keepalive_interval
        {
            stream
                .io
                .get_mut()
                .write_all(&[selection.delimiter.raw()])?;
            stream.io.get_mut().flush()?;
            last_keepalive = Instant::now();
        }
        match stream.io.read(&mut pongs) {
            Ok(0) => {
                let status = control
                    .request(Request::new(
                        request_id,
                        "stream.status",
                        json!({"stream_id":agreement.stream_id}),
                    ))?
                    .into_result()?;
                return closure_result(status);
            }
            Ok(length)
                if pongs[..length]
                    .iter()
                    .any(|byte| *byte != selection.delimiter) =>
            {
                return Err(RpcError::new(
                    "malformed_response",
                    "non-marker data in numeric server stream",
                ));
            }
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error.into()),
        }
        if last_status.elapsed()
            >= agreement.keepalive_interval.min(Duration::from_millis(500))
        {
            let status = control
                .request(Request::new(
                    request_id,
                    "stream.status",
                    json!({"stream_id":agreement.stream_id}),
                ))?
                .into_result()?;
            request_id = request_id.next();
            if status.get("open") == Some(&json!(false)) {
                return closure_result(status);
            }
            last_status = Instant::now();
        }
    }
    stream.io.get_mut().finish()?;
    let drain_timeout = timeout.max(
        agreement
            .delivery_timeout
            .saturating_add(Duration::from_secs(1)),
    );
    let deadline = Instant::now() + drain_timeout;
    loop {
        if stop.load(Ordering::Acquire) {
            return Err(RpcError::new(
                "interrupted",
                "stream interrupted during drain; outcome uncertain",
            ));
        }
        if Instant::now() >= deadline {
            return Err(RpcError::new(
                "deadline_exceeded",
                "reliable stream EOF drain deadline exceeded; outcome uncertain",
            ));
        }
        match stream.io.read(&mut pongs) {
            Ok(0) => break,
            Ok(length)
                if pongs[..length]
                    .iter()
                    .any(|byte| *byte != selection.delimiter) =>
            {
                return Err(RpcError::new(
                    "malformed_response",
                    "non-marker data during EOF drain",
                ));
            }
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error.into()),
        }
    }
    control.timeout = timeout;
    let result = control
        .request(Request::new(
            request_id,
            "stream.status",
            json!({"stream_id":agreement.stream_id}),
        ))?
        .into_result()?;
    closure_result(result)
}
/// Deserialization bounds each timing; only the relation between two of them
/// is left to check.
fn validate_timing(agreement: &Agreement) -> Result<(), RpcError> {
    if agreement.idle_timeout <= agreement.keepalive_interval {
        return Err(RpcError::new(
            "malformed_response",
            "invalid stream timing/identity agreement",
        ));
    }
    Ok(())
}
fn closure_result(value: Value) -> Result<Value, RpcError> {
    if let Some(wait_error) =
        value.get("wait_error").filter(|error| !error.is_null())
    {
        let mut error: RpcError = serde_json::from_value(wait_error.clone())?;
        error.details = Some(value);
        return Err(error);
    }
    if let Some(reason) = value.get("reason").filter(|reason| !reason.is_null())
    {
        let mut error: RpcError = serde_json::from_value(reason.clone())?;
        error.details = Some(value);
        return Err(error);
    }
    if value
        .get("delivery")
        .and_then(|d| d.get("status"))
        .and_then(Value::as_str)
        == Some("failed")
    {
        let mut error = RpcError::new(
            "delivery_failure",
            "last admitted stream value was not delivered",
        );
        error.details = Some(value);
        return Err(error);
    }
    Ok(value)
}
fn udp_request(
    control: &UdpSocket,
    request: Request,
    timeout: Duration,
) -> Result<Response, RpcError> {
    let bytes = rpc::encode_json(&request, MAX_DATAGRAM).map_err(|error| {
        if error.code == "frame_too_large" {
            RpcError::new("datagram_too_large", "UDP control cap is 1200 bytes")
        }
        else {
            error
        }
    })?;
    let deadline = Instant::now() + timeout;
    let mut buffer = [0; MAX_DATAGRAM + 1];
    let mut last_send = None;
    loop {
        if Instant::now() >= deadline {
            return Err(RpcError::new(
                "deadline_exceeded",
                "UDP control acknowledgement deadline exceeded; outcome uncertain",
            ));
        }
        if last_send.is_none_or(|time: Instant| {
            time.elapsed() >= Duration::from_millis(100)
        }) {
            control.send(&bytes)?;
            last_send = Some(Instant::now());
        }
        match control.recv(&mut buffer) {
            Ok(length) if length <= MAX_DATAGRAM => {
                let response: Response =
                    match serde_json::from_slice(&buffer[..length]) {
                        Ok(response) => response,
                        Err(_) => continue,
                    };
                if response.id == request.id
                    && response.version.is_supported()
                    && response.result.is_some() != response.error.is_some()
                {
                    return Ok(response);
                }
            }
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error.into()),
        }
    }
}
fn stream_udp(
    host: &Host,
    port: Port,
    selection: Selection,
    input: std::fs::File,
    timeout: Duration,
    stop: Arc<AtomicBool>,
) -> Result<Value, RpcError> {
    Client::validate_timeout(timeout)?;
    let address = (host.as_str(), port.raw())
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| {
            RpcError::new(
                "transport_unavailable",
                "UDP target resolved no addresses",
            )
        })?;
    let bind = if address.is_ipv4() {
        "0.0.0.0:0"
    }
    else {
        "[::]:0"
    };
    let control = UdpSocket::bind(bind)?;
    let data = UdpSocket::bind(bind)?;
    control.connect(address)?;
    data.connect(address)?;
    control.set_read_timeout(Some(Duration::from_millis(25)))?;
    control.set_write_timeout(Some(timeout))?;
    data.set_read_timeout(Some(Duration::from_millis(25)))?;
    data.set_write_timeout(Some(timeout))?;
    let mut arguments = serde_json::to_value(&selection)?;
    arguments
        .as_object_mut()
        .expect("selection is object")
        .insert("data_port".into(), json!(data.local_addr()?.port()));
    let agreement: Agreement = serde_json::from_value(
        udp_request(
            &control,
            Request::new(OPEN_ID, "stream.open", arguments),
            timeout,
        )?
        .into_result()?,
    )?;
    validate_timing(&agreement)?;
    if serde_json::to_value(&agreement.selection)?
        != serde_json::to_value(&selection)?
    {
        return Err(RpcError::new(
            "malformed_response",
            "UDP server changed stream selection",
        ));
    }
    let input = input_worker(input, selection.clone(), stop.clone())?;
    let mut bytes = [0; 9];
    let mut markers = [0; MAX_DATAGRAM + 1];
    let mut request_id = FIRST_STATUS_ID;
    let mut last_keepalive = Instant::now();
    let mut last_status = Instant::now();
    let mut done = false;
    while !done {
        if stop.load(Ordering::Acquire) {
            return Err(RpcError::new(
                "interrupted",
                "UDP stream interrupted; delivery is uncertain",
            ));
        }
        for _ in 0..8 {
            match input.values.try_recv() {
                Ok(Ok(value)) => {
                    let length = selection.encode(value, &mut bytes)?;
                    data.send(&bytes[..length])?;
                    last_keepalive = Instant::now();
                }
                Ok(Err(error)) => return Err(error),
                Err(mpsc::TryRecvError::Disconnected) => {
                    done = true;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if selection.keepalive
            && last_keepalive.elapsed() >= agreement.keepalive_interval
        {
            data.send(&[selection.delimiter.raw()])?;
            last_keepalive = Instant::now();
        }
        match data.recv(&mut markers) {
            Ok(length)
                if length > MAX_DATAGRAM
                    || markers[..length]
                        .iter()
                        .any(|b| *b != selection.delimiter) =>
            {
                return Err(RpcError::new(
                    "malformed_response",
                    "invalid UDP keepalive data",
                ));
            }
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error.into()),
        }
        if last_status.elapsed()
            >= agreement.keepalive_interval.min(Duration::from_millis(500))
        {
            let status = udp_request(
                &control,
                Request::new(
                    request_id,
                    "stream.status",
                    json!({"stream_id":agreement.stream_id}),
                ),
                timeout,
            )?
            .into_result()?;
            request_id = request_id.next();
            if status.get("open") == Some(&json!(false)) {
                let mut result = closure_result(status)?;
                result
                    .as_object_mut()
                    .expect("status is object")
                    .insert("uncertain".into(), json!(true));
                return Ok(result);
            }
            last_status = Instant::now();
        }
    }
    udp_request(
        &control,
        Request::new(
            request_id,
            "stream.finish",
            json!({"stream_id":agreement.stream_id}),
        ),
        timeout,
    )?
    .into_result()
}
