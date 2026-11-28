//! macOS host: the shared Unix serial code, with enumeration reduced to the
//! call-out devices. macOS lists every USB serial port twice, as `/dev/tty.*`
//! (dial-in, blocks on DCD) and `/dev/cu.*`; only `cu.*` is one port per hub.
use super::{
    PortIdentity,
    SerialPorts,
    UsbId,
    port,
    unix,
};
use crate::serial::Error;
use crate::serial::transport::{
    SerialPortPath,
    Transport,
};

/// Every capability of this crate on macOS.
#[derive(Clone, Copy, Debug, Default)]
pub struct Host;

impl SerialPorts for Host {
    fn parse_name(
        &self,
        text: &str,
    ) -> Option<SerialPortPath> {
        unix::parse_name(text)
    }
    fn name_hint(&self) -> &'static str {
        unix::NAME_HINT
    }
    fn find_usb(
        &self,
        id: UsbId,
    ) -> Result<Vec<SerialPortPath>, Error> {
        let mut names = port::usb_ports(id)?;
        names.retain(|name| name.starts_with("/dev/cu."));
        port::port_names(names)
    }
    fn identify(
        &self,
        name: &SerialPortPath,
    ) -> Result<PortIdentity, Error> {
        unix::identify(name)
    }
    fn open(
        &self,
        name: &SerialPortPath,
    ) -> Result<Box<dyn Transport>, Error> {
        unix::open(name)
    }
}
