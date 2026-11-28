use std::fs;
use std::io::{
    BufRead,
    BufReader,
    Cursor,
    Read,
    Write,
};
use std::net::{
    Shutdown,
    UdpSocket,
};
use std::sync::Arc;
use std::sync::atomic::{
    AtomicBool,
    Ordering,
};
use std::time::Duration;

use serde_json::json;
use vu1ctl::serial::DeliveryStatus;
use vu1ctl::serial::controller::DeliveryGeneration;
use vu1ctl::server::client::{
    self,
    Client,
};
use vu1ctl::server::config::{
    BodyLimit,
    Config,
    HeaderLimit,
    SessionLimit,
    body_limit,
    header_limit,
    session_limit,
};
use vu1ctl::server::http;
use vu1ctl::server::rpc::{
    self,
    Request,
    Response,
};
use vu1ctl::server::stream::{
    Delimiter,
    Encoding,
    Field,
    Parser,
    Registry,
    Sample,
    SampleValue,
    Selection,
    StreamId,
};
use vu1ctl::server::target::Target;

mod server_support;
use server_support::*;

#[test]
fn parser_whole_overflow_discard_and_cross_read_threshold() {
    for chunk in [
        1,
        2,
        3,
        9,
        1000,
    ] {
        let mut parser = Parser::new(selection(Field::Needle)).unwrap();
        let mut numbers = Vec::new();
        let bytes = [
            vec![0; 8],
            vec![255],
            vec![0; 9],
            vec![
                255,
                42,
                255,
            ],
        ]
        .concat();
        for part in bytes.chunks(chunk) {
            parser
                .feed(part, |event| {
                    if let Sample::Number(value) = event {
                        numbers.push(value.raw());
                    }
                    Ok(())
                })
                .unwrap();
        }
        assert_eq!(
            numbers,
            [
                0,
                42
            ]
        );
        parser
            .feed(&vec![1; 999], |_| panic!("garbage must not be decoded"))
            .unwrap();
        parser
            .feed(
                &[
                    255,
                    100,
                    255,
                ],
                |event| {
                    if let Sample::Number(value) = event {
                        numbers.push(value.raw());
                    }
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(
            numbers,
            [
                0,
                42,
                100
            ]
        );
        parser.feed(&vec![1; 999], |_| Ok(())).unwrap();
        assert_eq!(
            parser.feed(&[1], |_| Ok(())).unwrap_err().code,
            "delimiter_missing"
        );
    }
}
#[test]
fn parser_numeric_domain_keepalive_and_full_rgb() {
    let mut parser = Parser::new(selection(Field::Red)).unwrap();
    let mut events = Vec::new();
    parser
        .feed(b"0\xff255\xff256\xff-1\xff12a\xff\xff", |event| {
            events.push(event);
            Ok(())
        })
        .unwrap();
    assert_eq!(
        events,
        [
            Sample::Number(SampleValue::make(0)),
            Sample::Number(SampleValue::make(255)),
            Sample::Keepalive
        ]
    );
    let mut selected = selection(Field::Red);
    selected.encoding = Encoding::Binary;
    assert!(selected.validate().is_err());
    selected.encoding = Encoding::Decimal;
    selected.delimiter = Delimiter::make(b'5');
    assert!(selected.validate().is_err());
    let mut selected = selection(Field::Needle);
    selected.delimiter = Delimiter::make(100);
    assert!(selected.validate().is_err());
    for value in (0..=255).map(SampleValue::make) {
        let selected = selection(Field::Blue);
        let mut bytes = [0; 9];
        let length = selected.encode(value, &mut bytes).unwrap();
        let mut parser = Parser::new(selected).unwrap();
        let mut decoded = None;
        parser
            .feed(&bytes[..length], |event| {
                if let Sample::Number(value) = event {
                    decoded = Some(value);
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(decoded, Some(value));
    }
    let selected: Selection =
        serde_json::from_value(json!({"uid":UID,"field":"green"})).unwrap();
    assert_eq!(selected.encoding, Encoding::Decimal);
    assert!(
        serde_json::from_value::<Selection>(json!({"uid":UID,"field":"white"}))
            .is_err(),
        "the unlit white channel is not a field"
    );
}
#[test]
fn framed_and_http_share_listener_with_typed_validation_and_keepalive() {
    let harness = Harness::new(false);
    let mut client =
        Client::connect(&harness.target(), Duration::from_secs(2)).unwrap();
    for n in [
        1,
        2,
    ] {
        assert!(
            client
                .request(Request::new(id(n), "dial.list", json!({})))
                .unwrap()
                .error
                .is_none()
        );
    }
    assert_eq!(
        client
            .request(Request::new(id(3), "unknown", json!({})))
            .unwrap()
            .error
            .unwrap()
            .code,
        "unknown_operation"
    );
    assert!(
        client
            .request(Request::new(
                id(4),
                "dial.set",
                json!({"uid":UID,"value":101})
            ))
            .unwrap()
            .error
            .is_some()
    );
    let body =
        serde_json::to_vec(&Request::new(id(10), "dial.list", json!({})))
            .unwrap();
    let mut socket = harness.socket();
    post(&mut socket, "/v1/command", None, &body, false);
    let mut reader = BufReader::new(socket);
    let (status, response) = http_response(&mut reader);
    assert_eq!(status, 200);
    assert_eq!(response["id"], 10);
    post(
        reader.get_mut(),
        "/v1/command",
        Some("Application/JSON; Charset=\"UTF-8\""),
        &body,
        true,
    );
    assert_eq!(http_response(&mut reader).0, 200);
    for (media, body, expected) in [
        (Some("text/plain"), body.as_slice(), 415),
        (
            Some("application/json; charset=latin1"),
            body.as_slice(),
            415,
        ),
        (None, b"not-json".as_slice(), 400),
    ] {
        let mut socket = harness.socket();
        post(&mut socket, "/v1/command", media, body, true);
        assert_eq!(http_response(&mut BufReader::new(socket)).0, expected);
    }
    let target =
        Target::parse(Some(&format!("http://{}", harness.config.tcp_bind)))
            .unwrap();
    let mut client = Client::connect(&target, Duration::from_secs(2)).unwrap();
    assert!(
        client
            .request(Request::new(id(11), "server.status", json!({})))
            .unwrap()
            .error
            .is_none()
    );
}
#[test]
fn real_http_chunked_limits_ambiguity_truncation_and_image_route() {
    let harness = Harness::new(false);
    let body = serde_json::to_vec(&Request::new(id(9), "dial.list", json!({})))
        .unwrap();
    let mut socket = harness.socket();
    socket.write_all(b"POST /v1/command HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").unwrap();
    for part in body.chunks(7) {
        write!(socket, "{:x}\r\n", part.len()).unwrap();
        socket.write_all(part).unwrap();
        socket.write_all(b"\r\n").unwrap();
    }
    socket.write_all(b"0\r\nX-Trace: test\r\n\r\n").unwrap();
    assert_eq!(http_response(&mut BufReader::new(socket)).0, 200);
    for (request, expected) in [
        (b"POST /v1/command HTTP/1.1\r\nHost: localhost\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n".as_slice(),400),
        (b"POST /v1/command HTTP/1.1\r\nHost: localhost\r\nContent-Length: 8388609\r\n\r\n".as_slice(),413),
        (b"POST /v1/command HTTP/1.1\r\nHost: localhost\r\nContent-Length: 5\r\n\r\na".as_slice(),400),
    ] { let mut socket = harness.socket(); socket.write_all(request).unwrap(); socket.shutdown(Shutdown::Write).unwrap(); assert_eq!(http_response(&mut BufReader::new(socket)).0,expected); }
    let image = vu1ctl::serial::image::blank_source().unwrap();
    let mut socket = harness.socket();
    post(
        &mut socket,
        &format!("/v1/dials/{UID}/image"),
        Some("image/png"),
        &image,
        true,
    );
    let (status, response) = http_response(&mut BufReader::new(socket));
    assert_eq!(status, 200, "{response}");
    let mut socket = harness.socket();
    post(
        &mut socket,
        &format!("/v1/dials/{UID}/image"),
        Some("image/jpeg"),
        &image,
        true,
    );
    assert_eq!(http_response(&mut BufReader::new(socket)).0, 400);
    let malformed = b"POST /v1/command HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n";
    assert!(
        http::read_http(
            &mut Cursor::new(malformed),
            header_limit!(16384),
            body_limit!(8388608)
        )
        .is_err()
    );
}
#[test]
fn reliable_stream_eof_status_overflow_and_revision_invalidation() {
    let harness = Harness::new(false);
    let (mut socket, agreement) =
        raw_stream(&harness, selection(Field::Needle));
    socket
        .write_all(
            &[
                vec![0; 9],
                vec![
                    255,
                    42,
                    255,
                    99,
                ],
            ]
            .concat(),
        )
        .unwrap();
    socket.shutdown(Shutdown::Write).unwrap();
    let mut ignored = Vec::new();
    socket.read_to_end(&mut ignored).unwrap();
    assert!(ignored.iter().all(|b| *b == 255));
    let status =
        status_until(&harness, agreement.stream_id, |v| v["open"] == false);
    assert_eq!(status["accepted_value"], 42);
    assert_eq!(status["delivery"]["status"], "delivered");
    let (mut socket, agreement) =
        raw_stream(&harness, selection(Field::Needle));
    socket.write_all(&vec![1; 999]).unwrap();
    socket.write_all(&[1]).unwrap();
    let mut ignored = Vec::new();
    socket.read_to_end(&mut ignored).unwrap();
    assert_eq!(
        harness
            .command("stream.status", json!({"stream_id":agreement.stream_id}))
            ["reason"]["code"],
        "delimiter_missing"
    );
    let (mut socket, agreement) =
        raw_stream(&harness, selection(Field::Needle));
    harness.command("dial.name", json!({"uid":UID,"name":"Renamed Dial"}));
    assert_eq!(
        harness
            .command("stream.status", json!({"stream_id":agreement.stream_id}))
            ["open"],
        true
    );
    harness.command("hub.reset", json!({}));
    socket
        .write_all(&[
            99,
            255,
        ])
        .ok();
    let status =
        status_until(&harness, agreement.stream_id, |v| v["open"] == false);
    assert_eq!(status["reason"]["code"], "reset");
}
#[test]
fn real_http_upgrade_numeric_bytes_and_idle_keepalive() {
    let harness = Harness::new(false);
    let selected = selection(Field::Green);
    let body = serde_json::to_vec(&selected).unwrap();
    let mut socket = harness.socket();
    write!(socket,"POST /v1/streams HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: vu1-stream\r\nContent-Length: {}\r\n\r\n",body.len()).unwrap();
    socket.write_all(&body).unwrap();
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert!(line.starts_with("HTTP/1.1 101"));
    let mut id = None;
    loop {
        line.clear();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" {
            break;
        }
        if let Some(value) = line.strip_prefix("Vu1-Stream-Id: ") {
            id = Some(value.trim().parse::<StreamId>().unwrap());
        }
    }
    reader.get_mut().write_all(b"255\xff").unwrap();
    reader.get_mut().shutdown(Shutdown::Write).unwrap();
    let mut markers = Vec::new();
    reader.read_to_end(&mut markers).unwrap();
    assert!(markers.iter().all(|b| *b == 255));
    let status =
        harness.command("stream.status", json!({"stream_id":id.unwrap()}));
    assert_eq!(status["accepted_value"], 255);
    assert_eq!(status["delivery"]["status"], "delivered");
    let (mut socket, agreement) =
        raw_stream(&harness, selection(Field::Needle));
    let mut marker = [0];
    socket.read_exact(&mut marker).unwrap();
    assert_eq!(marker, [255]);
    socket.write_all(&[255]).unwrap();
    assert_eq!(
        harness
            .command("stream.status", json!({"stream_id":agreement.stream_id}))
            ["open"],
        true
    );
    let status =
        status_until(&harness, agreement.stream_id, |v| v["open"] == false);
    assert_eq!(status["reason"]["code"], "idle_expired");
}
fn udp_control(
    socket: &UdpSocket,
    request: &Request,
) -> Response {
    let bytes = serde_json::to_vec(request).unwrap();
    socket.send(&bytes).unwrap();
    let mut buffer = [0; 1201];
    loop {
        let length = socket.recv(&mut buffer).unwrap();
        let response: Response =
            serde_json::from_slice(&buffer[..length]).unwrap();
        if response.id == request.id {
            return response;
        }
    }
}
#[test]
fn udp_default_port_endpoint_dedup_raw_parser_caps_and_no_management() {
    let harness = Harness::new(false);
    let control = UdpSocket::bind("127.0.0.1:0").unwrap();
    control.connect(harness.config.tcp_bind.as_str()).unwrap();
    control
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let data = UdpSocket::bind("127.0.0.1:0").unwrap();
    data.connect(harness.config.tcp_bind.as_str()).unwrap();
    let mut args = serde_json::to_value(selection(Field::Needle)).unwrap();
    args.as_object_mut()
        .unwrap()
        .insert("data_port".into(), json!(data.local_addr().unwrap().port()));
    let open = Request::new(id(1), "stream.open", args);
    let first = udp_control(&control, &open).into_result().unwrap();
    let second = udp_control(&control, &open).into_result().unwrap();
    assert_eq!(first, second);
    let id: StreamId =
        serde_json::from_value(first["stream_id"].clone()).unwrap();
    data.send(&[0; 9]).unwrap();
    data.send(&[
        255,
        100,
        255,
    ])
    .unwrap();
    let status = status_until(&harness, id, |v| v["accepted_value"] == 100);
    assert_eq!(status["accepted_value"], 100);
    assert_eq!(
        udp_control(
            &control,
            &Request::new(self::id(2), "hub.reset", json!({}))
        )
        .error
        .unwrap()
        .code,
        "unsupported_transport"
    );
    data.send(&vec![0; 1201]).unwrap();
    data.send(&[
        42,
        255,
    ])
    .unwrap();
    assert_eq!(
        status_until(&harness, id, |v| v["accepted_value"] == 42)["open"],
        true
    );
    data.send(&vec![1; 600]).unwrap();
    data.send(&vec![1; 399]).unwrap();
    data.send(&[1]).unwrap();
    let status = status_until(&harness, id, |v| v["open"] == false);
    assert_eq!(status["reason"]["code"], "delimiter_missing");
    assert_eq!(
        udp_control(
            &control,
            &Request::new(
                self::id(3),
                "stream.finish",
                json!({"stream_id":id})
            )
        )
        .into_result()
        .unwrap()["uncertain"],
        true
    );
    let invalid = Request::new(
        self::id(4),
        "stream.open",
        json!({"uid":UID,"data_port":control.local_addr().unwrap().port()}),
    );
    assert!(udp_control(&control, &invalid).error.is_some());
}
#[test]
fn registry_caps_failed_delivery_retention_and_non_fabricated_wait_timeout() {
    let (controller, _) = controller(true);
    let config = Config {
        max_sessions: session_limit!(1),
        delivery_timeout: Duration::from_millis(1),
        ..Default::default()
    };
    let stop = Arc::new(AtomicBool::new(false));
    let registry = Registry::new(controller.clone(), &config, stop.clone());
    let agreement = registry.open(selection(Field::Needle)).unwrap();
    assert_eq!(
        registry.open(selection(Field::Needle)).unwrap_err().code,
        "overloaded"
    );
    registry
        .feed(
            agreement.stream_id,
            &[
                42,
                255,
            ],
        )
        .unwrap();
    let status = registry.finish(agreement.stream_id).unwrap();
    if !status["wait_error"].is_null() {
        assert_ne!(
            status["delivery"]["status"], "failed",
            "timeout alone must not fabricate terminal failure"
        );
        assert_eq!(status["uncertain"], true);
    }
    let generation: DeliveryGeneration =
        serde_json::from_value(status["generation"].clone()).unwrap();
    let delivery = controller.wait(generation, Duration::from_secs(1)).unwrap();
    assert_eq!(delivery.status, DeliveryStatus::Failed);
    let next = registry.open(selection(Field::Needle)).unwrap();
    stop.store(true, Ordering::Release);
    registry.sweep();
    assert_eq!(
        registry.status(next.stream_id).unwrap()["reason"]["code"],
        "shutdown"
    );
    controller.shutdown(false, Duration::from_secs(1)).unwrap();
}
#[cfg(feature = "tls")]
#[test]
fn tls_same_listener_trusted_http_framed_wrong_name_and_untrusted_client() {
    use std::net::TcpStream;

    use rustls::pki_types::ServerName;
    use vu1ctl::server::service::Service;
    use vu1ctl::server::store::{
        Store,
        StoreCapacity,
        store_capacity,
    };
    let root = root();
    let cert = root.join("cert.pem");
    let key = root.join("key.pem");
    fs::write(&cert, include_bytes!("fixtures/localhost-cert.pem")).unwrap();
    fs::write(&key, include_bytes!("fixtures/localhost-key.pem")).unwrap();
    let (controller, _) = controller(false);
    let store =
        Store::open(&root, store_capacity!(8), Config::default().store_timeout)
            .unwrap();
    let service = Service::new(controller.clone(), store);
    let mut config = Config {
        serial_port: emulated_port(),
        tls_cert: Some(cert),
        tls_key: Some(key),
        io_timeout: Duration::from_millis(500),
        ..Default::default()
    };
    let stop = Arc::new(AtomicBool::new(false));
    let handles = listen(service, &mut config, &stop);
    let certificates = rustls_pemfile::certs(&mut Cursor::new(include_bytes!(
        "fixtures/localhost-cert.pem"
    )))
    .collect::<Result<Vec<_>, _>>()
    .unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(certificates[0].clone()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let client_config = Arc::new(
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    let connect = |name: &str| {
        let socket = TcpStream::connect(config.tcp_bind.as_str()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let connection = rustls::ClientConnection::new(
            client_config.clone(),
            ServerName::try_from(name.to_owned()).unwrap(),
        )
        .unwrap();
        rustls::StreamOwned::new(connection, socket)
    };
    let mut framed = connect("localhost");
    rpc::write_frame(&mut framed, &Request::new(id(1), "dial.list", json!({})))
        .unwrap();
    let response: Response = rpc::read_frame(&mut framed).unwrap().unwrap();
    assert!(response.error.is_none());
    let mut http = connect("localhost");
    let body = serde_json::to_vec(&Request::new(id(2), "dial.list", json!({})))
        .unwrap();
    write!(http,"POST /v1/command HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).unwrap();
    http.write_all(&body).unwrap();
    http.flush().unwrap();
    assert_eq!(http_response(&mut BufReader::new(http)).0, 200);
    let mut upgraded = connect("localhost");
    let body = serde_json::to_vec(&selection(Field::Needle)).unwrap();
    write!(upgraded,"POST /v1/streams HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: vu1-stream\r\nContent-Length: {}\r\n\r\n",body.len()).unwrap();
    upgraded.write_all(&body).unwrap();
    upgraded.flush().unwrap();
    let mut upgraded = BufReader::new(upgraded);
    let mut line = String::new();
    upgraded.read_line(&mut line).unwrap();
    assert!(line.starts_with("HTTP/1.1 101"));
    let mut stream_id = None;
    loop {
        line.clear();
        upgraded.read_line(&mut line).unwrap();
        if line == "\r\n" {
            break;
        }
        if let Some(id) = line.strip_prefix("Vu1-Stream-Id: ") {
            stream_id = Some(id.trim().parse::<StreamId>().unwrap());
        }
    }
    upgraded
        .get_mut()
        .write_all(&[
            42,
            255,
        ])
        .unwrap();
    upgraded.get_mut().conn.send_close_notify();
    upgraded.get_mut().flush().unwrap();
    upgraded.get_mut().sock.shutdown(Shutdown::Write).unwrap();
    let mut markers = Vec::new();
    upgraded.read_to_end(&mut markers).unwrap();
    assert!(markers.iter().all(|b| *b == 255));
    let mut control = connect("localhost");
    let body = serde_json::to_vec(&Request::new(
        id(4),
        "stream.status",
        json!({"stream_id":stream_id.unwrap()}),
    ))
    .unwrap();
    write!(control,"POST /v1/command HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).unwrap();
    control.write_all(&body).unwrap();
    control.flush().unwrap();
    let (status, value) = http_response(&mut BufReader::new(control));
    assert_eq!(status, 200);
    assert_eq!(value["result"]["accepted_value"], 42);
    assert_eq!(value["result"]["delivery"]["status"], "delivered");
    let mut wrong = connect("not-localhost.example");
    assert!(
        rpc::write_frame(
            &mut wrong,
            &Request::new(id(3), "dial.list", json!({}))
        )
        .is_err()
    );
    let target =
        Target::parse(Some(&format!("https://{}", config.tcp_bind))).unwrap();
    assert!(
        Client::connect(&target, Duration::from_secs(2)).is_err(),
        "production roots must reject self-signed fixture"
    );
    drop(framed);
    stop.store(true, Ordering::Release);
    for handle in handles {
        handle.join().unwrap();
    }
    controller.shutdown(false, Duration::from_secs(1)).unwrap();
    fs::remove_dir_all(root).unwrap();
}
#[cfg(not(feature = "tls"))]
#[test]
fn https_without_feature_fails_before_connect() {
    let target = Target::parse(Some("https://127.0.0.1:1")).unwrap();
    assert_eq!(
        Client::connect(&target, Duration::from_millis(10))
            .err()
            .unwrap()
            .code,
        "tls_feature_required"
    );
}

#[test]
fn framed_lengths_json_and_partial_transport_are_bounded() {
    let request = Request::new(id(1), "dial.list", json!({}));
    let mut wire = Vec::new();
    rpc::write_frame(&mut wire, &request).unwrap();
    let decoded: Request =
        rpc::read_frame(&mut Cursor::new(&wire)).unwrap().unwrap();
    assert_eq!(decoded.id, id(1));
    for length in [
        0u32,
        (rpc::MAX_FRAME + 1) as u32,
    ] {
        assert_eq!(
            rpc::read_frame::<Request>(&mut Cursor::new(length.to_be_bytes()))
                .unwrap_err()
                .code,
            "frame_too_large"
        );
    }
    assert_eq!(
        rpc::read_frame::<Request>(&mut Cursor::new(&wire[..wire.len() - 1]))
            .unwrap_err()
            .code,
        "truncated"
    );
    let mut malformed = 1u32.to_be_bytes().to_vec();
    malformed.push(b'{');
    assert_eq!(
        rpc::read_frame::<Request>(&mut Cursor::new(malformed))
            .unwrap_err()
            .code,
        "malformed_json"
    );
    let harness = Harness::new(false);
    let mut socket = harness.socket();
    socket
        .write_all(&[
            0,
            0,
            0,
            8,
            b'{',
        ])
        .unwrap();
    socket.shutdown(Shutdown::Write).unwrap();
    let error: Response = rpc::read_frame(&mut socket).unwrap().unwrap();
    assert_eq!(error.error.unwrap().code, "truncated");
    let mut socket = harness.socket();
    socket
        .write_all(b"POST /v1/command HTTP/1.1\r\nHost: localhost\r\nX-Big: ")
        .unwrap();
    socket.write_all(&vec![b'a'; 17000]).unwrap();
    socket.write_all(b"\r\n\r\n").ok();
    assert_eq!(http_response(&mut BufReader::new(socket)).0, 431);
}

#[test]
fn listener_framed_oversize_is_a_typed_response_without_body_allocation() {
    let harness = Harness::new(false);
    let mut socket = harness.socket();
    socket
        .write_all(&((rpc::MAX_FRAME + 1) as u32).to_be_bytes())
        .unwrap();
    let response: Response = rpc::read_frame(&mut socket).unwrap().unwrap();
    assert_eq!(response.error.unwrap().code, "frame_too_large");
}

#[test]
fn serialization_budget_is_enforced_before_wire_publication() {
    let value = json!({"body":"x".repeat(2048)});
    let mut wire = Vec::new();
    assert_eq!(
        rpc::encode_json(&value, 1200).unwrap_err().code,
        "frame_too_large"
    );
    assert_eq!(
        rpc::encode_json(&value, 4096).unwrap(),
        serde_json::to_vec(&value).unwrap()
    );
    let request = Request::new(id(1), "dial.list", value);
    rpc::write_frame(&mut wire, &request).unwrap();
    assert!(wire.len() < 4096);
}
#[test]
fn client_stdin_accepts_crlf_lines() {
    // PowerShell pipes CRLF line endings.
    let harness = Harness::new(false);
    let file = harness.root.join("input");
    fs::write(&file, b"0\r\n100\r\n42\r\n").unwrap();
    let result = client::stream_stdin(
        &harness.target(),
        selection(Field::Needle),
        fs::File::open(&file).unwrap(),
        Duration::from_secs(2),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    assert_eq!(result["accepted_value"], 42);
    assert_eq!(result["delivery"]["status"], "delivered");
}
