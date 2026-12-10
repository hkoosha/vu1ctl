//! The `lhm` source: LibreHardwareMonitor's web server JSON (`data.json`),
//! fetched over plain HTTP and mapped to `CHIP/SUBFEATURE` readings.
use std::collections::{
    BTreeMap,
    BTreeSet,
};
use std::io::{
    self,
    BufRead,
    BufReader,
    Read,
    Write,
};
use std::net::{
    SocketAddr,
    TcpStream,
    ToSocketAddrs,
};
use std::time::{
    Duration,
    Instant,
};

use serde::Deserialize;

use super::binding::SensorValue;
use super::reading::{
    ChipName,
    Reading,
    SensorId,
    SubfeatureName,
    describe,
};
use crate::control::error::CommandError;
use crate::os::SensorBackend;

/// Where LibreHardwareMonitor serves `data.json` unless `lhm_url` says
/// otherwise; its web server listens on port 8085 by default.
pub const DEFAULT_URL: &str = "http://127.0.0.1:8085/data.json";
/// Largest `data.json` accepted.
pub const MAX_BODY: usize = 4 * 1024 * 1024;
/// Largest status line, header line or chunk-size line accepted.
const MAX_LINE: u64 = 8 * 1024;
/// Most header lines accepted in one answer (trailers included).
const MAX_HEADERS: usize = 100;

/// `http://HOST[:PORT]/PATH` without credentials.
fn valid_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://")
    else {
        return false;
    };
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    !authority.is_empty() && path.starts_with('/') && !authority.contains('@')
}
/// LibreHardwareMonitor's `data.json` URL: `http://HOST[:PORT]/PATH`, printable
/// ASCII without credentials, at most 2048 bytes.
#[typekin::text(
    len = ..=2048,
    chars = ascii_graphic,
    valid = valid_url,
    error = LhmUrlError,
    with = serde,
)]
pub struct LhmUrl(String);
impl Default for LhmUrl {
    fn default() -> Self {
        Self::try_from_str(DEFAULT_URL)
            .expect("the default LibreHardwareMonitor URL is valid")
    }
}

fn source_error(message: impl Into<String>) -> CommandError {
    CommandError::new("sensor_source", message)
}

