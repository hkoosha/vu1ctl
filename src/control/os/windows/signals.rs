//! `StopSignals` on Windows: a console control handler for Ctrl+C,
//! Ctrl+Break, console close, logoff and shutdown.
use std::sync::{
    Mutex,
    PoisonError,
};
use std::time::Duration;
use std::{
    io,
    thread,
};

use windows_sys::Win32::System::Console::{
    CTRL_BREAK_EVENT,
    CTRL_C_EVENT,
    CTRL_CLOSE_EVENT,
    CTRL_LOGOFF_EVENT,
    CTRL_SHUTDOWN_EVENT,
    GetConsoleWindow,
    SetConsoleCtrlHandler,
};
use windows_sys::core::BOOL;

use crate::control::os::{
    Host,
    Stop,
    StopSignals,
};

/// Every stop installed in this process; the handler triggers them all.
static STOPS: Mutex<Vec<Stop>> = Mutex::new(Vec::new());

/// Longer than Windows waits for a handler of a closing console (5 s) or a
/// shutdown (20 s): the process ends when `main` returns, not before.
const HOLD_EXIT: Duration = Duration::from_secs(30);

fn trigger_all() {
    for stop in STOPS.lock().unwrap_or_else(PoisonError::into_inner).iter() {
        stop.trigger();
    }
}

/// Runs on a thread Windows creates for each event. Returning from a close,
/// logoff or shutdown event ends the process at once, so those hold the
/// thread until `main` finishes its zero/off writes and exits.
unsafe extern "system" fn handler(event: u32) -> BOOL {
    match event {
        CTRL_C_EVENT | CTRL_BREAK_EVENT => {
            trigger_all();
            1
        }
        // A service has no console and receives logoff for every user that
        // logs off; it stops through the SCM instead.
        // SAFETY: no arguments; returns a window handle or null.
        CTRL_LOGOFF_EVENT if unsafe { GetConsoleWindow() }.is_null() => 1,
        CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT => {
            trigger_all();
            thread::sleep(HOLD_EXIT);
            1
        }
        _ => 0,
    }
}

impl StopSignals for Host {
    /// The handler is registered on the first call; later calls add their
    /// stop to it. Repeated events no longer terminate the process.
    fn install(
        &self,
        stop: &Stop,
    ) -> io::Result<()> {
        let mut stops = STOPS.lock().unwrap_or_else(PoisonError::into_inner);
        if stops.is_empty() {
            // SAFETY: registers a handler that lives as long as the process.
            if unsafe { SetConsoleCtrlHandler(Some(handler), 1) } == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        stops.push(stop.clone());
        Ok(())
    }
}
