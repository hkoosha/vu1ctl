//! SCM services: `--service NAME` runs its command as the service main of
//! the service control dispatcher, reporting start, running, stop-pending
//! and stopped, and turning SCM stop, shutdown and preshutdown into `Stop`.
use std::any::Any;
use std::ffi::OsString;
use std::panic::{
    self,
    AssertUnwindSafe,
};
use std::sync::mpsc::{
    self,
    Sender,
};
use std::sync::{
    Arc,
    Mutex,
    PoisonError,
};
use std::time::Duration;

use windows_service::service::{
    ServiceControl,
    ServiceControlAccept,
    ServiceExitCode,
    ServiceState,
    ServiceStatus,
    ServiceType,
};
use windows_service::service_control_handler::{
    self,
    ServiceControlHandlerResult,
    ServiceStatusHandle,
};
use windows_service::service_dispatcher;
use windows_sys::Win32::Foundation::ERROR_FAILED_SERVICE_CONTROLLER_CONNECT;

use crate::control::error::CommandError;
use crate::control::os::Stop;

/// Added to the stop wait for the SCM's stop-pending deadline.
const STOP_MARGIN: Duration = Duration::from_secs(5);
/// The SCM's start-pending deadline: registration only, the body runs after
/// `Running`.
const START_WAIT: Duration = Duration::from_secs(10);

/// What `run` hands the service main, which the dispatcher calls without a
/// context argument.
struct Pending {
    stop: Stop,
    stop_wait: Duration,
    body: Box<dyn FnOnce() -> u8 + Send>,
    done: Sender<Outcome>,
}
static PENDING: Mutex<Option<Pending>> = Mutex::new(None);

/// How the service main ended.
enum Outcome {
    Exited(u8),
    Failed(String),
    Panicked(Box<dyn Any + Send>),
}

windows_service::define_windows_service!(ffi_service_main, service_main);

pub(super) fn run(
    name: &str,
    stop: &Stop,
    stop_wait: Duration,
    body: Box<dyn FnOnce() -> u8 + Send>,
) -> Result<u8, CommandError> {
    let (done, outcome) = mpsc::channel();
    *PENDING.lock().unwrap_or_else(PoisonError::into_inner) = Some(Pending {
        stop: stop.clone(),
        stop_wait,
        body,
        done,
    });
    let started = service_dispatcher::start(name, ffi_service_main);
    PENDING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    if let Err(error) = started {
        return Err(match error {
            windows_service::Error::Winapi(error)
                if error.raw_os_error()
                    == Some(ERROR_FAILED_SERVICE_CONTROLLER_CONNECT as i32) =>
            {
                CommandError::validation(format!(
                    "--service {name} runs only under the Windows service control manager; start it with Start-Service {name}, or run without --service"
                ))
            }
            other => CommandError::new(
                "service",
                format!("cannot start service {name}: {other}"),
            ),
        });
    }
    match outcome.try_recv() {
        Ok(Outcome::Exited(code)) => Ok(code),
        Ok(Outcome::Failed(message)) => {
            Err(CommandError::new("service", message))
        }
        Ok(Outcome::Panicked(payload)) => panic::resume_unwind(payload),
        Err(_) => Err(CommandError::new(
            "service",
            format!("the service control manager never started service {name}"),
        )),
    }
}

fn service_main(arguments: Vec<OsString>) {
    let Some(pending) = PENDING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
    else {
        return;
    };
    let name = arguments.into_iter().next().unwrap_or_default();
    let outcome = serve(&name, pending.stop, pending.stop_wait, pending.body);
    let _ = pending.done.send(outcome);
}

/// The status the SCM last saw, shared by the service main and the control
/// handler; None until registration.
type Shared = Arc<Mutex<Option<Status>>>;