/// LibreHardwareMonitor's web server, asked for every reading once per
/// `list` or `sample`, each fetch within `timeout`.
#[derive(Clone, Debug)]
pub struct Lhm {
    url: LhmUrl,
    timeout: Duration,
}
impl Lhm {
    pub fn new(
        url: LhmUrl,
        timeout: Duration,
    ) -> Self {
        Self { url, timeout }
    }
    /// The body of a `200` answer to `GET url`.
    fn fetch(&self) -> Result<Vec<u8>, CommandError> {
        let url = self.url.as_str();
        let rest = url
            .strip_prefix("http://")
            .expect("an LhmUrl starts with http://");
        let (authority, path) =
            rest.split_at(rest.find('/').expect("an LhmUrl has a path"));
        let deadline = Instant::now() + self.timeout;
        let stream = self.connect(authority, deadline)?;
        let mut stream = Timed { stream, deadline };
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {authority}\r\nAccept: application/json\r\nUser-Agent: vu1ctl\r\nConnection: close\r\n\r\n"
        );
        stream
            .write_all(request.as_bytes())
            .map_err(|e| self.io_error(e))?;
        let mut reader = BufReader::new(stream);
        let status = line(&mut reader).map_err(|e| self.io_error(e))?;
        let code = status
            .strip_prefix("HTTP/1.")
            .and_then(|rest| rest.split(' ').nth(1))
            .ok_or_else(|| {
                self.io_error(invalid_data(format!(
                    "status line {status:?} is not HTTP/1.x"
                )))
            })?;
        if code != "200" {
            return Err(source_error(format!(
                "LibreHardwareMonitor at {url} answered HTTP {}",
                status.split_once(' ').map_or("", |(_, rest)| rest)
            )));
        }
        let headers = headers(&mut reader).map_err(|e| self.io_error(e))?;
        let chunked = headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
        });
        let length = headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .map(|(_, value)| {
                value.parse::<u64>().map_err(|_| {
                    self.io_error(invalid_data(format!(
                        "Content-Length {value:?} is not a number"
                    )))
                })
            })
            .transpose()?;
        let too_large = || {
            source_error(format!(
                "LibreHardwareMonitor at {url} sent more than {} MiB",
                MAX_BODY / (1024 * 1024)
            ))
        };
        let body = if chunked {
            dechunk(&mut reader).map_err(|e| self.io_error(e))?
        }
        else if let Some(length) = length {
            if length > MAX_BODY as u64 {
                return Err(too_large());
            }
            let mut body = vec![0; length as usize];
            reader.read_exact(&mut body).map_err(|e| self.io_error(e))?;
            body
        }
        else {
            let mut body = Vec::new();
            reader
                .take(MAX_BODY as u64 + 1)
                .read_to_end(&mut body)
                .map_err(|e| self.io_error(e))?;
            body
        };
        if body.len() > MAX_BODY {
            return Err(too_large());
        }
        Ok(body)
    }
    /// The first address of `authority` that accepts a connection.
    fn connect(
        &self,
        authority: &str,
        deadline: Instant,
    ) -> Result<TcpStream, CommandError> {
        let url = self.url.as_str();
        let (host, port) = split_authority(authority).ok_or_else(|| {
            source_error(format!("lhm_url {url}: invalid port"))
        })?;
        let addresses: Vec<SocketAddr> = (host, port)
            .to_socket_addrs()
            .map_err(|e| {
                source_error(format!(
                    "lhm_url {url}: cannot resolve {host}: {e}"
                ))
            })?
            .collect();
        let mut last = io::Error::new(
            io::ErrorKind::NotFound,
            format!("{host} has no address"),
        );
        for address in addresses {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                last = io::ErrorKind::TimedOut.into();
                break;
            }
            match TcpStream::connect_timeout(&address, remaining) {
                Ok(stream) => return Ok(stream),
                Err(error) => last = error,
            }
        }
        Err(self.io_error(last))
    }
    fn io_error(
        &self,
        error: io::Error,
    ) -> CommandError {
        let url = self.url.as_str();
        source_error(match error.kind() {
            io::ErrorKind::ConnectionRefused => format!(
                "LibreHardwareMonitor is not running or its web server is off at {url}: start it and enable Options → Remote Web Server → Run"
            ),
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => format!(
                "LibreHardwareMonitor at {url} did not answer within {:?}",
                self.timeout
            ),
            io::ErrorKind::UnexpectedEof => format!(
                "LibreHardwareMonitor at {url} closed the connection before the end of its answer"
            ),
            io::ErrorKind::InvalidData => format!(
                "LibreHardwareMonitor at {url} sent an invalid HTTP answer: {error}"
            ),
            _ => format!("cannot read LibreHardwareMonitor at {url}: {error}"),
        })
    }
}
impl SensorBackend for Lhm {
    fn list(&mut self) -> Result<Vec<Reading>, CommandError> {
        let readings = parse(&self.fetch()?)?;
        if readings.is_empty() {
            return Err(source_error(format!(
                "LibreHardwareMonitor at {} reports no temperature, fan, power or voltage sensors",
                self.url.as_str()
            )));
        }
        Ok(readings)
    }
    fn sample(
        &mut self,
        ids: &BTreeSet<SensorId>,
    ) -> Result<BTreeMap<SensorId, Option<SensorValue>>, CommandError> {
        let mut values = BTreeMap::new();
        for reading in self.list()? {
            if !ids.contains(&reading.id) {
                continue;
            }
            values
                .entry(reading.id)
                .and_modify(|value| *value = None)
                .or_insert(reading.value);
        }
        Ok(values)
    }
}

/// `HOST[:PORT]` or `[IPV6][:PORT]`, port 80 when absent.
fn split_authority(authority: &str) -> Option<(&str, u16)> {
    let (host, port) = match authority.strip_prefix('[') {
        Some(rest) => {
            let (host, rest) = rest.split_once(']')?;
            (host, rest.strip_prefix(':'))
        }
        None => match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        },
    };
    let port = match port {
        Some(port) => port.parse().ok()?,
        None => 80,
    };
    Some((host, port))
}

