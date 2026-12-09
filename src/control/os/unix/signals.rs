//! `StopSignals` on Unix: SIGINT and SIGTERM (launchd and systemd stop with
//! SIGTERM).
use std::{
    io,
    thread,
};

use signal_hook::consts::{
    SIGINT,
    SIGTERM,
};
use signal_hook::iterator::Signals;

use crate::control::os::{
    Host,
    Stop,
    StopSignals,
};

impl StopSignals for Host {
    /// A detached thread turns each signal into `stop.trigger()` for the rest
    /// of the process; repeated signals no longer terminate it.
    fn install(
        &self,
        stop: &Stop,
    ) -> io::Result<()> {
        let mut signals = Signals::new([
            SIGINT,
            SIGTERM,
        ])?;
        let stop = stop.clone();
        thread::Builder::new()
            .name("vu1-signals".into())
            .spawn(move || {
                for _ in signals.forever() {
                    stop.trigger();
                }
            })?;
        Ok(())
    }
}
