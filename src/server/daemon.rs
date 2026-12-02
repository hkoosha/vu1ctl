use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::thread::{
    self,
    JoinHandle,
};
use std::time::{
    Duration,
    Instant,
};

use serde_json::json;

use crate::sensors::config::default_path;
use crate::serial::controller::Controller;
use crate::server::config::{
    Config,
    default_state_dir,
};
use crate::server::http::run_listeners;
use crate::server::os::Stop;
use crate::server::rpc::RpcError;
use crate::server::service::{
    Service,
    hardware,
};
use crate::server::store::Store;

fn error(
    code: &str,
    message: impl Into<String>,
) -> RpcError {
    RpcError {
        code: code.into(),
        message: message.into(),
        details: None,
    }
}
fn join_until(
    handle: JoinHandle<()>,
    deadline: Instant,
) -> Result<(), RpcError> {
    while !handle.is_finished() {
        if Instant::now() >= deadline {
            return Err(error(
                "shutdown",
                "worker did not stop within shutdown budget",
            ));
        }
        thread::sleep(Duration::from_millis(10));
    }
    handle
        .join()
        .map_err(|_| error("shutdown", "worker panicked"))
}
fn remaining(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

/// Runs the single-hub daemon until `stop` (the OS stop signals, or a service
/// manager's stop): owns the serial port and state directory, serves every
/// listener, and on shutdown stops admission, writes zero/off through the
/// serial owner and joins all workers. `provision_timeout` bounds startup
/// provisioning in place of `serial_operation_timeout_ms`.
pub fn run(
    config: Option<PathBuf>,
    state_dir: Option<PathBuf>,
    provision_timeout: Option<Duration>,
    stop: &Stop,
) -> Result<(), RpcError> {
    let path = match config {
        Some(path) => path,
        None => default_path()?,
    };
    let root = match state_dir {
        Some(path) => path,
        None => default_state_dir()?,
    };
    let config = Config::load(&path)?;
    let flag = stop.flag().clone();
    let mut errors = Vec::new();
    let result = (|| {
        let store =
            Store::open(&root, config.store_capacity, config.store_timeout)?;
        let opened = config.serial_device().and_then(|port| {
            Controller::open(&port, config.controller_config()?)
                .map_err(hardware)
        });
        let controller = match opened {
            Ok(controller) => controller,
            Err(original) => {
                if let Err(cleanup) = store.shutdown(config.shutdown_timeout) {
                    errors.push(cleanup);
                }
                return Err(original);
            }
        };
        let service = Service::with_timeout(
            controller.clone(),
            store.clone(),
            config.serial_operation_timeout,
        );
        let mut listeners = Vec::new();
        let mut startup_worker = None;
        let operating = (|| {
            let (startup_tx, startup_rx) = mpsc::sync_channel(1);
            let startup_service = service.clone();
            let startup_stop = flag.clone();
            let provision = config.startup_provision.then(|| {
                provision_timeout.unwrap_or(config.serial_operation_timeout)
            });
            let startup_timeout = config.startup_timeout;
            startup_worker = Some(
                thread::Builder::new()
                    .name("vu1-startup".into())
                    .spawn(move || {
                        let result = startup_service.startup_interruptible(
                            provision,
                            startup_timeout,
                            &startup_stop,
                        );
                        let _ = startup_tx.try_send(result);
                    })
                    .map_err(|e| error("startup", e.to_string()))?,
            );
            loop {
                if stop.is_stopped() {
                    return Ok(());
                }
                match startup_rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(result) => {
                        result?;
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(error) => {
                        return Err(self::error("startup", error.to_string()));
                    }
                }
            }
            if let Some(worker) = startup_worker.take() {
                join_until(worker, Instant::now() + Duration::from_secs(1))?;
            }
            if stop.is_stopped() {
                return Ok(());
            }
            listeners = run_listeners(service, config.clone(), flag.clone())?;
            tracing::info!(tcp=%config.tcp_bind,state=%root.display(),"VU1 daemon ready; connected peers have unrestricted hardware control");
            stop.wait();
            Ok(())
        })();
        flag.store(true, Ordering::Release);
        let deadline = Instant::now() + config.shutdown_timeout;
        // Listener/session stop first prevents new admissions. The controller owns all zero/off I/O and revision invalidation.
        for listener in listeners {
            if let Err(error) = join_until(listener, deadline) {
                errors.push(error);
            }
        }
        if let Err(error) = controller.shutdown(true, remaining(deadline)) {
            errors.push(hardware(error));
        }
        if let Some(worker) = startup_worker
            && let Err(error) = join_until(worker, deadline)
        {
            errors.push(error);
        }
        if let Err(error) = store.shutdown(remaining(deadline)) {
            errors.push(error);
        }
        operating
    })();
    if let Err(error) = result {
        errors.insert(0, error);
    }
    match errors.len() {
        0 => Ok(()),
        // A single failure keeps its own code, so callers map it to the right exit status.
        1 => Err(errors.remove(0)),
        _ => Err(RpcError {
            code: errors[0].code.clone(),
            message: errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; "),
            details: Some(json!({"errors":errors})),
        }),
    }
}
