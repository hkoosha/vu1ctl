//! The `serialport`-backed transport and enumeration every host shares; hosts
//! add only exclusivity, identity, naming and error mapping.
use std::io::{
    self,
    Read,
    Write,
};
use std::time::Duration;

use super::UsbId;
use crate::serial::Error;
use crate::serial::transport::{
    SerialPortPath,
    Transport,
};

struct SerialTransport {
    port: Box<dyn serialport::SerialPort>,
}
impl Transport for SerialTransport {
    fn read(
        &mut self,
        buffer: &mut [u8],
        timeout: Duration,
    ) -> io::Result<usize> {
        self.port.set_timeout(timeout).map_err(io::Error::other)?;
        self.port.read(buffer)
    }
    fn write(
        &mut self,
        bytes: &[u8],
        timeout: Duration,
    ) -> io::Result<usize> {
        self.port.set_timeout(timeout).map_err(io::Error::other)?;
        self.port.write(bytes)
    }
    fn clear_input(&mut self) -> io::Result<()> {
        self.port
            .clear(serialport::ClearBuffer::Input)
            .map_err(io::Error::other)
    }
}

/// 115200 8N1 without flow control, as the hub speaks.
pub(super) fn builder(name: &SerialPortPath) -> serialport::SerialPortBuilder {
    serialport::new(name.as_str(), 115200)
        .data_bits(serialport::DataBits::Eight)
        .parity(serialport::Parity::None)
        .stop_bits(serialport::StopBits::One)
        .flow_control(serialport::FlowControl::None)
        .timeout(Duration::from_millis(500))
}

/// Opens `builder` as a transport; the host maps the error.
pub(super) fn open(
    builder: serialport::SerialPortBuilder
) -> Result<Box<dyn Transport>, serialport::Error> {
    let port = builder.open()?;
    Ok(Box::new(SerialTransport { port }))
}

/// Names of attached USB serial ports with identity `id`, as the OS lists
/// them (possibly several per device).
pub(super) fn usb_ports(id: UsbId) -> Result<Vec<String>, Error> {
    let ports = serialport::available_ports().map_err(|e| {
        Error::PortUnavailable(format!("serial port enumeration failed: {e}"))
    })?;
    Ok(ports
        .into_iter()
        .filter(|port| {
            matches!(
                &port.port_type,
                serialport::SerialPortType::UsbPort(usb)
                    if usb.vid == id.vid && usb.pid == id.pid
            )
        })
        .map(|port| port.port_name)
        .collect())
}

/// Enumerated names as port names; the OS never lists an invalid one.
pub(super) fn port_names(
    names: Vec<String>
) -> Result<Vec<SerialPortPath>, Error> {
    names
        .into_iter()
        .map(|name| {
            SerialPortPath::try_make(name).map_err(|_| {
                Error::PortUnavailable(
                    "serial port enumeration returned an invalid port name"
                        .into(),
                )
            })
        })
        .collect()
}