/// A stream whose reads and writes all end by `deadline`.
struct Timed {
    stream: TcpStream,
    deadline: Instant,
}
impl Timed {
    fn remaining(&self) -> io::Result<Duration> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(remaining)
    }
}
impl Read for Timed {
    fn read(
        &mut self,
        buf: &mut [u8],
    ) -> io::Result<usize> {
        let remaining = self.remaining()?;
        self.stream.set_read_timeout(Some(remaining))?;
        self.stream.read(buf)
    }
}
impl Write for Timed {
    fn write(
        &mut self,
        buf: &[u8],
    ) -> io::Result<usize> {
        let remaining = self.remaining()?;
        self.stream.set_write_timeout(Some(remaining))?;
        self.stream.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

fn invalid_data(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// One CRLF- (or LF-) terminated line of at most `MAX_LINE` bytes, without
/// its terminator.
fn line(reader: &mut impl BufRead) -> io::Result<String> {
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(MAX_LINE)
        .read_until(b'\n', &mut bytes)?;
    match bytes.pop() {
        Some(b'\n') => {}
        None => return Err(io::ErrorKind::UnexpectedEof.into()),
        Some(_) if bytes.len() + 1 < MAX_LINE as usize => {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Some(_) => {
            return Err(invalid_data(format!(
                "a line is longer than {MAX_LINE} bytes"
            )));
        }
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    String::from_utf8(bytes)
        .map_err(|_| invalid_data("the header is not UTF-8".to_owned()))
}

/// Header lines up to the empty line, as `(name, value)`.
fn headers(reader: &mut impl BufRead) -> io::Result<Vec<(String, String)>> {
    let mut headers = Vec::new();
    loop {
        let line = line(reader)?;
        if line.is_empty() {
            return Ok(headers);
        }
        if headers.len() == MAX_HEADERS {
            return Err(invalid_data(format!(
                "more than {MAX_HEADERS} header lines"
            )));
        }
        let (name, value) = line.split_once(':').ok_or_else(|| {
            invalid_data(format!("header line {line:?} has no ':'"))
        })?;
        headers.push((name.trim().to_owned(), value.trim().to_owned()));
    }
}

/// A `Transfer-Encoding: chunked` body of at most `MAX_BODY` bytes (one more
/// byte when larger, for the caller to reject).
fn dechunk(reader: &mut impl BufRead) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let size_line = line(reader)?;
        let size_text = size_line.split(';').next().unwrap_or("").trim();
        let size = u64::from_str_radix(size_text, 16).map_err(|_| {
            invalid_data(format!("chunk size {size_text:?} is not hexadecimal"))
        })?;
        if size == 0 {
            headers(reader)?;
            return Ok(body);
        }
        if body.len() as u64 + size > MAX_BODY as u64 {
            body.push(0);
            return Ok(body);
        }
        let read = reader.by_ref().take(size).read_to_end(&mut body)?;
        if read as u64 != size {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if !line(reader)?.is_empty() {
            return Err(invalid_data("a chunk overruns its size".to_owned()));
        }
    }
}

/// A node of LibreHardwareMonitor's sensor tree: the root, the computer,
/// hardware (with `HardwareId`), sensor type groups and sensors (with
/// `SensorId` and `Type`, LibreHardwareMonitor 0.9.0 and later).
#[derive(Deserialize)]
struct Node {
    #[serde(rename = "Text", default)]
    text: String,
    #[serde(rename = "Value", default)]
    value: Option<serde_json::Value>,
    /// Newer versions: the unformatted value, a number or (in some releases)
    /// a formatted string like `Value`; only a number is used.
    #[serde(rename = "RawValue", default)]
    raw_value: Option<serde_json::Value>,
    #[serde(rename = "SensorId", default)]
    sensor_id: Option<String>,
    #[serde(rename = "Type", default)]
    sensor_type: Option<String>,
    #[serde(rename = "Children", default)]
    children: Vec<Node>,
}

/// A sensor type that has a libsensors subfeature.
#[derive(Clone, Copy)]
enum Kind {
    Temperature,
    Fan,
    Power,
    Voltage,
}
impl Kind {
    fn of(name: &str) -> Option<Self> {
        [
            ("temperature", Self::Temperature),
            ("fan", Self::Fan),
            ("power", Self::Power),
            ("voltage", Self::Voltage),
        ]
        .into_iter()
        .find_map(|(text, kind)| {
            name.eq_ignore_ascii_case(text).then_some(kind)
        })
    }
    /// The libsensors input subfeature of LibreHardwareMonitor's per-type
    /// sensor index: channels count from 1, voltages (`in`) from 0.
    fn subfeature(
        self,
        index: u32,
    ) -> Option<String> {
        let (prefix, number) = match self {
            Self::Temperature => ("temp", index.checked_add(1)?),
            Self::Fan => ("fan", index.checked_add(1)?),
            Self::Power => ("power", index.checked_add(1)?),
            Self::Voltage => ("in", index),
        };
        Some(format!("{prefix}{number}_input"))
    }
    /// Decimals LibreHardwareMonitor formats this type with (`F3` volts,
    /// `F1` degrees and watts, `F0` RPM).
    fn decimals(self) -> usize {
        match self {
            Self::Temperature | Self::Power => 1,
            Self::Fan => 0,
            Self::Voltage => 3,
        }
    }
}

/// Maps LibreHardwareMonitor's `data.json` to readings, in tree order: a
/// sensor `SensorId` `/amdcpu/0/temperature/2` of `Type` `Temperature` becomes
/// `lhm-amdcpu-0/temp3_input` labeled with the sensor's `Text`. Temperature,
/// fan, power and voltage sensors map to `temp<n>`, `fan<n>`, `power<n>` (n =
/// index + 1) and `in<n>` (n = index); other types are skipped. Values are
/// the numeric `RawValue` when present, else `Value` as formatted in the
/// server's locale (`45.3 °C`, `45,3 °C`, `°F` converted); `-`, `NaN` and
/// anything else unparseable are unavailable.
pub fn parse(json: &[u8]) -> Result<Vec<Reading>, CommandError> {
    let root: Node = serde_json::from_slice(json).map_err(|e| {
        source_error(format!("LibreHardwareMonitor data.json is invalid: {e}"))
    })?;
    let mut readings = Vec::new();
    let mut sensor_ids = 0usize;
    let mut unnamed = 0usize;
    let mut pending = vec![&root];
    while let Some(node) = pending.pop() {
        pending.extend(node.children.iter().rev());
        let Some(sensor_id) = &node.sensor_id
        else {
            let valued = node.value.as_ref().and_then(|v| v.as_str());
            if node.children.is_empty() && valued.is_some_and(|v| !v.is_empty())
            {
                unnamed += 1;
            }
            continue;
        };
        sensor_ids += 1;
        if let Some(reading) = reading(node, sensor_id) {
            readings.push(reading);
        }
    }
    if sensor_ids == 0 && unnamed > 0 {
        return Err(source_error(
            "LibreHardwareMonitor's data.json has no \"SensorId\" fields: update LibreHardwareMonitor to 0.9.0 or later",
        ));
    }
    Ok(readings)
}

/// The reading of a sensor node, or None when its type has no subfeature or
/// its id does not make a valid name.
fn reading(
    node: &Node,
    sensor_id: &str,
) -> Option<Reading> {
    let (rest, index) = sensor_id.rsplit_once('/')?;
    let (hardware, type_segment) = rest.rsplit_once('/')?;
    let index: u32 = index.parse().ok()?;
    let kind = Kind::of(node.sensor_type.as_deref().unwrap_or(type_segment))?;
    let chip = chip_name(hardware)?;
    let (name, subfeature_kind) =
        SubfeatureName::recognized(kind.subfeature(index)?)?;
    let subfeature = describe(&name, subfeature_kind);
    let value = match &node.raw_value {
        Some(serde_json::Value::Number(raw)) => raw.as_f64(),
        _ => node.value.as_ref().and_then(|value| match value {
            serde_json::Value::String(text) => formatted(text, kind),
            serde_json::Value::Number(number) => number.as_f64(),
            _ => None,
        }),
    };
    Some(Reading::new(
        SensorId::from_parts(chip, name),
        node.text.clone(),
        value.and_then(|value| SensorValue::try_make(value).ok()),
        &subfeature,
    ))
}

/// `lhm-` and the hardware identifier with `/` as `-` (`/lpc/nct6798d/0` →
/// `lhm-lpc-nct6798d-0`), characters a chip name cannot hold as `_`.
fn chip_name(hardware: &str) -> Option<ChipName> {
    let hardware = hardware.strip_prefix('/')?;
    if hardware.is_empty() {
        return None;
    }
    let mapped: String = hardware
        .chars()
        .map(|c| match c {
            '/' => '-',
            '"' => '_',
            c if c.is_ascii_graphic() => c,
            _ => '_',
        })
        .collect();
    ChipName::try_from_str(&format!("lhm-{mapped}")).ok()
}

/// A value as LibreHardwareMonitor formats it: a number in the server's
/// locale and a unit. A lone `.` or `,` is the decimal separator unless three
/// digits follow it in a type not formatted with three decimals (then it
/// groups thousands, `1,234 RPM`); with both, the last one is decimal.
/// Temperatures in `°F` are converted to °C.
fn formatted(
    text: &str,
    kind: Kind,
) -> Option<f64> {
    let text = text.trim();
    let (negative, unsigned) = match text.chars().next()? {
        '-' | '\u{2212}' => (true, &text[text.chars().next()?.len_utf8()..]),
        '+' => (false, &text[1..]),
        _ => (false, text),
    };
    let end = unsigned
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == ','))
        .unwrap_or(unsigned.len());
    let (number, unit) = (&unsigned[..end], unsigned[end..].trim());
    if !number.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let separators: Vec<(usize, char)> = number
        .char_indices()
        .filter(|&(_, c)| c == '.' || c == ',')
        .collect();
    let decimal = match separators.as_slice() {
        [] => None,
        [(at, _)] => {
            let digits_after = number.len() - at - 1;
            (digits_after != 3 || kind.decimals() == 3).then_some(*at)
        }
        [
            ..,
            (at, last),
        ] => separators.iter().any(|(_, c)| c != last).then_some(*at),
    };
    let mut plain = String::with_capacity(number.len() + 1);
    if negative {
        plain.push('-');
    }
    for (at, c) in number.char_indices() {
        if c.is_ascii_digit() {
            plain.push(c);
        }
        else if Some(at) == decimal {
            plain.push('.');
        }
    }
    let value: f64 = plain.parse().ok()?;
    match (kind, unit) {
        (Kind::Temperature, "°F") => Some((value - 32.0) * 5.0 / 9.0),
        _ => Some(value),
    }
}
