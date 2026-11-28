use std::collections::BTreeMap;
use std::io::{
    self,
    BufRead,
    BufReader,
    Read,
    Write,
};
use std::net::{
    TcpListener,
    ToSocketAddrs,
};
use std::sync::Arc;
use std::sync::atomic::{
    AtomicBool,
    AtomicUsize,
    Ordering,
};
use std::thread::{
    self,
    JoinHandle,
};
use std::time::{
    Duration,
    Instant,
};

use serde_json::json;

use crate::server::config::{
    BodyLimit,
    Config,
    ConnectionLimit,
    HeaderLimit,
};
use crate::server::os::{
    self,
    LocalSockets,
};
use crate::server::rpc::{
    self,
    MAX_FRAME,
    MAX_UPLOAD,
    Request,
    Response,
    RpcError,
    UNSOLICITED_ID,
};
use crate::server::service::Service;
use crate::server::stream::{
    self,
    Registry,
    Selection,
};

/// HTTP response status code.
#[typekin::nominal(domain = 100..=599, with = [ord, partial_ord, display])]
pub struct HttpStatus(u16);
const OK: HttpStatus = http_status!(200);
fn is_token(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
        })
}
/// Request method: an HTTP token.
#[typekin::text(valid = is_token)]
pub struct HttpMethod(String);
fn is_origin_form(value: &str) -> bool {
    value.starts_with('/')
}
/// Request target in origin form: '/' and no spaces or control bytes.
#[typekin::text(valid = is_origin_form, forbid = [ascii_control, ' '])]
pub struct RequestPath(String);
/// Header field name, lowercased so lookups match case-insensitively.
#[typekin::text(valid = is_token, case = lower)]
pub struct HeaderName(String);
fn is_header_value(value: &str) -> bool {
    !value.bytes().any(|b| b < 32 && b != b'\t' || b == 127)
}
/// Header field value: no control bytes except horizontal tab.
#[typekin::text(valid = is_header_value)]
pub struct HeaderValue(String);

#[derive(Clone, Debug)]
pub struct HttpRequest {
    pub method: HttpMethod,
    pub path: RequestPath,
    pub headers: BTreeMap<HeaderName, HeaderValue>,
    pub body: Vec<u8>,
}
impl HttpRequest {
    pub fn header(
        &self,
        name: &str,
    ) -> Option<&str> {
        self.headers.get(name).map(HeaderValue::as_str)
    }
    pub fn has_token(
        &self,
        name: &str,
        token: &str,
    ) -> bool {
        self.header(name).is_some_and(|value| {
            value
                .split(',')
                .any(|part| part.trim().eq_ignore_ascii_case(token))
        })
    }
}

pub fn read_line(
    reader: &mut impl BufRead,
    budget: &mut usize,
) -> Result<Option<Vec<u8>>, RpcError> {
    let mut line = Vec::new();
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return if line.is_empty() {
                Ok(None)
            }
            else {
                Err(RpcError::new("truncated", "incomplete HTTP line"))
            };
        }
        let count = buffer
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(buffer.len(), |position| position + 1);
        if count > *budget {
            return Err(RpcError::new(
                "headers_too_large",
                "HTTP line/header work cap exceeded",
            ));
        }
        *budget -= count;
        line.extend_from_slice(&buffer[..count]);
        reader.consume(count);
        if line.last() == Some(&b'\n') {
            if !line.ends_with(b"\r\n") {
                return Err(RpcError::new(
                    "malformed_http",
                    "HTTP lines require CRLF",
                ));
            }
            line.truncate(line.len() - 2);
            return Ok(Some(line));
        }
    }
}
pub(crate) fn header_line(
    line: &[u8]
) -> Result<(HeaderName, HeaderValue), RpcError> {
    let line = std::str::from_utf8(line).map_err(|_| {
        RpcError::new("malformed_http", "header must be UTF-8/ASCII")
    })?;
    let (name, value) = line.split_once(':').ok_or_else(|| {
        RpcError::new("malformed_http", "header missing colon")
    })?;
    // Check the untrimmed value too: trimming must not drop control bytes.
    if !is_header_value(value) {
        return Err(RpcError::new("malformed_http", "invalid header syntax"));
    }
    match (
        HeaderName::try_make(name.to_ascii_lowercase()),
        HeaderValue::try_from_str(value.trim()),
    ) {
        (Ok(name), Ok(value)) => Ok((name, value)),
        _ => Err(RpcError::new("malformed_http", "invalid header syntax")),
    }
}

