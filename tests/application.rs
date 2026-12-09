use std::collections::{
    BTreeMap,
    BTreeSet,
    VecDeque,
};
use std::fs;
use std::io::{
    self,
    Cursor,
};
use std::path::PathBuf;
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

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{
    Value,
    json,
};
use vu1ctl::serial::controller::{
    Controller,
    ControllerConfig,
    DeliveryGeneration,
};
use vu1ctl::serial::device::{
    DialUid,
    HubText,
    MetadataFields,
};
use vu1ctl::serial::image;
use vu1ctl::serial::os::SerialPorts;
use vu1ctl::serial::transport::{
    SerialPortPath,
    Transport,
};
use vu1ctl::server::config::{
    BindAddress,
    Config,
};
use vu1ctl::server::direct;
use vu1ctl::server::rpc::{
    Request,
    RequestId,
    RpcVersion,
};
use vu1ctl::server::service::Service;
use vu1ctl::server::store::{
    DialName,
    MAX_SOURCE_BYTES,
    RecordPatch,
    Store,
    StoreCapacity,
    store_capacity,
};
use vu1ctl::server::stream::{
    Delimiter,
    Encoding,
    Field,
    Selection,
};
const UID: &str = "000102030405060708090a0b";
static NEXT: AtomicU64 = AtomicU64::new(1);
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "vu1-application-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn uid() -> DialUid {
    UID.parse().unwrap()
}
/// The production default: publication fsyncs a file and its directory, which
/// on shared CI storage can take well over a second.
fn store_timeout() -> Duration {
    Config::default().store_timeout
}
fn store(temp: &Temp) -> Store {
    Store::open(&temp.0, store_capacity!(8), store_timeout()).unwrap()
}
fn name(text: &str) -> Option<DialName> {
    Some(DialName::try_from_str(text).unwrap())
}
fn hub_text(text: &str) -> Option<HubText> {
    Some(HubText::try_from_str(text).unwrap())
}
/// A serial port name this OS accepts; the tests never open it.
fn port() -> &'static str {
    [
        "/dev/ttyUSB0",
        "COM3",
    ]
    .into_iter()
    .find(|name| vu1ctl::serial::os::host().parse_name(name).is_some())
    .unwrap()
}
fn serial_port(path: &str) -> SerialPortPath {
    SerialPortPath::try_from_str(path).unwrap()
}
fn bind(address: &str) -> BindAddress {
    BindAddress::try_from_str(address).unwrap()
}
fn delivery_generation(value: &Value) -> DeliveryGeneration {
    serde_json::from_value(value.clone()).unwrap()
}
fn request(
    operation: &str,
    arguments: Value,
) -> Request {
    Request {
        version: RpcVersion::CURRENT,
        id: RequestId::make(17),
        operation: operation.into(),
        arguments,
    }
}
fn close(store: &Store) {
    store.shutdown(store_timeout()).unwrap();
}

