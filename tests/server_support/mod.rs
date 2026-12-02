//! Shared by the network test files: an emulated hub, listener harness and
//! HTTP/stream helpers.
#![allow(dead_code)]
use std::collections::VecDeque;
use std::io::{
    self,
    BufRead,
    Write,
};
use std::net::{
    TcpListener,
    TcpStream,
    UdpSocket,
};
use std::ops::Deref;
use std::path::{
    Path,
    PathBuf,
};
use std::sync::atomic::{
    AtomicBool,
    AtomicU64,
    Ordering,
};
use std::sync::{
    Arc,
    Mutex,
};
use std::time::{
    Duration,
    Instant,
};
use std::{
    fs,
    thread,
};

use serde_json::{
    Value,
    json,
};
use vu1ctl::serial::os::SerialPorts;
use vu1ctl::serial::transport::{
    SerialPortPath,
    Transport,
};
use vu1ctl::serial::{
    Controller,
    ControllerConfig,
};
use vu1ctl::server::client::Client;
use vu1ctl::server::config::{
    BindAddress,
    Config,
};
use vu1ctl::server::http;
use vu1ctl::server::rpc::{
    self,
    Request,
    RequestId,
    Response,
};
use vu1ctl::server::service::Service;
use vu1ctl::server::store::{
    Store,
    StoreCapacity,
    store_capacity,
};
use vu1ctl::server::stream::{
    Agreement,
    Delimiter,
    Encoding,
    Field,
    Selection,
    StreamId,
};
use vu1ctl::server::target::Target;

pub const UID: &str = "000102030405060708090a0b";
pub static NEXT: AtomicU64 = AtomicU64::new(1);
pub fn selection(field: Field) -> Selection {
    Selection {
        uid: UID.parse().unwrap(),
        field,
        encoding: if field == Field::Needle {
            Encoding::Binary
        }
        else {
            Encoding::Decimal
        },
        delimiter: Delimiter::make(255),
        keepalive: true,
    }
}
pub fn id(raw: u64) -> RequestId {
    RequestId::make(raw)
}
/// A name this OS accepts as a serial port; the emulator never opens it.
pub fn emulated_port() -> Option<SerialPortPath> {
    let serial = vu1ctl::serial::os::host();
    Some(
        [
            "/dev/tty-emulated",
            "COM9",
        ]
        .into_iter()
        .find_map(|name| serial.parse_name(name))
        .unwrap(),
    )
}