struct Status {
    handle: ServiceStatusHandle,
    state: ServiceState,
    stop_wait_hint: Duration,
}
impl Status {
    fn report(
        &mut self,
        state: ServiceState,
        exit_code: ServiceExitCode,
    ) -> windows_service::Result<()> {
        let (controls_accepted, wait_hint) = match state {
            ServiceState::Running => (
                ServiceControlAccept::STOP
                    | ServiceControlAccept::SHUTDOWN
                    | ServiceControlAccept::PRESHUTDOWN,
                Duration::ZERO,
            ),
            ServiceState::StartPending => {
                (ServiceControlAccept::empty(), START_WAIT)
            }
            ServiceState::StopPending => {
                (ServiceControlAccept::empty(), self.stop_wait_hint)
            }
            _ => (ServiceControlAccept::empty(), Duration::ZERO),
        };
        let pending = matches!(
            state,
            ServiceState::StartPending | ServiceState::StopPending
        );
        self.handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted,
            exit_code,
            checkpoint: u32::from(pending),
            wait_hint,
            process_id: None,
        })?;
        self.state = state;
        Ok(())
    }
    /// Stop-pending, unless the service already stops or has stopped.
    fn stopping(&mut self) -> windows_service::Result<()> {
        match self.state {
            ServiceState::StopPending | ServiceState::Stopped => Ok(()),
            _ => self
                .report(ServiceState::StopPending, ServiceExitCode::NO_ERROR),
        }
    }
}

/// Registers the control handler, reports start-pending then running, runs
/// `body` and reports stopped with its exit code.
fn serve(
    name: &OsString,
    stop: Stop,
    stop_wait: Duration,
    body: Box<dyn FnOnce() -> u8 + Send>,
) -> Outcome {
    let shared: Shared = Arc::new(Mutex::new(None));
    let handler = {
        let shared = Arc::clone(&shared);
        let stop = stop.clone();
        move |control| match control {
            ServiceControl::Stop
            | ServiceControl::Shutdown
            | ServiceControl::Preshutdown => {
                stop.trigger();
                let mut status =
                    shared.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(status) = status.as_mut()
                    && let Err(error) = status.stopping()
                {
                    tracing::warn!(
                        "cannot report the service stopping: {error}"
                    );
                }
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        }
    };
    // Held while registering, so a stop request that arrives at once waits
    // until its status can be reported.
    let mut status = shared.lock().unwrap_or_else(PoisonError::into_inner);
    let handle = match service_control_handler::register(name, handler) {
        Ok(handle) => handle,
        Err(error) => {
            return Outcome::Failed(format!(
                "cannot register the service control handler: {error}"
            ));
        }
    };
    let current = status.insert(Status {
        handle,
        state: ServiceState::Stopped,
        stop_wait_hint: stop_wait + STOP_MARGIN,
    });
    let started = current
        .report(ServiceState::StartPending, ServiceExitCode::NO_ERROR)
        .and_then(|()| {
            if stop.is_stopped() {
                current.stopping()
            }
            else {
                current.report(ServiceState::Running, ServiceExitCode::NO_ERROR)
            }
        });
    if let Err(error) = started {
        let _ = current
            .report(ServiceState::Stopped, ServiceExitCode::ServiceSpecific(1));
        return Outcome::Failed(format!(
            "cannot report the service running: {error}"
        ));
    }
    drop(status);
    let ran = panic::catch_unwind(AssertUnwindSafe(body));
    let exit_code = match &ran {
        Ok(0) => ServiceExitCode::NO_ERROR,
        Ok(code) => ServiceExitCode::ServiceSpecific(u32::from(*code)),
        Err(_) => ServiceExitCode::ServiceSpecific(101),
    };
    let mut status = shared.lock().unwrap_or_else(PoisonError::into_inner);
    let current = status.as_mut().expect("registered above");
    if let Err(error) = current.report(ServiceState::Stopped, exit_code) {
        tracing::warn!("cannot report the service stopped: {error}");
    }
    match ran {
        Ok(code) => Outcome::Exited(code),
        Err(payload) => Outcome::Panicked(payload),
    }
}
