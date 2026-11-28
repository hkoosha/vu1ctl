use std::collections::BTreeMap;
use std::net::{
    SocketAddr,
    ToSocketAddrs,
    UdpSocket,
};
use std::sync::Arc;
use std::sync::atomic::{
    AtomicBool,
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

use serde_json::{
    Value,
    json,
};

use crate::server::config::{
    Config,
    SessionLimit,
};
use crate::server::rpc::{
    Request,
    RequestId,
    Response,
    RpcError,
    UNSOLICITED_ID,
};
use crate::server::stream::{
    Delimiter,
    Registry,
    Selection,
    StreamId,
    stream_id_argument,
};
use crate::server::target::Port;

pub const MAX_DATAGRAM: usize = 1200;
struct Endpoint {
    id: StreamId,
    control: SocketAddr,
    delimiter: Delimiter,
    keepalive: bool,
    last_pong: Instant,
}
struct Cached {
    request: Vec<u8>,
    response: Vec<u8>,
    at: Instant,
}

pub fn spawn(
    config: &Config,
    stop: Arc<AtomicBool>,
    registry: Registry,
) -> Result<JoinHandle<()>, RpcError> {
    let bind = config.udp_bind.as_ref().unwrap_or(&config.tcp_bind);
    let addresses: Vec<_> = bind.to_socket_addrs()?.collect();
    if addresses.is_empty()
        || (!config.allow_remote_udp
            && addresses.iter().any(|a| !a.ip().is_loopback()))
    {
        return Err(RpcError::validation(
            "non-loopback UDP requires explicit allow_remote_udp",
        ));
    }
    let socket = UdpSocket::bind(addresses.as_slice())?;
    socket.set_read_timeout(Some(
        config.io_timeout.min(Duration::from_millis(100)),
    ))?;
    socket.set_write_timeout(Some(
        config.io_timeout.min(Duration::from_millis(10)),
    ))?;
    let cap = config.max_sessions;
    let keepalive = config.keepalive_interval;
    let retention = config.idle_timeout.max(Duration::from_secs(1));
    Ok(thread::Builder::new().name("vu1-udp".into()).spawn(move || {
        let mut endpoints = BTreeMap::<SocketAddr, Endpoint>::new();
        let mut cache = BTreeMap::<(SocketAddr, RequestId), Cached>::new();
        let mut buffer = [0; MAX_DATAGRAM + 1];
        while !stop.load(Ordering::Acquire) {
            registry.sweep();
            endpoints.retain(|peer, endpoint| {
                if registry.tick(endpoint.id).is_err() {
                    if let Ok(value) = registry.status(endpoint.id) { send_response(&socket, endpoint.control, &Response::success(UNSOLICITED_ID, value)); }
                    return false;
                }
                if endpoint.keepalive && endpoint.last_pong.elapsed() >= keepalive {
                    let _ = socket.send_to(&[endpoint.delimiter.raw()], peer); endpoint.last_pong = Instant::now();
                }
                true
            });
            cache.retain(|_, entry| entry.at.elapsed() < retention);
            match socket.recv_from(&mut buffer) {
                Ok((length, peer)) => {
                    if length > MAX_DATAGRAM { continue; }
                    if let Some(endpoint) = endpoints.get(&peer) {
                        // Once selected, this source endpoint is always numeric, never JSON.
                        if registry.feed(endpoint.id, &buffer[..length]).is_err() {
                            let endpoint = endpoints.remove(&peer).expect("endpoint was present");
                            if let Ok(value) = registry.status(endpoint.id) { send_response(&socket, endpoint.control, &Response::success(UNSOLICITED_ID, value)); }
                        }
                        continue;
                    }
                    let request: Request = match serde_json::from_slice(&buffer[..length]) { Ok(request) => request, Err(_) => continue };
                    let key = (peer, request.id);
                    if let Some(cached) = cache.get(&key) {
                        if cached.request == buffer[..length] { let _ = socket.send_to(&cached.response, peer); }
                        continue;
                    }
                    let result = if let Err(e) = request.version.require_supported() { Err(RpcError::new("unsupported_version", e.to_string())) }
                    else { match request.operation.as_str() {
                        "stream.open" => open(&registry, &mut endpoints, peer, request.arguments, cap),
                        "stream.status" => registry.control("stream.status", request.arguments),
                        "stream.finish" => stream_id_argument(&request.arguments).and_then(|id| {
                            endpoints.retain(|_, endpoint| endpoint.id != id);
                            registry.stop_admission(id).map(|value| json!({"observed": value, "uncertain": true, "transport": "udp", "message": "UDP loss/reordering and late data prevent guaranteed final delivery"}))
                        }),
                        _ => Err(RpcError::new("unsupported_transport", "UDP supports stream open/status/finish only, not management commands")),
                    } };
                    let response = match result { Ok(value) => Response::success(request.id, value), Err(error) => Response::failure(request.id, error) };
                    if let Ok(response) = crate::server::rpc::encode_json(&response, MAX_DATAGRAM)
                        && response.len() <= MAX_DATAGRAM {
                            let _ = socket.send_to(&response, peer);
                            while cache.len() >= cap.raw().saturating_mul(4).max(1) {
                                if let Some(key) = cache.iter().min_by_key(|(_,v)| v.at).map(|(k,_)| *k) { cache.remove(&key); } else { break; }
                            }
                            cache.insert(key, Cached { request: buffer[..length].to_vec(), response, at: Instant::now() });
                        }
                }
                Err(error) if matches!(error.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted) => {},
                Err(error) => { tracing::warn!(%error, "UDP receive failed"); stop.store(true, Ordering::Release); }
            }
        }
        let closing_deadline = Instant::now() + Duration::from_millis(100);
        for endpoint in endpoints.values() {
            registry.close(endpoint.id, RpcError::new("shutdown", "server stopped"));
            if Instant::now() < closing_deadline
                && let Ok(value) = registry.status(endpoint.id) { send_response(&socket, endpoint.control, &Response::success(UNSOLICITED_ID, value)); }
        }
    })?)
}
fn open(
    registry: &Registry,
    endpoints: &mut BTreeMap<SocketAddr, Endpoint>,
    peer: SocketAddr,
    mut arguments: Value,
    cap: SessionLimit,
) -> Result<Value, RpcError> {
    let object = arguments.as_object_mut().ok_or_else(|| {
        RpcError::validation("UDP selection must be an object")
    })?;
    let port = object
        .remove("data_port")
        .and_then(|v| v.as_u64())
        .and_then(|raw| u16::try_from(raw).ok())
        .and_then(|raw| Port::try_make(raw).ok())
        .ok_or_else(|| RpcError::validation("data_port must be in 1..65535"))?;
    if port == peer.port() {
        return Err(RpcError::validation(
            "UDP control and data must use separate source endpoints",
        ));
    }
    let data = SocketAddr::new(peer.ip(), port.raw());
    if endpoints.contains_key(&data) {
        return Err(RpcError::validation(
            "data source endpoint already has an active selection",
        ));
    }
    if endpoints.len() >= cap {
        return Err(RpcError::new("overloaded", "UDP session cap reached"));
    }
    let selection: Selection = serde_json::from_value(arguments)?;
    let agreement = registry.open(selection)?;
    endpoints.insert(
        data,
        Endpoint {
            id: agreement.stream_id,
            control: peer,
            delimiter: agreement.selection.delimiter,
            keepalive: agreement.selection.keepalive,
            last_pong: Instant::now(),
        },
    );
    Ok(serde_json::to_value(agreement)?)
}
fn send_response(
    socket: &UdpSocket,
    peer: SocketAddr,
    response: &Response,
) {
    if let Ok(bytes) = crate::server::rpc::encode_json(response, MAX_DATAGRAM) {
        let _ = socket.send_to(&bytes, peer);
    }
}