pub fn read_http(
    reader: &mut impl BufRead,
    max_headers: HeaderLimit,
    max_body: BodyLimit,
) -> Result<Option<HttpRequest>, RpcError> {
    let mut budget = max_headers.raw();
    let Some(line) = read_line(reader, &mut budget)?
    else {
        return Ok(None);
    };
    let line = std::str::from_utf8(&line).map_err(|_| {
        RpcError::new("malformed_http", "non-ASCII request line")
    })?;
    let mut parts = line.split(' ');
    let method = HttpMethod::try_from_str(parts.next().unwrap_or_default());
    let path = RequestPath::try_from_str(parts.next().unwrap_or_default());
    let version = parts.next().unwrap_or_default();
    let (Ok(method), Ok(path), "HTTP/1.1", None) =
        (method, path, version, parts.next())
    else {
        return Err(RpcError::new(
            "malformed_http",
            "expected METHOD /path HTTP/1.1",
        ));
    };
    let mut headers = BTreeMap::new();
    loop {
        let line = read_line(reader, &mut budget)?.ok_or_else(|| {
            RpcError::new("truncated", "incomplete HTTP headers")
        })?;
        if line.is_empty() {
            break;
        }
        let (name, value) = header_line(&line)?;
        if headers.insert(name, value).is_some() {
            return Err(RpcError::new(
                "ambiguous_http",
                "duplicate HTTP headers are not accepted",
            ));
        }
    }
    if !headers.contains_key("host") {
        return Err(RpcError::new("malformed_http", "HTTP/1.1 requires Host"));
    }
    if headers.contains_key("expect") {
        return Err(RpcError::new(
            "expectation_failed",
            "Expect is unsupported; send the bounded body directly",
        ));
    }
    if headers.contains_key("content-length")
        && headers.contains_key("transfer-encoding")
    {
        return Err(RpcError::new(
            "ambiguous_http",
            "Content-Length and Transfer-Encoding cannot coexist",
        ));
    }
    let mut body = Vec::new();
    if let Some(encoding) = headers.get("transfer-encoding") {
        if !encoding.eq_ignore_ascii_case("chunked") {
            return Err(RpcError::new(
                "malformed_http",
                "only chunked Transfer-Encoding is accepted",
            ));
        }
        let mut chunk_budget = max_headers.raw();
        let mut chunks = 0usize;
        loop {
            chunks += 1;
            if chunks > 4096 {
                return Err(RpcError::new(
                    "body_too_large",
                    "chunk-count cap exceeded",
                ));
            }
            let line =
                read_line(reader, &mut chunk_budget)?.ok_or_else(|| {
                    RpcError::new("truncated", "missing chunk size")
                })?;
            let line = std::str::from_utf8(&line).map_err(|_| {
                RpcError::new("malformed_http", "invalid chunk size")
            })?;
            let (size, extension) = line
                .split_once(';')
                .map_or((line, None), |(a, b)| (a, Some(b)));
            if size.is_empty()
                || size.len() > 16
                || !size.bytes().all(|b| b.is_ascii_hexdigit())
                || extension
                    .is_some_and(|ext| ext.bytes().any(|b| b < 32 || b == 127))
            {
                return Err(RpcError::new(
                    "malformed_http",
                    "invalid chunk syntax",
                ));
            }
            let size = usize::from_str_radix(size, 16).map_err(|_| {
                RpcError::new("body_too_large", "chunk size overflow")
            })?;
            if size == 0 {
                loop {
                    let trailer = read_line(reader, &mut chunk_budget)?
                        .ok_or_else(|| {
                            RpcError::new("truncated", "incomplete trailers")
                        })?;
                    if trailer.is_empty() {
                        break;
                    }
                    let (name, _) = header_line(&trailer)?;
                    if matches!(
                        name.as_str(),
                        "content-length"
                            | "transfer-encoding"
                            | "host"
                            | "content-type"
                            | "connection"
                            | "upgrade"
                    ) {
                        return Err(RpcError::new(
                            "ambiguous_http",
                            "framing/routing trailers forbidden",
                        ));
                    }
                }
                break;
            }
            let end = body
                .len()
                .checked_add(size)
                .filter(|end| *end <= max_body)
                .ok_or_else(|| {
                    RpcError::new("body_too_large", "HTTP body cap exceeded")
                })?;
            let start = body.len();
            body.resize(end, 0);
            reader.read_exact(&mut body[start..])?;
            let mut terminator = [0; 2];
            reader.read_exact(&mut terminator)?;
            if terminator != *b"\r\n" {
                return Err(RpcError::new(
                    "malformed_http",
                    "invalid chunk terminator",
                ));
            }
        }
    }
    else if let Some(length) = headers.get("content-length") {
        if length.is_empty() || !length.bytes().all(|b| b.is_ascii_digit()) {
            return Err(RpcError::new(
                "malformed_http",
                "invalid Content-Length",
            ));
        }
        let length = length
            .parse::<usize>()
            .ok()
            .filter(|length| *length <= max_body)
            .ok_or_else(|| {
                RpcError::new("body_too_large", "HTTP body cap exceeded")
            })?;
        body.resize(length, 0);
        reader.read_exact(&mut body)?;
    }
    Ok(Some(HttpRequest {
        method,
        path,
        headers,
        body,
    }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentType {
    Json,
    Png,
    Jpeg,
}
pub fn content_type(value: Option<&str>) -> Result<ContentType, RpcError> {
    let Some(value) = value
    else {
        return Ok(ContentType::Json);
    };
    let mut pieces = value.split(';');
    let media = pieces.next().unwrap_or_default().trim();
    let result = if media.eq_ignore_ascii_case("application/json") {
        ContentType::Json
    }
    else if media.eq_ignore_ascii_case("image/png") {
        ContentType::Png
    }
    else if media.eq_ignore_ascii_case("image/jpeg") {
        ContentType::Jpeg
    }
    else {
        return Err(RpcError::new(
            "unsupported_media_type",
            "expected application/json, image/png or image/jpeg",
        ));
    };
    let mut charset = false;
    for piece in pieces {
        let (name, value) = piece.trim().split_once('=').ok_or_else(|| {
            RpcError::new(
                "unsupported_media_type",
                "malformed media-type parameter",
            )
        })?;
        let name = name.trim();
        let value = value.trim();
        let value = if value.starts_with('"')
            && value.ends_with('"')
            && value.len() >= 2
        {
            &value[1..value.len() - 1]
        }
        else {
            value
        };
        if !is_token(name)
            || !is_token(value)
            || !name.eq_ignore_ascii_case("charset")
            || charset
            || result != ContentType::Json
            || !value.eq_ignore_ascii_case("utf-8")
        {
            return Err(RpcError::new(
                "unsupported_media_type",
                "only UTF-8 JSON charset is supported",
            ));
        }
        charset = true;
    }
    Ok(result)
}
fn error_status(error: &RpcError) -> HttpStatus {
    match error.code.as_str() {
        "unsupported_media_type" => http_status!(415),
        "headers_too_large" => http_status!(431),
        "body_too_large" | "frame_too_large" => http_status!(413),
        "unknown_operation" | "unknown_device" | "unknown_stream" => {
            http_status!(404)
        }
        "overloaded" => http_status!(503),
        "deadline_exceeded" => http_status!(408),
        "expectation_failed" => http_status!(417),
        "malformed_json"
        | "malformed_http"
        | "ambiguous_http"
        | "invalid_input"
        | "validation"
        | "unsupported_version"
        | "truncated" => http_status!(400),
        _ => http_status!(502),
    }
}
pub fn write_http(
    writer: &mut impl Write,
    status: HttpStatus,
    response: &Response,
    close: bool,
) -> Result<(), RpcError> {
    let body = rpc::encode_json(response, MAX_FRAME)?;
    let reason = match status.raw() {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        408 => "Request Timeout",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        417 => "Expectation Failed",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        _ => "Bad Gateway",
    };
    write!(
        writer,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: {}\r\n\r\n",
        body.len(),
        if close { "close" } else { "keep-alive" }
    )?;
    writer.write_all(&body)?;
    writer.flush()?;
    Ok(())
}

struct DeadlineIo<T> {
    io: T,
    deadline: Option<Instant>,
    write_deadline: Option<Instant>,
    timeout: Duration,
    stop: Arc<AtomicBool>,
}
impl<T: Read> Read for DeadlineIo<T> {
    fn read(
        &mut self,
        buffer: &mut [u8],
    ) -> io::Result<usize> {
        loop {
            if self.stop.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "server shutdown",
                ));
            }
            if self
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
            {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "request deadline",
                ));
            }
            match self.io.read(buffer) {
                Err(error)
                    if self.deadline.is_some()
                        && matches!(
                            error.kind(),
                            io::ErrorKind::TimedOut
                                | io::ErrorKind::WouldBlock
                                | io::ErrorKind::Interrupted
                        ) =>
                {
                    continue;
                }
                result => return result,
            }
        }
    }
}
impl<T: Write> Write for DeadlineIo<T> {
    fn write(
        &mut self,
        bytes: &[u8],
    ) -> io::Result<usize> {
        let deadline = *self
            .write_deadline
            .get_or_insert_with(|| Instant::now() + self.timeout);
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "response write deadline",
            ));
        }
        self.io.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        if self
            .write_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "response flush deadline",
            ));
        }
        let result = self.io.flush();
        self.write_deadline = None;
        result
    }
}
struct Buffered<T> {
    reader: BufReader<DeadlineIo<T>>,
}
impl<T: Read> Read for Buffered<T> {
    fn read(
        &mut self,
        buffer: &mut [u8],
    ) -> io::Result<usize> {
        self.reader.read(buffer)
    }
}
impl<T: Read> BufRead for Buffered<T> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.reader.fill_buf()
    }
    fn consume(
        &mut self,
        amount: usize,
    ) {
        self.reader.consume(amount);
    }
}
impl<T: Write> Write for Buffered<T> {
    fn write(
        &mut self,
        bytes: &[u8],
    ) -> io::Result<usize> {
        self.reader.get_mut().write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.reader.get_mut().flush()
    }
}