pub struct Emulator {
    input: Vec<u8>,
    output: VecDeque<u8>,
    writes: Arc<Mutex<Vec<Vec<u8>>>>,
    nak: bool,
    ready_at: Option<Instant>,
}
impl Transport for Emulator {
    fn read(
        &mut self,
        buffer: &mut [u8],
        timeout: Duration,
    ) -> io::Result<usize> {
        if let Some(ready) = self.ready_at {
            let remaining = ready.saturating_duration_since(Instant::now());
            if !remaining.is_zero() {
                thread::sleep(timeout.min(remaining));
            }
            if Instant::now() < ready {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.ready_at = None;
        }
        if self.output.is_empty() {
            thread::sleep(timeout.min(Duration::from_millis(1)));
            return Err(io::ErrorKind::TimedOut.into());
        }
        let length = self.output.len().min(buffer.len());
        for byte in &mut buffer[..length] {
            *byte = self.output.pop_front().unwrap();
        }
        Ok(length)
    }
    fn write(
        &mut self,
        bytes: &[u8],
        _timeout: Duration,
    ) -> io::Result<usize> {
        self.input.extend_from_slice(bytes);
        while let Some(end) = self.input.iter().position(|byte| *byte == b'\n')
        {
            let line: Vec<_> = self.input.drain(..=end).collect();
            self.writes.lock().unwrap().push(line.clone());
            let command = u8::from_str_radix(
                std::str::from_utf8(&line[1..3]).unwrap(),
                16,
            )
            .unwrap();
            if self.nak && !matches!(command, 0x07 | 0x0b) {
                self.ready_at =
                    Some(Instant::now() + Duration::from_millis(25));
            }
            let (kind, payload): (u8, Vec<u8>) = match command {
                0x07 => (3, vec![1]),
                0x0b => (2, (0..12).collect()),
                _ => (
                    5,
                    vec![
                        0,
                        0,
                        0,
                        if self.nak { 1 } else { 0 },
                    ],
                ),
            };
            let mut reply =
                format!("<{command:02X}{kind:02X}{:04X}", payload.len());
            for byte in payload {
                reply.push_str(&format!("{byte:02X}"));
            }
            reply.push_str("\r\n");
            self.output.extend(reply.bytes());
        }
        Ok(bytes.len())
    }
    fn clear_input(&mut self) -> io::Result<()> {
        self.output.clear();
        Ok(())
    }
}
pub fn controller(nak: bool) -> (Controller, Arc<Mutex<Vec<Vec<u8>>>>) {
    let writes = Arc::new(Mutex::new(Vec::new()));
    let config = ControllerConfig {
        update_interval: Duration::from_millis(1),
        reply_timeout: Duration::from_millis(100),
        operation_timeout: Duration::from_secs(1),
        image_chunk_interval: Duration::from_millis(1),
        retry_initial: Duration::from_millis(10),
        retry_max: Duration::from_millis(10),
        ..Default::default()
    };
    let controller = Controller::with_transport(
        Emulator {
            input: Vec::new(),
            output: VecDeque::new(),
            writes: writes.clone(),
            nak,
            ready_at: None,
        },
        config,
    )
    .unwrap();
    (controller, writes)
}
pub fn root() -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "vu1-network-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&path).unwrap();
    path
}
/// A loopback port free for TCP and UDP when chosen; see `listen` for the
/// window after.
pub fn free_address() -> BindAddress {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let udp = UdpSocket::bind(address).unwrap();
    drop(udp);
    drop(listener);
    BindAddress::try_make(address.to_string()).unwrap()
}
/// Starts the listeners on a free loopback port and sets `config.tcp_bind`
/// to it. Another process can take the port between choosing and binding it;
/// the bind then fails with `transport_unavailable` and a fresh port is tried.
pub fn listen(
    service: Service,
    config: &mut Config,
    stop: &Arc<AtomicBool>,
) -> Vec<thread::JoinHandle<()>> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        config.tcp_bind = free_address();
        match http::run_listeners(service.clone(), config.clone(), stop.clone())
        {
            Ok(handles) => return handles,
            Err(error)
                if error.code == "transport_unavailable" && attempt < 5 => {}
            Err(error) => panic!("listeners did not start: {error}"),
        }
    }
}
/// The harness state directory, removed when dropped. Declared after
/// `service` in `Harness` so the store's open owner lock is released first:
/// Windows refuses to delete an open file.
pub struct Root(PathBuf);
impl Deref for Root {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}
impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
pub struct Harness {
    pub service: Service,
    pub config: Config,
    pub stop: Arc<AtomicBool>,
    pub handles: Vec<thread::JoinHandle<()>>,
    pub root: Root,
}
impl Harness {
    pub fn new(unix: bool) -> Self {
        let root = Root(root());
        let (controller, _) = controller(false);
        let store = Store::open(
            &root,
            store_capacity!(8),
            Config::default().store_timeout,
        )
        .unwrap();
        let service = Service::new(controller, store);
        let mut config = Config {
            serial_port: emulated_port(),
            unix_socket: unix.then(|| root.join("vu1.sock")),
            io_timeout: Duration::from_millis(300),
            keepalive_interval: Duration::from_millis(25),
            idle_timeout: Duration::from_millis(500),
            delivery_timeout: Duration::from_millis(500),
            ..Default::default()
        };
        let stop = Arc::new(AtomicBool::new(false));
        let handles = listen(service.clone(), &mut config, &stop);
        Self {
            service,
            config,
            stop,
            handles,
            root,
        }
    }
    pub fn target(&self) -> Target {
        Target::parse(Some(&self.config.tcp_bind)).unwrap()
    }
    pub fn socket(&self) -> TcpStream {
        let socket = TcpStream::connect(self.config.tcp_bind.as_str()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        socket
    }
    pub fn command(
        &self,
        operation: &str,
        arguments: Value,
    ) -> Value {
        let mut client =
            Client::connect(&self.target(), Duration::from_secs(2)).unwrap();
        client
            .request(Request::new(id(77), operation, arguments))
            .unwrap()
            .into_result()
            .unwrap()
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for handle in self.handles.drain(..) {
            handle.join().unwrap();
        }
        self.service
            .controller()
            .shutdown(false, Duration::from_secs(2))
            .unwrap();
        // `root` is removed after this, once the fields have dropped.
    }
}
pub fn http_response(reader: &mut impl BufRead) -> (u16, Value) {
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let status = line.split(' ').nth(1).unwrap().parse().unwrap();
    let mut length = None;
    loop {
        line.clear();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = Some(value.trim().parse::<usize>().unwrap());
        }
    }
    let mut body = vec![0; length.unwrap()];
    reader.read_exact(&mut body).unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}
pub fn post(
    socket: &mut TcpStream,
    path: &str,
    media: Option<&str>,
    body: &[u8],
    close: bool,
) {
    write!(socket, "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nConnection: {}\r\n", body.len(), if close { "close" } else { "keep-alive" }).unwrap();
    if let Some(media) = media {
        write!(socket, "Content-Type: {media}\r\n").unwrap();
    }
    socket.write_all(b"\r\n").unwrap();
    socket.write_all(body).unwrap();
    socket.flush().unwrap();
}
pub fn raw_stream(
    harness: &Harness,
    selected: Selection,
) -> (TcpStream, Agreement) {
    let mut socket = harness.socket();
    rpc::write_frame(
        &mut socket,
        &Request::new(
            id(1),
            "stream.open",
            serde_json::to_value(selected).unwrap(),
        ),
    )
    .unwrap();
    let response: Response = rpc::read_frame(&mut socket).unwrap().unwrap();
    let agreement =
        serde_json::from_value(response.into_result().unwrap()).unwrap();
    (socket, agreement)
}
pub fn status_until(
    harness: &Harness,
    id: StreamId,
    predicate: impl Fn(&Value) -> bool,
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let value = harness.command("stream.status", json!({"stream_id":id}));
        if predicate(&value) {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "stream status did not settle: {value}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}
