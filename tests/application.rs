use std::collections::{
    BTreeMap,
    BTreeSet,
    VecDeque,
};
use std::io::{
    self,
    Cursor,
};
use std::sync::atomic::AtomicBool;
use std::sync::{
    Arc,
    Mutex,
};
use std::time::Duration;

use serde_json::{
    Value,
    json,
};
use vu1ctl::control::direct::{
    self,
    Field,
};
use vu1ctl::control::rpc::Request;
use vu1ctl::serial::controller::{
    Controller,
    ControllerConfig,
};
use vu1ctl::serial::device::DialUid;
use vu1ctl::serial::transport::{
    SerialPortPath,
    Transport,
};
const UID: &str = "000102030405060708090a0b";
fn uid() -> DialUid {
    UID.parse().unwrap()
}
fn serial_port(path: &str) -> SerialPortPath {
    SerialPortPath::try_from_str(path).unwrap()
}
fn request(
    operation: &str,
    arguments: Value,
) -> Request {
    Request::new(operation, arguments)
}

#[derive(Default)]
struct HubState {
    writes: Vec<(u8, Vec<u8>)>,
    fail: BTreeSet<u8>,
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
                    map[0] = 1;
                    (3, map)
                }
                0x0b => (2, (0..12).collect()),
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

fn controller() -> (Controller, Arc<Mutex<HubState>>) {
    let state = Arc::new(Mutex::new(HubState {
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
fn invalid_requests_fail_before_the_serial_port_opens() {
    for (operation, args, code) in [
        ("dial.set", json!({"uid":UID,"value":101}), "validation"),
        ("dial.set", json!({"uid":UID,"value":"abc"}), "validation"),
        (
            "dial.backlight",
            json!({"uid":UID,"red":256,"green":0,"blue":0}),
            "validation",
        ),
        (
            "dial.backlight",
            json!({"uid":UID,"red":0,"green":0,"blue":0,"white":0}),
            "validation",
        ),
        (
            "dial.easing.set",
            json!({"uid":UID,"target":"needle"}),
            "validation",
        ),
        ("dial.raw", json!({"uid":UID,"value":65536}), "validation"),
        ("dial.set", json!({"uid":"bad","value":50}), "validation"),
        (
            "dial.calibrate",
            json!({"uid":UID,"value":-1,"half":true}),
            "validation",
        ),
        (
            "dial.image.set",
            json!({"uid":UID,"source_base64":"!"}),
            "validation",
        ),
        (
            "dial.set",
            json!({"uid":UID,"value":0,"token":"ignored?"}),
            "validation",
        ),
        ("dial.reset", json!({"uid":UID}), "validation"),
        // Operations of the former daemon are unknown, not silently ignored.
        ("server.status", json!({}), "unknown_operation"),
        (
            "dial.name",
            json!({"uid":UID,"name":"Valid Name"}),
            "unknown_operation",
        ),
        ("dial.image.get", json!({"uid":UID}), "unknown_operation"),
        ("auth.login", json!({}), "unknown_operation"),
    ] {
        let failure = direct::execute(
            &serial_port("/does/not/exist"),
            request(operation, args),
            Duration::from_millis(50),
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert_eq!(failure.code, code, "{operation}");
    }
    assert!(
        direct::validate(&request("dial.reset", json!({"uid":UID,"red":255})))
            .is_ok()
    );
}
#[test]
fn direct_numeric_input_coalesces_and_waits_latest_at_eof() {
    let (controller, hub) = controller();
    let result = direct::stream_controller(
        &controller,
        uid(),
        Field::Needle,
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
    direct::stream_controller(
        &controller,
        uid(),
        Field::Red,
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
    for input in [
        &b"abc\n"[..],
        b"101\n",
    ] {
        assert!(
            direct::stream_controller(
                &controller,
                uid(),
                Field::Needle,
                &mut Cursor::new(input),
                Duration::from_secs(1)
            )
            .is_err()
        );
    }
    controller.shutdown(false, Duration::from_secs(1)).unwrap();
}
#[test]
fn direct_eof_failure_is_not_reported_as_delivered() {
    let (controller, hub) = controller();
    hub.lock().unwrap().fail.insert(0x03);
    assert!(
        direct::stream_controller(
            &controller,
            uid(),
            Field::Needle,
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