pub fn serve_connection<T: Read + Write>(
    io: T,
    service: &Service,
    config: &Config,
    stop: Arc<AtomicBool>,
    registry: &Registry,
) -> Result<(), RpcError> {
    let timeout = config.io_timeout;
    let mut io = Buffered {
        reader: BufReader::with_capacity(
            4096,
            DeadlineIo {
                io,
                deadline: Some(Instant::now() + timeout),
                write_deadline: None,
                timeout,
                stop: stop.clone(),
            },
        ),
    };
    let mut prefix = [0; 4];
    match io.read(&mut prefix[..1])? {
        0 => return Ok(()),
        _ => io.read_exact(&mut prefix[1..])?,
    }
    let length = u32::from_be_bytes(prefix) as usize;
    if length > 0 && length <= MAX_FRAME {
        let mut first = Some(prefix);
        while !stop.load(Ordering::Acquire) {
            io.reader.get_mut().deadline = Some(Instant::now() + timeout);
            let request: Request = match if let Some(prefix) = first.take() {
                rpc::read_payload(&mut io, prefix).map(Some)
            }
            else {
                rpc::read_frame(&mut io)
            } {
                Ok(Some(request)) => request,
                Ok(None) => return Ok(()),
                Err(error) => {
                    let _ = rpc::write_frame(
                        &mut io,
                        &Response::failure(UNSOLICITED_ID, error.clone()),
                    );
                    return Err(error);
                }
            };
            if request.operation == "stream.open"
                && request.version.is_supported()
            {
                let result =
                    serde_json::from_value::<Selection>(request.arguments)
                        .map_err(RpcError::from)
                        .and_then(|selection| registry.open(selection));
                match result {
                    Ok(agreement) => {
                        if let Err(error) = rpc::write_frame(
                            &mut io,
                            &Response::success(
                                request.id,
                                serde_json::to_value(&agreement)?,
                            ),
                        ) {
                            registry.close(agreement.stream_id, error.clone());
                            return Err(error);
                        }
                        io.reader.get_mut().deadline = None;
                        return stream::serve_numeric(
                            &mut io,
                            registry,
                            &agreement,
                        );
                    }
                    Err(error) => rpc::write_frame(
                        &mut io,
                        &Response::failure(request.id, error),
                    )?,
                }
            }
            else {
                let response = dispatch(service, registry, request);
                rpc::write_frame(&mut io, &response)?;
            }
        }
        return Ok(());
    }
    if prefix[0] == 0 {
        let error = RpcError::new(
            "frame_too_large",
            "framed RPC length must be between 1 and 8 MiB",
        );
        let _ = rpc::write_frame(
            &mut io,
            &Response::failure(UNSOLICITED_ID, error.clone()),
        );
        return Err(error);
    }
    if !matches!(
        &prefix,
        b"GET "
            | b"POST"
            | b"HEAD"
            | b"PUT "
            | b"DELE"
            | b"PATC"
            | b"OPTI"
            | b"TRAC"
            | b"CONN"
    ) {
        return Err(RpcError::new(
            "invalid_prefix",
            "not HTTP or a bounded framed RPC request",
        ));
    }
    // Chain only the classified prefix; buffered bytes remain in the same reader.
    let mut first = Some(prefix);
    loop {
        io.reader.get_mut().deadline = Some(Instant::now() + timeout);
        let request = if let Some(prefix) = first.take() {
            let mut reader = std::io::Cursor::new(prefix).chain(&mut io);
            let mut reader = BufReader::with_capacity(1, &mut reader);
            read_http(
                &mut reader,
                config.max_header_bytes,
                config.max_body_bytes,
            )
        }
        else {
            read_http(&mut io, config.max_header_bytes, config.max_body_bytes)
        };
        let mut request = match request {
            Ok(Some(request)) => request,
            Ok(None) => return Ok(()),
            Err(error) => {
                let _ = write_http(
                    &mut io,
                    error_status(&error),
                    &Response::failure(UNSOLICITED_ID, error.clone()),
                    true,
                );
                return Err(error);
            }
        };
        let close = request.has_token("connection", "close")
            || stop.load(Ordering::Acquire);
        let media = content_type(request.header("content-type"));
        let mut upgraded = false;
        let response = (|| -> Result<Response, RpcError> {
            let media = media?;
            if request.method.as_str() != "POST" {
                return Err(RpcError::new(
                    "unknown_operation",
                    "only POST routes are supported",
                ));
            }
            if request.path.as_str() == "/v1/streams" {
                if media != ContentType::Json {
                    return Err(RpcError::new(
                        "unsupported_media_type",
                        "stream selection requires JSON",
                    ));
                }
                if !request.has_token("connection", "upgrade")
                    || !request.header("upgrade").is_some_and(|value| {
                        value.eq_ignore_ascii_case("vu1-stream")
                    })
                {
                    return Err(RpcError::validation(
                        "stream route requires Connection: Upgrade and Upgrade: vu1-stream",
                    ));
                }
                let selection: Selection =
                    serde_json::from_slice(&request.body)?;
                let agreement = registry.open(selection)?;
                let selection = &agreement.selection;
                let headers = format!(
                    "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: vu1-stream\r\nVu1-Stream-Id: {}\r\nVu1-Revision: {}\r\nVu1-Uid: {}\r\nVu1-Field: {}\r\nVu1-Encoding: {}\r\nVu1-Byte-Order: big-endian\r\nVu1-Delimiter: {}\r\nVu1-Keepalive: {}\r\nVu1-Keepalive-Ms: {}\r\nVu1-Idle-Timeout-Ms: {}\r\nVu1-Delivery-Timeout-Ms: {}\r\n\r\n",
                    agreement.stream_id,
                    agreement.revision,
                    selection.uid,
                    serde_json::to_value(selection.field)?
                        .as_str()
                        .unwrap_or("needle"),
                    serde_json::to_value(selection.encoding)?
                        .as_str()
                        .unwrap_or("binary"),
                    selection.delimiter,
                    selection.keepalive,
                    agreement.keepalive_interval.as_millis(),
                    agreement.idle_timeout.as_millis(),
                    agreement.delivery_timeout.as_millis()
                );
                if let Err(error) =
                    io.write_all(headers.as_bytes()).and_then(|_| io.flush())
                {
                    let error = RpcError::io(error);
                    registry.close(agreement.stream_id, error.clone());
                    return Err(error);
                }
                upgraded = true;
                io.reader.get_mut().deadline = None;
                stream::serve_numeric(&mut io, registry, &agreement)?;
                return Ok(Response::success(
                    UNSOLICITED_ID,
                    json!({"upgraded": true}),
                ));
            }
            if request.path.as_str() == "/v1/command" {
                if media != ContentType::Json {
                    return Err(RpcError::new(
                        "unsupported_media_type",
                        "command envelope requires JSON",
                    ));
                }
                let request = serde_json::from_slice(&request.body)?;
                return Ok(dispatch(service, registry, request));
            }
            if let Some(uid) = request
                .path
                .strip_prefix("/v1/dials/")
                .and_then(|suffix| suffix.strip_suffix("/image"))
            {
                if media == ContentType::Json {
                    return Err(RpcError::new(
                        "unsupported_media_type",
                        "image upload requires PNG or JPEG",
                    ));
                }
                if request.body.len() > MAX_UPLOAD {
                    return Err(RpcError::new(
                        "body_too_large",
                        "image source cap is 4 MiB",
                    ));
                }
                let format = image::guess_format(&request.body)
                    .map_err(|e| RpcError::validation(e.to_string()))?;
                if (media == ContentType::Png
                    && format != image::ImageFormat::Png)
                    || (media == ContentType::Jpeg
                        && format != image::ImageFormat::Jpeg)
                {
                    return Err(RpcError::validation(
                        "image bytes do not match Content-Type",
                    ));
                }
                let uid = uid
                    .parse::<crate::serial::device::DialUid>()
                    .map_err(|e| RpcError::validation(e.to_string()))?;
                let result = service.upload(
                    uid,
                    std::mem::take(&mut request.body),
                    false,
                )?;
                return Ok(Response::success(UNSOLICITED_ID, result));
            }
            Err(RpcError::new("unknown_operation", "unknown HTTP route"))
        })();
        if upgraded {
            return response.map(|_| ());
        }
        let response = response
            .unwrap_or_else(|error| Response::failure(UNSOLICITED_ID, error));
        let status = response.error.as_ref().map_or(OK, error_status);
        write_http(&mut io, status, &response, close)?;
        if close {
            return Ok(());
        }
    }
}
pub fn dispatch(
    service: &Service,
    registry: &Registry,
    request: Request,
) -> Response {
    if let Err(e) = request.version.require_supported() {
        return Response::failure(
            request.id,
            RpcError::new("unsupported_version", e.to_string()),
        );
    }
    if matches!(
        request.operation.as_str(),
        "stream.status" | "stream.finish"
    ) {
        return match registry.control(&request.operation, request.arguments) {
            Ok(value) => Response::success(request.id, value),
            Err(error) => Response::failure(request.id, error),
        };
    }
    service.handle(request)
}

