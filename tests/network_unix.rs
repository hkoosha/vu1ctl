#![cfg(unix)]
//! Network tests that need Unix sockets, pipes or a pseudo-terminal.
use std::io::{
    self,
    Read,
    Write,
};
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{
    AtomicBool,
    Ordering,
};
use std::time::{
    Duration,
    Instant,
};
use std::{
    fs,
    thread,
};

use serde_json::json;
use vu1ctl::server::client::{
    self,
    Client,
};
use vu1ctl::server::config::{
    Config,
    ConnectionLimit,
    connection_limit,
};
use vu1ctl::server::rpc::Request;
use vu1ctl::server::service::Service;
use vu1ctl::server::store::{
    Store,
    StoreCapacity,
    store_capacity,
};
use vu1ctl::server::stream::Field;
use vu1ctl::server::target::{
    DEFAULT_PORT,
    Host,
    Port,
    Target,
    port,
};

mod server_support;
use server_support::*;

#[test]
fn target_defaults_addresses_paths_symlinks_and_real_tty_identity() {
    assert_eq!(
        Target::parse(None).unwrap(),
        Target::Tcp {
            host: Host::try_from_str("localhost").unwrap(),
            port: DEFAULT_PORT
        }
    );
    for value in [
        "localhost",
        "127.0.0.1",
        "::1",
        "[::1]",
    ] {
        match Target::parse(Some(value)).unwrap() {
            Target::Tcp { port, .. } => assert_eq!(port, DEFAULT_PORT),
            _ => panic!(),
        }
    }
    assert_eq!(
        Target::parse(Some("::1")).unwrap(),
        Target::Tcp {
            host: Host::try_from_str("::1").unwrap(),
            port: DEFAULT_PORT
        }
    );
    assert_eq!(
        Target::parse(Some("[::1]:5432")).unwrap(),
        Target::Tcp {
            host: Host::try_from_str("::1").unwrap(),
            port: port!(5432)
        }
    );
    for value in [
        "localhost:0",
        "host:65536",
        "::invalid",
        "[::1]:",
        "",
        "http://localhost/path",
        "udp://host:abc",
        "ftp://localhost",
        "host name",
        "/missing/vu1.sock",
        "./missing-vu1.sock",
    ] {
        assert!(Target::parse(Some(value)).is_err(), "{value}");
    }
    let root = root();
    fs::write(root.join("ttyUSB0"), b"not a tty").unwrap();
    assert!(
        Target::parse(Some(root.join("ttyUSB0").to_str().unwrap())).is_err()
    );
    assert!(Target::parse(Some("/dev/null")).is_err());
    let listener =
        std::os::unix::net::UnixListener::bind(root.join("socket")).unwrap();
    std::os::unix::fs::symlink(root.join("socket"), root.join("socket-link"))
        .unwrap();
    assert!(matches!(
        Target::parse(Some(root.join("socket-link").to_str().unwrap()))
            .unwrap(),
        Target::Unix(_)
    ));
    let mut master = 0;
    let mut slave = 0;
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        },
        0
    );
    let mut name = [0 as libc::c_char; 256];
    assert_eq!(
        unsafe { libc::ttyname_r(slave, name.as_mut_ptr(), name.len()) },
        0
    );
    let name = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }
        .to_str()
        .unwrap();
    std::os::unix::fs::symlink(name, root.join("serial-link")).unwrap();
    assert!(matches!(
        Target::parse(Some(root.join("serial-link").to_str().unwrap()))
            .unwrap(),
        Target::Serial(_)
    ));
    unsafe {
        libc::close(master);
        libc::close(slave);
    }
    drop(listener);
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn unix_socket_mode_owned_cleanup_and_interruptible_shutdown() {
    use std::os::unix::fs::PermissionsExt;
    let mut harness = Harness::new(true);
    let path = harness.config.unix_socket.as_ref().unwrap().clone();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let target = Target::parse(Some(path.to_str().unwrap())).unwrap();
    let mut client = Client::connect(&target, Duration::from_secs(2)).unwrap();
    assert!(
        client
            .request(Request::new(id(1), "dial.list", json!({})))
            .unwrap()
            .error
            .is_none()
    );
    let _idle = harness.socket();
    let started = Instant::now();
    harness.stop.store(true, Ordering::Release);
    for handle in harness.handles.drain(..) {
        handle.join().unwrap();
    }
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(!path.exists());
}
#[test]
fn client_stdin_file_eof_all_reliable_transports_and_udp_uncertainty() {
    let harness = Harness::new(true);
    let file = harness.root.join("input");
    fs::write(&file, b"0\n100\n42\n").unwrap();
    let targets = [
        harness.target(),
        Target::parse(Some(&format!("http://{}", harness.config.tcp_bind)))
            .unwrap(),
        Target::parse(Some(
            harness
                .config
                .unix_socket
                .as_ref()
                .unwrap()
                .to_str()
                .unwrap(),
        ))
        .unwrap(),
    ];
    for target in targets {
        let result = client::stream_stdin(
            &target,
            selection(Field::Needle),
            fs::File::open(&file).unwrap(),
            Duration::from_secs(2),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        assert_eq!(result["accepted_value"], 42);
        assert_eq!(result["delivery"]["status"], "delivered");
    }
    let target =
        Target::parse(Some(&format!("udp://{}", harness.config.tcp_bind)))
            .unwrap();
    let result = client::stream_stdin(
        &target,
        selection(Field::Needle),
        fs::File::open(&file).unwrap(),
        Duration::from_secs(2),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    assert_eq!(result["uncertain"], true);
    assert!(Client::connect(&target, Duration::from_millis(100)).is_err());
}
#[test]
fn blocked_partial_stdin_is_cancellable_and_workers_join() {
    use std::os::fd::FromRawFd;
    let harness = Harness::new(false);
    let mut descriptors = [0; 2];
    assert_eq!(unsafe { libc::pipe(descriptors.as_mut_ptr()) }, 0);
    let input = unsafe { fs::File::from_raw_fd(descriptors[0]) };
    let mut writer = unsafe { fs::File::from_raw_fd(descriptors[1]) };
    writer.write_all(b"4").unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = stop.clone();
    let target = harness.target();
    let handle = thread::spawn(move || {
        client::stream_stdin(
            &target,
            selection(Field::Needle),
            input,
            Duration::from_secs(2),
            worker_stop,
        )
    });
    thread::sleep(Duration::from_millis(100));
    let start = Instant::now();
    stop.store(true, Ordering::Release);
    assert_eq!(handle.join().unwrap().unwrap_err().code, "interrupted");
    assert!(start.elapsed() < Duration::from_secs(1));
    drop(writer);
}

#[test]
fn connection_cap_and_replaced_unix_path_cleanup_remain_bounded() {
    let root = root();
    let (controller, _) = controller(false);
    let store =
        Store::open(&root, store_capacity!(8), Config::default().store_timeout)
            .unwrap();
    let service = Service::new(controller.clone(), store);
    let path = root.join("socket");
    let mut config = Config {
        serial_port: emulated_port(),
        unix_socket: Some(path.clone()),
        max_connections: connection_limit!(1),
        io_timeout: Duration::from_secs(1),
        ..Default::default()
    };
    let stop = Arc::new(AtomicBool::new(false));
    let handles = listen(service, &mut config, &stop);
    let mut admitted = TcpStream::connect(config.tcp_bind.as_str()).unwrap();
    admitted.write_all(&[0]).unwrap();
    thread::sleep(Duration::from_millis(50));
    let mut rejected = TcpStream::connect(config.tcp_bind.as_str()).unwrap();
    rejected
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let mut byte = [0];
    match rejected.read(&mut byte) {
        Ok(0) => {}
        Err(error) => assert!(!matches!(
            error.kind(),
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
        )),
        result => panic!("over-cap connection was not closed: {result:?}"),
    }
    fs::remove_file(&path).unwrap();
    fs::write(&path, b"replacement belongs to someone else").unwrap();
    let started = Instant::now();
    stop.store(true, Ordering::Release);
    for handle in handles {
        handle.join().unwrap();
    }
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(
        fs::read(&path).unwrap(),
        b"replacement belongs to someone else"
    );
    controller.shutdown(false, Duration::from_secs(1)).unwrap();
    fs::remove_dir_all(root).unwrap();
}
