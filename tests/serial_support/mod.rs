use std::collections::VecDeque;
use std::sync::mpsc::{
    self,
    Receiver,
    Sender,
};
use std::sync::{
    Arc,
    Mutex,
};
use std::time::Duration;
use std::{
    io,
    thread,
};

use vu1ctl::serial::transport::Transport;
use vu1ctl::serial::{
    Controller,
    ControllerConfig,
};

pub const UID_TEXT: &str = "000102030405060708090a0b";
pub fn uid() -> vu1ctl::serial::device::DialUid {
    UID_TEXT.parse().unwrap()
}
pub fn frame(
    command: u8,
    data_type: u8,
    payload: &[u8],
) -> Vec<u8> {
    let mut text =
        format!("<{command:02X}{data_type:02X}{:04X}", payload.len());
    for byte in payload {
        text.push_str(&format!("{byte:02X}"));
    }
    text.push_str("\r\n");
    text.into_bytes()
}
pub fn request(
    command: u8,
    data_type: u8,
    payload: &[u8],
) -> Vec<u8> {
    let mut frame = frame(command, data_type, payload);
    frame[0] = b'>';
    frame
}
pub struct Step {
    pub request: Vec<u8>,
    pub response: Vec<u8>,
    pub gate: Option<Receiver<()>>,
    pub disconnect: bool,
}
impl Step {
    pub fn new(
        request: impl AsRef<[u8]>,
        response: impl AsRef<[u8]>,
    ) -> Self {
        Self {
            request: request.as_ref().to_vec(),
            response: response.as_ref().to_vec(),
            gate: None,
            disconnect: false,
        }
    }
    pub fn ack(request: impl AsRef<[u8]>) -> Self {
        let request = request.as_ref();
        let cmd = u8::from_str_radix(
            std::str::from_utf8(&request[1..3]).unwrap(),
            16,
        )
        .unwrap();
        Self::new(
            request,
            frame(
                cmd,
                5,
                &[
                    0,
                    0,
                    0,
                    0,
                ],
            ),
        )
    }
    pub fn gated(mut self) -> (Self, Sender<()>) {
        let (tx, rx) = mpsc::channel();
        self.gate = Some(rx);
        (self, tx)
    }
}
struct State {
    steps: VecDeque<Step>,
    response: VecDeque<u8>,
    writing: Vec<u8>,
    gate: Option<Receiver<()>>,
    disconnect: bool,
    log: Vec<Vec<u8>>,
}
struct Script {
    shared: Arc<Mutex<State>>,
    events: Sender<Vec<u8>>,
    max_read: usize,
    max_write: usize,
}
impl Transport for Script {
    fn read(
        &mut self,
        buffer: &mut [u8],
        timeout: Duration,
    ) -> io::Result<usize> {
        let gate = self.shared.lock().unwrap().gate.take();
        if let Some(gate) = gate
            && let Err(error) = gate.recv_timeout(timeout)
        {
            self.shared.lock().unwrap().gate = Some(gate);
            return Err(io::Error::new(io::ErrorKind::TimedOut, error));
        }
        let mut state = self.shared.lock().unwrap();
        if state.disconnect {
            state.disconnect = false;
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "emulated hub unplugged",
            ));
        }
        if state.response.is_empty() {
            drop(state);
            thread::sleep(timeout);
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "emulated read timeout",
            ));
        }
        let count = buffer.len().min(state.response.len()).min(self.max_read);
        for byte in &mut buffer[..count] {
            *byte = state.response.pop_front().unwrap();
        }
        Ok(count)
    }
    fn write(
        &mut self,
        bytes: &[u8],
        _timeout: Duration,
    ) -> io::Result<usize> {
        let count = bytes.len().min(self.max_write);
        let mut state = self.shared.lock().unwrap();
        state.writing.extend_from_slice(&bytes[..count]);
        let expected = &state
            .steps
            .front()
            .expect("unexpected serial command after transcript ended")
            .request;
        assert!(
            state.writing.len() <= expected.len(),
            "serial command exceeds transcript length"
        );
        assert_eq!(
            state.writing,
            expected[..state.writing.len()],
            "serial command bytes differ"
        );
        if state.writing.len() == expected.len() {
            let step = state.steps.pop_front().unwrap();
            let written = std::mem::take(&mut state.writing);
            state.log.push(written.clone());
            let _ = self.events.send(written);
            state.response.extend(step.response);
            state.gate = step.gate;
            state.disconnect = step.disconnect;
        }
        Ok(count)
    }
    fn clear_input(&mut self) -> io::Result<()> {
        self.shared.lock().unwrap().response.clear();
        Ok(())
    }
}
pub struct Harness {
    shared: Arc<Mutex<State>>,
    pub events: Receiver<Vec<u8>>,
}
impl Harness {
    pub fn open(
        steps: Vec<Step>,
        config: ControllerConfig,
    ) -> (Controller, Self) {
        Self::open_startup(
            vec![
                Step::new(b">07010000\r\n", frame(7, 2, &[1])),
                Step::new(
                    b">0B02000100\r\n",
                    frame(
                        11,
                        2,
                        &[
                            0,
                            1,
                            2,
                            3,
                            4,
                            5,
                            6,
                            7,
                            8,
                            9,
                            10,
                            11,
                        ],
                    ),
                ),
            ],
            steps,
            config,
        )
    }
    pub fn open_startup(
        startup: Vec<Step>,
        steps: Vec<Step>,
        config: ControllerConfig,
    ) -> (Controller, Self) {
        let (controller, harness) =
            Self::try_open_startup(startup, steps, config);
        (controller.unwrap(), harness)
    }
    pub fn try_open_startup(
        mut startup: Vec<Step>,
        mut steps: Vec<Step>,
        config: ControllerConfig,
    ) -> (Result<Controller, vu1ctl::serial::Error>, Self) {
        startup.append(&mut steps);
        let shared = Arc::new(Mutex::new(State {
            steps: startup.into(),
            response: VecDeque::new(),
            writing: Vec::new(),
            gate: None,
            disconnect: false,
            log: Vec::new(),
        }));
        let (tx, events) = mpsc::channel();
        let controller = Controller::with_transport(
            Script {
                shared: shared.clone(),
                events: tx,
                max_read: 7,
                max_write: 11,
            },
            config,
        );
        (controller, Self { shared, events })
    }
    pub fn next_command(
        &self,
        command: u8,
    ) -> Vec<u8> {
        loop {
            let bytes = self
                .events
                .recv_timeout(Duration::from_secs(2))
                .expect("serial command was not sent");
            if u8::from_str_radix(
                std::str::from_utf8(&bytes[1..3]).unwrap(),
                16,
            )
            .unwrap()
                == command
            {
                return bytes;
            }
        }
    }
    pub fn finish(
        self,
        controller: &Controller,
    ) {
        controller.shutdown(false, Duration::from_secs(2)).unwrap();
        let state = self.shared.lock().unwrap();
        assert!(
            state.steps.is_empty(),
            "unconsumed transcript steps: {}",
            state.steps.len()
        );
        assert!(state.writing.is_empty());
    }
    pub fn log(&self) -> Vec<Vec<u8>> {
        self.shared.lock().unwrap().log.clone()
    }
}
pub fn config() -> ControllerConfig {
    ControllerConfig {
        update_interval: Duration::ZERO,
        reply_timeout: Duration::from_millis(200),
        operation_timeout: Duration::from_secs(2),
        resync_quiet: Duration::from_millis(1),
        resync_timeout: Duration::from_millis(10),
        retry_initial: Duration::from_millis(1),
        retry_max: Duration::from_millis(10),
        image_chunk_interval: Duration::ZERO,
        provision_interval: Duration::ZERO,
        ..ControllerConfig::default()
    }
}
pub fn percent(value: u8) -> vu1ctl::serial::needle::Percent {
    vu1ctl::serial::needle::Percent::try_make(value).unwrap()
}
pub fn channel(value: u8) -> vu1ctl::serial::backlight::ColorChannel {
    vu1ctl::serial::backlight::ColorChannel::try_make(value).unwrap()
}
pub fn easing_bytes(values: [u32; 4]) -> Vec<u8> {
    values.into_iter().flat_map(u32::to_be_bytes).collect()
}