struct Permit(Arc<AtomicUsize>);
impl Drop for Permit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
fn permit(
    count: &Arc<AtomicUsize>,
    cap: ConnectionLimit,
) -> Option<Permit> {
    count
        .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < cap).then_some(n + 1)
        })
        .ok()
        .map(|_| Permit(count.clone()))
}
fn reap(
    workers: &mut Vec<JoinHandle<()>>,
    all: bool,
) {
    let mut index = 0;
    while index < workers.len() {
        if all || workers[index].is_finished() {
            let worker = workers.swap_remove(index);
            let _ = worker.join();
        }
        else {
            index += 1;
        }
    }
}
#[cfg(feature = "tls")]
fn tls_config(
    config: &Config
) -> Result<Option<Arc<rustls::ServerConfig>>, RpcError> {
    match (&config.tls_cert, &config.tls_key) {
        (None, None) => Ok(None),
        (Some(cert), Some(key)) => {
            let mut cert = io::Cursor::new(crate::server::store::read_bounded(
                cert,
                64 * 1024,
            )?);
            let certs = rustls_pemfile::certs(&mut cert)
                .collect::<Result<Vec<_>, _>>()?;
            if certs.is_empty() || certs.len() > 16 {
                return Err(RpcError::validation(
                    "TLS certificate chain must contain 1..16 certificates",
                ));
            }
            let mut key = io::Cursor::new(crate::server::store::read_bounded(
                key,
                64 * 1024,
            )?);
            let key =
                rustls_pemfile::private_key(&mut key)?.ok_or_else(|| {
                    RpcError::validation("TLS private key missing")
                })?;
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let server = rustls::ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| RpcError::new("tls", e.to_string()))?
                .with_no_client_auth()
                .with_single_cert(certs, key)
                .map_err(|e| RpcError::new("tls", e.to_string()))?;
            Ok(Some(Arc::new(server)))
        }
        _ => Err(RpcError::validation(
            "TLS requires both certificate and private key",
        )),
    }
}
/// Returned listener threads own and join all admitted handlers before exiting.
pub fn run_listeners(
    service: Service,
    config: Config,
    stop: Arc<AtomicBool>,
) -> Result<Vec<JoinHandle<()>>, RpcError> {
    config.validate()?;
    let config = Arc::new(config);
    let addresses: Vec<_> = config.tcp_bind.to_socket_addrs()?.collect();
    if addresses.is_empty() {
        return Err(RpcError::validation("TCP bind resolved no addresses"));
    }
    #[cfg(feature = "tls")]
    let tls = tls_config(&config)?;
    #[cfg(not(feature = "tls"))]
    if config.tls_cert.is_some()
        || config.tls_key.is_some()
        || addresses.iter().any(|address| !address.ip().is_loopback())
    {
        return Err(RpcError::new(
            "tls_feature_required",
            "TLS configuration and remote TCP require the tls feature",
        ));
    }
    #[cfg(feature = "tls")]
    if addresses.iter().any(|address| !address.ip().is_loopback())
        && tls.is_none()
    {
        return Err(RpcError::validation("remote TCP requires TLS"));
    }
    let tcp = TcpListener::bind(addresses.as_slice())?;
    tcp.set_nonblocking(true)?;
    let local = config
        .unix_socket
        .as_ref()
        .map(|path| os::host().listen(path))
        .transpose()?;
    let registry =
        Registry::new(service.controller().clone(), &config, stop.clone());
    let udp =
        crate::server::udp::spawn(&config, stop.clone(), registry.clone())?;
    let count = Arc::new(AtomicUsize::new(0));
    let mut handles = vec![udp];
    let service_tcp = service.clone();
    let config_tcp = config.clone();
    let stop_tcp = stop.clone();
    let registry_tcp = registry.clone();
    let count_tcp = count.clone();
    let listener_thread = thread::Builder::new().name("vu1-tcp".into()).spawn(move || {
        let mut workers = Vec::new();
        while !stop_tcp.load(Ordering::Acquire) {
            reap(&mut workers, false);
            match tcp.accept() {
                Ok((socket, _)) => {
                    let Some(permit) = permit(&count_tcp, config_tcp.max_connections) else { drop(socket); continue; };
                    let tick = config_tcp.io_timeout.min(Duration::from_millis(100));
                    // Some OSes (macOS) let accepted sockets inherit the listener's non-blocking mode.
                    if socket.set_nonblocking(false).is_err() || socket.set_read_timeout(Some(tick)).is_err() || socket.set_write_timeout(Some(config_tcp.io_timeout)).is_err() { continue; }
                    let service = service_tcp.clone(); let config = config_tcp.clone(); let stop = stop_tcp.clone(); let registry = registry_tcp.clone();
                    #[cfg(feature = "tls")]
                    let tls = tls.clone();
                    match thread::Builder::new().name("vu1-connection".into()).spawn(move || {
                        let _permit = permit;
                        #[cfg(feature = "tls")]
                        if let Some(tls) = tls {
                            match rustls::ServerConnection::new(tls) {
                                Ok(connection) => {
                                    let mut socket = rustls::StreamOwned::new(connection, socket);
                                    let deadline = Instant::now() + config.io_timeout;
                                    while socket.conn.is_handshaking() && !stop.load(Ordering::Acquire) && Instant::now() < deadline {
                                        let mut bounded = DeadlineIo { io: &mut socket.sock, deadline: Some(deadline), write_deadline: None, timeout: config.io_timeout, stop: stop.clone() };
                                        match socket.conn.complete_io(&mut bounded) {
                                            Ok(_) => {}, Err(error) if matches!(error.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => {}, Err(_) => return,
                                        }
                                    }
                                    if socket.conn.is_handshaking() { return; }
                                    let _ = serve_connection(&mut socket, &service, &config, stop, &registry);
                                    // close_notify lets peers distinguish a finished exchange from truncation;
                                    // the socket write timeout bounds this best-effort flush.
                                    socket.conn.send_close_notify();
                                    while socket.conn.wants_write() {
                                        if !matches!(socket.conn.write_tls(&mut socket.sock), Ok(written) if written > 0) { break; }
                                    }
                                }
                                Err(error) => tracing::warn!(%error, "TLS connection failed"),
                            }
                            return;
                        }
                        let _ = serve_connection(socket, &service, &config, stop, &registry);
                    }) { Ok(worker) => workers.push(worker), Err(error) => tracing::warn!(%error, "connection worker creation failed") }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(10)),
                Err(error) => { tracing::warn!(%error, "TCP accept failed"); stop_tcp.store(true, Ordering::Release); }
            }
        }
        registry_tcp.sweep(); reap(&mut workers, true);
    });
    match listener_thread {
        Ok(handle) => handles.push(handle),
        Err(error) => {
            stop.store(true, Ordering::Release);
            for handle in handles {
                let _ = handle.join();
            }
            return Err(error.into());
        }
    }
    if let Some(local) = local {
        let failure_stop = stop.clone();
        let listener_thread = thread::Builder::new().name("vu1-unix".into()).spawn(move || {
            let mut workers = Vec::new();
            while !stop.load(Ordering::Acquire) {
                reap(&mut workers, false);
                match local.accept() {
                    Ok(socket) => {
                        let Some(permit) = permit(&count, config.max_connections) else { drop(socket); continue; };
                        let tick = config.io_timeout.min(Duration::from_millis(100));
                        if socket.set_read_timeout(Some(tick)).is_err() || socket.set_write_timeout(Some(config.io_timeout)).is_err() { continue; }
                        let service = service.clone(); let config = config.clone(); let stop = stop.clone(); let registry = registry.clone();
                        match thread::Builder::new().name("vu1-connection".into()).spawn(move || { let _permit = permit; let _ = serve_connection(socket, &service, &config, stop, &registry); }) { Ok(worker) => workers.push(worker), Err(error) => tracing::warn!(%error, "connection worker creation failed") }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(10)),
                    Err(error) => { tracing::warn!(%error, "Unix accept failed"); stop.store(true, Ordering::Release); }
                }
            }
            registry.sweep(); reap(&mut workers, true);
        });
        match listener_thread {
            Ok(handle) => handles.push(handle),
            Err(error) => {
                failure_stop.store(true, Ordering::Release);
                for handle in handles {
                    let _ = handle.join();
                }
                return Err(error.into());
            }
        }
    }
    Ok(handles)
}