#[test]
fn config_is_explicit_bounded_and_has_no_auth_fields() {
    let temp = Temp::new();
    let path = temp.0.join("vu1.toml");
    let daemon = |body: &str| format!("version = 1\n\n[daemon]\n{body}\n");
    assert!(Config::load(&path).is_err());
    // Without a [daemon] table there is no serial port.
    fs::write(&path, "version = 1\n").unwrap();
    let error = Config::load(&path).unwrap_err().message;
    assert!(error.contains("[daemon] serial_port must be"), "{error}");
    // The daemon reads only its table: the sensors settings are not its own.
    fs::write(
        &path,
        format!(
            "version = 1\ninterval_ms = 500\n\n[daemon]\nserial_port = '{}'\n\n[[dial]]\nname = \"lamp\"\nuid = \"000102030405060708090a0b\"\nvalue = 5\n",
            port()
        ),
    )
    .unwrap();
    let config = Config::load(&path).unwrap();
    assert_eq!(config.tcp_bind.as_str(), "127.0.0.1:5340");
    assert_eq!(config.update_interval, Duration::from_millis(200));
    assert!(config.udp_bind.is_none());
    for bad in [
        format!("serial_port = '{}'\nmaster_key = 'legacy'", port()),
        format!("serial_port = '{}'\ntcp_bind = '0.0.0.0:5340'", port()),
        format!("serial_port = '{}'\nkeepalive_ms = 30000", port()),
        "serial_port = 'dev/ttyUSB0'".to_owned(),
    ] {
        fs::write(&path, daemon(&bad)).unwrap();
        assert!(Config::load(&path).is_err(), "accepted {bad}");
    }
    // Ranges owned by the field types fail TOML decoding, which names the line
    // and the type's range.
    for (field, bad, why) in [
        (
            "max_connections",
            "0",
            "ConnectionLimit: value not in 1..=1024",
        ),
        (
            "io_timeout_ms",
            "0",
            "ConfigMillis: millis not in 1..=300_000: 0",
        ),
        (
            "io_timeout_ms",
            "300001",
            "ConfigMillis: millis not in 1..=300_000: 300001",
        ),
        (
            "tcp_bind",
            "'127.0.0.1:0'",
            "BindAddress: value rejected by has_port",
        ),
        (
            "udp_bind",
            "'localhost:5340'",
            "BindAddress: text not a SocketAddr",
        ),
        ("max_header_bytes", "1023", "HeaderLimit: value not in"),
        ("max_body_bytes", "8388609", "BodyLimit: value not in"),
        ("serial_capacity", "1025", "SerialCapacity: value not in"),
        (
            "delivery_result_capacity",
            "65537",
            "DeliveryRetention: value not in",
        ),
        (
            "store_capacity",
            "0",
            "StoreCapacity: value not in 1..=1024",
        ),
        ("serial_port", "''", "SerialPortPath: length not in 1.."),
    ] {
        let source = if field == "serial_port" {
            format!("{field} = {bad}")
        }
        else {
            format!("serial_port = '{}'\n{field} = {bad}", port())
        };
        fs::write(&path, daemon(&source)).unwrap();
        let error = Config::load(&path).unwrap_err();
        assert!(
            error.message.contains(&format!("{field} = {bad}"))
                && error.message.contains(why),
            "{source}: {}",
            error.message
        );
    }
    assert!(Config::load(std::path::Path::new("vu1.toml")).is_err());
    let mut config = Config {
        serial_port: Some(serial_port(port())),
        udp_bind: Some(bind("0.0.0.0:5340")),
        ..Default::default()
    };
    assert!(config.validate().is_err());
    config.allow_remote_udp = true;
    assert!(config.validate().is_ok());
}
#[test]
fn tls_configuration_requires_feature_and_complete_pair() {
    let mut config = Config {
        serial_port: Some(serial_port(port())),
        tcp_bind: bind("0.0.0.0:5340"),
        udp_bind: Some(bind("127.0.0.1:5340")),
        tls_cert: Some(std::env::temp_dir().join("cert.pem")),
        ..Default::default()
    };
    assert!(config.validate().is_err());
    config.tls_key = Some(std::env::temp_dir().join("key.pem"));
    assert_eq!(config.validate().is_ok(), cfg!(feature = "tls"));
}
#[test]
fn durable_metadata_restart_exclusive_ownership_and_independent_instances() {
    let first = Temp::new();
    let second = Temp::new();
    let a = store(&first);
    let b = store(&second);
    assert!(
        Store::open(&first.0, store_capacity!(1), store_timeout()).is_err()
    );
    a.patch(
        uid(),
        RecordPatch {
            name: name("My Dial"),
            metadata: MetadataFields {
                build: hub_text("build-one"),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    assert!(b.record(uid()).unwrap().is_none());
    close(&a);
    let reopened = store(&first);
    let record = reopened.record(uid()).unwrap().unwrap();
    assert_eq!(record.name.as_str(), "My Dial");
    assert_eq!(record.metadata.build.as_deref(), Some("build-one"));
    assert!(record.metadata.firmware.is_none());
    assert_eq!(record.generation.raw(), 1);
    close(&reopened);
    close(&b);
}
#[test]
fn owner_merges_concurrent_metadata_patches_without_lost_fields() {
    let temp = Temp::new();
    let storage = store(&temp);
    let a = storage.clone();
    let b = storage.clone();
    let first = std::thread::spawn(move || {
        a.patch(
            uid(),
            RecordPatch {
                name: name("Concurrent Name"),
                ..Default::default()
            },
        )
        .unwrap()
    });
    let second = std::thread::spawn(move || {
        b.patch(
            uid(),
            RecordPatch {
                metadata: MetadataFields {
                    firmware: hub_text("fw"),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap()
    });
    first.join().unwrap();
    second.join().unwrap();
    let record = storage.record(uid()).unwrap().unwrap();
    assert_eq!(record.name.as_str(), "Concurrent Name");
    assert_eq!(record.metadata.firmware.as_deref(), Some("fw"));
    assert_eq!(record.generation.raw(), 2);
    close(&storage);
}
#[test]
fn failed_publication_keeps_old_complete_file_and_cached_record() {
    let temp = Temp::new();
    let storage = store(&temp);
    storage
        .patch(
            uid(),
            RecordPatch {
                name: name("Original"),
                ..Default::default()
            },
        )
        .unwrap();
    let original = fs::read(temp.0.join(format!("dials/{UID}.toml"))).unwrap();
    fs::rename(temp.0.join("dials"), temp.0.join("saved-dials")).unwrap();
    fs::write(temp.0.join("dials"), b"not a directory").unwrap();
    assert!(
        storage
            .patch(
                uid(),
                RecordPatch {
                    name: name("Replacement"),
                    ..Default::default()
                }
            )
            .is_err()
    );
    assert_eq!(
        storage.record(uid()).unwrap().unwrap().name.as_str(),
        "Original"
    );
    assert_eq!(
        fs::read(temp.0.join(format!("saved-dials/{UID}.toml"))).unwrap(),
        original
    );
    fs::remove_file(temp.0.join("dials")).unwrap();
    fs::rename(temp.0.join("saved-dials"), temp.0.join("dials")).unwrap();
    close(&storage);
    let reopened = store(&temp);
    assert_eq!(
        reopened.record(uid()).unwrap().unwrap().name.as_str(),
        "Original"
    );
    close(&reopened);
}
#[test]
fn malformed_noncanonical_mismatched_and_oversized_state_fails_load() {
    for (filename,source) in [(format!("{UID}.toml"),"garbage".to_string()), ("ABCDEFABCDEFABCDEFABCDEF.toml".into(),format!("version=1\nuid='{UID}'\nname='Valid'\ngeneration=0")),
        (format!("{UID}.toml"),"version=1\nuid='ffffffffffffffffffffffff'\nname='Valid'\ngeneration=0".into()),
        (format!("{UID}.toml"),format!("version=9\nuid='{UID}'\nname='Valid'\ngeneration=0")),
        (format!("{UID}.toml"),format!("version=1\nuid='{UID}'\nname='Valid'\ngeneration=0\n[easing]\nneedle_step=-1\nneedle_period=50\nbacklight_step=10\nbacklight_period=50")),
        (format!("{UID}.toml"),"x".repeat(65537))] {
        let temp=Temp::new();let storage=store(&temp);close(&storage);fs::write(temp.0.join("dials").join(filename),source).unwrap();assert!(Store::open(&temp.0,store_capacity!(8),store_timeout()).is_err());
    }
}
fn source(gray: u8) -> Vec<u8> {
    use ::image::ImageEncoder;
    let mut result = Vec::new();
    ::image::codecs::png::PngEncoder::new(&mut result)
        .write_image(
            &vec![gray; 200 * 144],
            200,
            144,
            ::image::ExtendedColorType::L8,
        )
        .unwrap();
    result
}
// A valid PNG permits a trailing four-byte checksum fixture; solve CRC32 over GF(2), not a probabilistic collision search.
fn crc_source(
    mut source: Vec<u8>,
    target: u32,
) -> Vec<u8> {
    let end = source.len();
    source.extend_from_slice(&[0; 4]);
    let baseline = crc32fast::hash(&source);
    let mut basis = [None; 32];
    for bit in 0..32 {
        source[end + bit / 8] ^= 1 << (bit % 8);
        let mut vector = crc32fast::hash(&source) ^ baseline;
        source[end + bit / 8] ^= 1 << (bit % 8);
        let mut combination = 1u32 << bit;
        for pivot in (0..32).rev() {
            if vector & (1u32 << pivot) == 0 {
                continue;
            }
            if let Some((v, c)) = basis[pivot] {
                vector ^= v;
                combination ^= c;
            }
            else {
                basis[pivot] = Some((vector, combination));
                break;
            }
        }
    }
    let mut vector = target ^ baseline;
    let mut combination = 0u32;
    for pivot in (0..32).rev() {
        if vector & (1u32 << pivot) != 0 {
            let (v, c) = basis[pivot].unwrap();
            vector ^= v;
            combination ^= c;
        }
    }
    assert_eq!(vector, 0);
    for bit in 0..32 {
        if combination & (1u32 << bit) != 0 {
            source[end + bit / 8] ^= 1 << (bit % 8);
        }
    }
    assert_eq!(crc32fast::hash(&source), target);
    source
}
#[test]
fn image_crc_zero_byte_dedup_collisions_force_and_immutable_generations() {
    let temp = Temp::new();
    let storage = store(&temp);
    assert!(storage.image(uid()).unwrap().is_none());
    let first = crc_source(source(255), 0);
    let second = crc_source(source(0), 0);
    let prepared = image::prepare(&first).unwrap();
    let (saved, changed) = storage
        .publish_image(uid(), first.clone(), prepared.clone(), false)
        .unwrap();
    assert!(changed);
    assert_eq!(saved.crc.raw(), 0);
    assert!(saved.prepared.bytes().iter().all(|b| *b == 255));
    let (_, changed) = storage
        .publish_image(uid(), first.clone(), prepared.clone(), false)
        .unwrap();
    assert!(!changed);
    let (_, changed) = storage
        .publish_image(uid(), first.clone(), prepared, true)
        .unwrap();
    assert!(changed);
    let (replacement, changed) = storage
        .publish_image(
            uid(),
            second.clone(),
            image::prepare(&second).unwrap(),
            false,
        )
        .unwrap();
    assert!(changed);
    assert_eq!(replacement.crc.raw(), 0);
    assert_ne!(saved.source, replacement.source);
    assert!(replacement.prepared.bytes().iter().all(|b| *b == 0));
    assert!(saved.prepared.bytes().iter().all(|b| *b == 255));
    assert_eq!(saved.source.as_slice(), first.as_slice());
    close(&storage);
    let reopened = store(&temp);
    let current = reopened.image(uid()).unwrap().unwrap();
    assert_eq!(current.source.as_slice(), second.as_slice());
    assert_eq!(current.crc.raw(), 0);
    close(&reopened);
}

#[derive(Default)]
struct HubState {
    writes: Vec<(u8, Vec<u8>)>,
    fail: BTreeSet<u8>,
    empty: bool,
    provision_populates: bool,
    easing: [u32; 4],
    metadata: BTreeMap<u8, Vec<u8>>,
}
struct Hub {
    state: Arc<Mutex<HubState>>,
    reply: VecDeque<u8>,
}
impl Transport for Hub {
    fn write(
        &mut self,
        bytes: &[u8],
        _: Duration,
    ) -> io::Result<usize> {
        let text = std::str::from_utf8(bytes).unwrap().trim_end();
        let command = u8::from_str_radix(&text[1..3], 16).unwrap();
        let payload: Vec<u8> = text.as_bytes()[9..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|h| {
                u8::from_str_radix(std::str::from_utf8(h).unwrap(), 16).unwrap()
            })
            .collect();
        let mut state = self.state.lock().unwrap();
        state.writes.push((command, payload.clone()));
        let (kind, data) = if state.fail.contains(&command) {
            (5, 7u32.to_be_bytes().to_vec())
        }
        else {
            match command {
                0x07 => {
                    let mut map = vec![0; 100];
                    if !state.empty {
                        map[0] = 1;
                    }
                    (3, map)
                }
                0x0b => (2, (0..12).collect()),
                0x08 => {
                    if state.provision_populates {
                        state.empty = false;
                    }
                    (5, vec![0; 4])
                }
                0x18 => (
                    2,
                    state.easing.iter().flat_map(|v| v.to_be_bytes()).collect(),
                ),
                0x14..=0x17 => {
                    state.easing[(command - 0x14) as usize] =
                        u32::from_be_bytes(payload[1..5].try_into().unwrap());
                    (5, vec![0; 4])
                }
                0x19 | 0x20 | 0x21 | 0x22 => (
                    2,
                    state.metadata.get(&command).cloned().unwrap_or_else(
                        || format!("field-{command:02x}").into_bytes(),
                    ),
                ),
                0x11 => (2, 1100u32.to_be_bytes().to_vec()),
                0xf3 => (3, vec![10]),
                _ => (5, vec![0; 4]),
            }
        };
        let mut reply = format!("<{command:02X}{kind:02X}{:04X}", data.len());
        for byte in data {
            use std::fmt::Write;
            write!(&mut reply, "{byte:02X}").unwrap();
        }
        reply.push_str("\r\n");
        self.reply.extend(reply.bytes());
        Ok(bytes.len())
    }
    fn read(
        &mut self,
        buffer: &mut [u8],
        _: Duration,
    ) -> io::Result<usize> {
        let count = buffer.len().min(self.reply.len());
        if count == 0 {
            return Err(io::ErrorKind::TimedOut.into());
        }
        for byte in &mut buffer[..count] {
            *byte = self.reply.pop_front().unwrap();
        }
        Ok(count)
    }
    fn clear_input(&mut self) -> io::Result<()> {
        self.reply.clear();
        Ok(())
    }
}
fn controller(
    empty: bool,
    populates: bool,
) -> (Controller, Arc<Mutex<HubState>>) {
    let state = Arc::new(Mutex::new(HubState {
        empty,
        provision_populates: populates,
        easing: [
            5,
            50,
            10,
            50,
        ],
        ..Default::default()
    }));
    let config = ControllerConfig {
        update_interval: Duration::from_millis(1),
        reply_timeout: Duration::from_millis(20),
        operation_timeout: Duration::from_millis(200),
        image_chunk_interval: Duration::ZERO,
        provision_interval: Duration::ZERO,
        resync_timeout: Duration::from_millis(2),
        resync_quiet: Duration::from_millis(1),
        ..Default::default()
    };
    (
        Controller::with_transport(
            Hub {
                state: state.clone(),
                reply: VecDeque::new(),
            },
            config,
        )
        .unwrap(),
        state,
    )
}
#[test]
fn service_validation_unknown_operations_and_unfiltered_reads_never_touch_hardware()
 {
    let temp = Temp::new();
    let storage = store(&temp);
    let (controller, hub) = controller(false, false);
    let service = Service::new(controller.clone(), storage.clone());
    let baseline = hub.lock().unwrap().writes.len();
    for (operation, args) in [
        ("dial.set", json!({"uid":UID,"value":101})),
        ("dial.set", json!({"uid":UID,"value":"abc"})),
        (
            "dial.backlight",
            json!({"uid":UID,"red":256,"green":0,"blue":0}),
        ),
        (
            "dial.backlight",
            json!({"uid":UID,"red":0,"green":0,"blue":0,"white":0}),
        ),
        ("dial.easing.set", json!({"uid":UID,"target":"needle"})),
        ("dial.name", json!({"uid":UID,"name":"../../bad"})),
        ("dial.raw", json!({"uid":UID,"value":65536})),
        ("dial.set", json!({"uid":"bad","value":50})),
        ("dial.calibrate", json!({"uid":UID,"value":-1,"half":true})),
        ("dial.image.set", json!({"uid":UID,"source_base64":"!"})),
        ("dial.set", json!({"uid":UID,"value":0,"token":"ignored?"})),
    ] {
        assert!(
            service.handle(request(operation, args)).error.is_some(),
            "accepted {operation}"
        );
    }
    let unknown = service.handle(request("auth.login", json!({})));
    assert_eq!(unknown.error.unwrap().code, "unknown_operation");
    assert_eq!(hub.lock().unwrap().writes.len(), baseline);
    let list = service
        .handle(request("dial.list", json!({})))
        .result
        .unwrap();
    assert_eq!(list["count"], 1);
    assert_eq!(list["dials"][0]["uid"], UID);
    assert!(
        service
            .handle(request("dial.name", json!({"uid":UID,"name":"All Peers"})))
            .error
            .is_none()
    );
    assert_eq!(
        service
            .handle(request("dial.show", json!({"uid":UID})))
            .result
            .unwrap()["name"],
        "All Peers"
    );
    controller.shutdown(false, Duration::from_secs(1)).unwrap();
    close(&storage);
}
#[test]
fn hardware_failures_are_typed_and_do_not_persist_failed_settings() {
    let temp = Temp::new();
    let storage = store(&temp);
    let (controller, hub) = controller(false, false);
    let service = Service::new(controller.clone(), storage.clone());
    assert!(
        service
            .handle(request("dial.easing.get", json!({"uid":UID})))
            .error
            .is_none()
    );
    let old = storage.record(uid()).unwrap().unwrap().easing.unwrap();
    hub.lock().unwrap().fail.insert(0x14);
    let response = service.handle(request(
        "dial.easing.set",
        json!({"uid":UID,"target":"needle","step":20}),
    ));
    let error = response.error.unwrap();
    assert!(error.details.is_some());
    assert_eq!(storage.record(uid()).unwrap().unwrap().easing.unwrap(), old);
    hub.lock().unwrap().fail.clear();
    hub.lock().unwrap().fail.insert(0x06);
    assert!(
        service
            .handle(request(
                "dial.calibrate",
                json!({"uid":UID,"value":32768,"half":true})
            ))
            .error
            .is_some()
    );
    assert_eq!(storage.record(uid()).unwrap().unwrap().easing.unwrap(), old);
    controller.shutdown(false, Duration::from_secs(1)).unwrap();
    close(&storage);
}
#[test]
fn partial_reload_persists_only_successfully_read_metadata() {
    let temp = Temp::new();
    let storage = store(&temp);
    let (controller, hub) = controller(false, false);
    hub.lock().unwrap().fail.insert(0x20);
    let service = Service::new(controller.clone(), storage.clone());
    let response = service.handle(request("dial.reload", json!({"uid":UID})));
    assert!(response.error.is_some());
    let record = storage.record(uid()).unwrap().unwrap();
    assert_eq!(record.metadata.build.as_deref(), Some("field-19"));
    assert!(record.metadata.firmware.is_none());
    assert!(record.easing.is_none());
    controller.shutdown(false, Duration::from_secs(1)).unwrap();
    close(&storage);
}
#[test]
fn startup_provisions_even_with_dials_online_and_merges_metadata() {
    // Rounds repeat until two bring no new dial: three rounds for a bus whose
    // map stops changing after the first.
    for (empty, populates, provision, expected) in [
        (false, false, true, 3),
        (true, true, true, 3),
        (false, false, false, 0),
    ] {
        let temp = Temp::new();
        let storage = store(&temp);
        storage
            .patch(
                uid(),
                RecordPatch {
                    name: name("Retained Name"),
                    ..Default::default()
                },
            )
            .unwrap();
        let (controller, hub) = controller(empty, populates);
        let service = Service::new(controller.clone(), storage.clone());
        service
            .startup(
                provision.then_some(Duration::from_secs(1)),
                Duration::from_secs(1),
            )
            .unwrap();
        let state = hub.lock().unwrap();
        assert_eq!(
            state.writes.iter().filter(|(c, _)| *c == 0x08).count(),
            expected
        );
        assert!(
            state
                .writes
                .iter()
                .any(|(c, p)| *c == 0x03 && p.last() == Some(&0))
        );
        drop(state);
        let snapshot = controller.snapshot().pop().unwrap();
        assert_eq!(snapshot.confirmed_value.unwrap().raw(), 0);
        assert_eq!(snapshot.confirmed_backlight.unwrap(), Default::default());
        assert_eq!(
            storage.record(uid()).unwrap().unwrap().name.as_str(),
            "Retained Name"
        );
        assert!(
            storage
                .record(uid())
                .unwrap()
                .unwrap()
                .metadata
                .firmware
                .is_some()
        );
        controller.shutdown(false, Duration::from_secs(1)).unwrap();
        close(&storage);
    }
    let temp = Temp::new();
    let storage = store(&temp);
    let (controller, hub) = controller(true, false);
    let service = Service::new(controller.clone(), storage.clone());
    assert_eq!(
        service
            .startup(Some(Duration::from_secs(1)), Duration::from_secs(1))
            .unwrap_err()
            .code,
        "empty_bus"
    );
    assert_eq!(
        hub.lock()
            .unwrap()
            .writes
            .iter()
            .filter(|(c, _)| *c == 0x08)
            .count(),
        3
    );
    controller.shutdown(false, Duration::from_secs(1)).unwrap();
    close(&storage);
}
#[test]
fn service_image_blank_source_force_dedup_and_crc_zero_are_explicit() {
    let temp = Temp::new();
    let storage = store(&temp);
    let (controller, _) = controller(false, false);
    let service = Service::new(controller.clone(), storage.clone());
    let blank = service
        .handle(request("dial.image.get", json!({"uid":UID})))
        .result
        .unwrap();
    assert_eq!(blank["exists"], false);
    assert_eq!(blank["source"], "blank");
    image::prepare(
        &STANDARD
            .decode(blank["source_base64"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    let source = crc_source(source(255), 0);
    let uploaded = service.upload(uid(), source.clone(), false).unwrap();
    let generation = delivery_generation(&uploaded["generation"]);
    controller.wait(generation, Duration::from_secs(1)).unwrap();
    let crc = service
        .handle(request("dial.image.crc", json!({"uid":UID})))
        .result
        .unwrap();
    assert_eq!(crc["exists"], true);
    assert_eq!(crc["crc32"], "00000000");
    assert_eq!(
        service.upload(uid(), source.clone(), false).unwrap()["skipped"],
        true
    );
    let forced = service.upload(uid(), source.clone(), true).unwrap();
    let forced = delivery_generation(&forced["generation"]);
    assert!(forced > generation);
    controller.wait(forced, Duration::from_secs(1)).unwrap();
    let fetched = service
        .handle(request("dial.image.get", json!({"uid":UID})))
        .result
        .unwrap();
    assert_eq!(
        STANDARD
            .decode(fetched["source_base64"].as_str().unwrap())
            .unwrap(),
        source
    );
    assert!(
        service
            .upload(uid(), vec![0; MAX_SOURCE_BYTES + 1], false)
            .is_err()
    );
    controller.shutdown(false, Duration::from_secs(1)).unwrap();
    close(&storage);
}
#[test]
fn direct_daemon_only_and_validation_errors_happen_before_serial_open() {
    for (operation, args) in [
        ("server.status", json!({})),
        ("dial.name", json!({"uid":UID,"name":"Valid Name"})),
        ("dial.image.crc", json!({"uid":UID})),
        ("dial.image.get", json!({"uid":UID})),
        ("dial.reset", json!({"uid":UID})),
        ("dial.set", json!({"uid":UID,"value":101})),
    ] {
        let failure = direct::execute(
            &serial_port("/does/not/exist"),
            request(operation, args),
            Duration::from_millis(50),
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert_eq!(failure.code, "validation");
    }
    assert!(
        direct::validate(&request("dial.reset", json!({"uid":UID,"red":255})))
            .is_ok()
    );
}
#[test]
fn direct_numeric_input_coalesces_and_waits_latest_at_eof() {
    let (controller, hub) = controller(false, false);
    let selection = Selection {
        uid: uid(),
        field: Field::Needle,
        encoding: Encoding::Binary,
        delimiter: Delimiter::make(255),
        keepalive: false,
    };
    let result = direct::stream_controller(
        &controller,
        &selection,
        &mut Cursor::new(b"0\n15\n35\n100\n"),
        Duration::from_secs(1),
    )
    .unwrap();
    assert_eq!(result["samples"], 4);
    assert_eq!(result["delivery"]["status"], "delivered");
    assert_eq!(controller.snapshot()[0].confirmed_value.unwrap().raw(), 100);
    let writes = hub.lock().unwrap().writes.clone();
    assert!(writes.iter().any(|(c, p)| *c == 0x03
        && p == &[
            0,
            100
        ]));
    assert!(
        !writes.iter().any(|(c, _)| *c == 0x13),
        "needle stream must not write the backlight"
    );
    let rgb = Selection {
        field: Field::Red,
        encoding: Encoding::Decimal,
        ..selection
    };
    direct::stream_controller(
        &controller,
        &rgb,
        &mut Cursor::new(b"0\n255\n"),
        Duration::from_secs(1),
    )
    .unwrap();
    assert_eq!(
        controller.snapshot()[0]
            .confirmed_backlight
            .unwrap()
            .red
            .raw(),
        255
    );
    assert!(
        direct::stream_controller(
            &controller,
            &selection,
            &mut Cursor::new(b"abc\n"),
            Duration::from_secs(1)
        )
        .is_err()
    );
    assert!(
        direct::stream_controller(
            &controller,
            &selection,
            &mut Cursor::new(b"101\n"),
            Duration::from_secs(1)
        )
        .is_err()
    );
    controller.shutdown(false, Duration::from_secs(1)).unwrap();
}

#[test]
fn startup_cancellation_stops_before_provision_or_configuration() {
    let temp = Temp::new();
    let storage = store(&temp);
    let (controller, hub) = controller(true, true);
    let service = Service::new(controller.clone(), storage.clone());
    let before = hub.lock().unwrap().writes.len();
    let stop = AtomicBool::new(true);
    let started = Instant::now();
    assert!(
        service
            .startup_interruptible(
                Some(Duration::from_secs(120)),
                Duration::from_secs(120),
                &stop,
            )
            .is_err()
    );
    assert!(started.elapsed() < Duration::from_millis(100));
    assert_eq!(hub.lock().unwrap().writes.len(), before);
    controller.shutdown(false, Duration::from_secs(1)).unwrap();
    close(&storage);
}
#[test]
fn direct_eof_failure_is_not_reported_as_delivered() {
    let (controller, hub) = controller(false, false);
    hub.lock().unwrap().fail.insert(0x03);
    let selection = Selection {
        uid: uid(),
        field: Field::Needle,
        encoding: Encoding::Binary,
        delimiter: Delimiter::make(255),
        keepalive: false,
    };
    assert!(
        direct::stream_controller(
            &controller,
            &selection,
            &mut Cursor::new(b"100\n"),
            Duration::from_secs(1)
        )
        .is_err()
    );
    let snapshot = controller.snapshot().pop().unwrap();
    assert_eq!(snapshot.desired_value.unwrap().raw(), 100);
    assert!(snapshot.confirmed_value.is_none());
    assert!(snapshot.value_pending);
    controller.shutdown(false, Duration::from_secs(1)).unwrap();
}
#[test]
fn hardware_applied_storage_failure_is_exposed_as_partial_success() {
    let temp = Temp::new();
    let storage = store(&temp);
    let (controller, _) = controller(false, false);
    let service = Service::new(controller.clone(), storage.clone());
    fs::rename(temp.0.join("dials"), temp.0.join("saved-dials")).unwrap();
    fs::write(temp.0.join("dials"), b"blocked").unwrap();
    let error = service
        .handle(request("dial.easing.get", json!({"uid":UID})))
        .error
        .unwrap();
    assert_eq!(error.code, "storage");
    assert_eq!(error.details.unwrap()["hardware_applied"], true);
    assert!(controller.snapshot()[0].easing.is_some());
    assert!(storage.record(uid()).unwrap().is_none());
    controller.shutdown(false, Duration::from_secs(1)).unwrap();
    close(&storage);
}

#[test]
fn server_status_exposes_bounded_hub_and_queue_health_without_paths() {
    let temp = Temp::new();
    let storage = store(&temp);
    let (controller, _) = controller(false, false);
    let service = Service::new(controller.clone(), storage.clone());
    let status = service
        .handle(request("server.status", json!({})))
        .result
        .unwrap();
    assert_eq!(status["health"]["connected"], true);
    assert_eq!(status["health"]["command_capacity"], 64);
    assert_eq!(status["health"]["online_dials"], 1);
    assert!(status.get("state_dir").is_none());
    assert!(status.get("retry_map").is_none());
    controller.shutdown(false, Duration::from_secs(1)).unwrap();
    close(&storage);
}
