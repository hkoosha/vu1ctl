//! Windows host: `COMn` names, `GetCommState` identity and share-mode-0
//! (exclusive) opens. Windows COM handles are exclusive by default, so a
//! second opener fails with `ERROR_ACCESS_DENIED` without anything like
//! `TIOCEXCL`.
use std::ptr;

use windows_sys::Win32::Devices::Communication::{
    DCB,
    GetCommState,
};
use windows_sys::Win32::Foundation::{
    CloseHandle,
    ERROR_ACCESS_DENIED,
    ERROR_FILE_NOT_FOUND,
    ERROR_PATH_NOT_FOUND,
    ERROR_SHARING_VIOLATION,
    GENERIC_READ,
    GENERIC_WRITE,
    GetLastError,
    HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW,
    OPEN_EXISTING,
};

use super::{
    PortIdentity,
    SerialPorts,
    UsbId,
    port,
};
use crate::serial::Error;
use crate::serial::transport::{
    SerialPortPath,
    Transport,
};

/// Every capability of this crate on Windows.
#[derive(Clone, Copy, Debug, Default)]
pub struct Host;

/// `COMn` or `\\.\COMn` in any case, n in 1..=255, as `COMn`.
fn normalize(text: &str) -> Option<String> {
    let rest = match text.get(..4) {
        Some(r"\\.\") => &text[4..],
        _ => text,
    };
    let digits = rest
        .get(..3)
        .filter(|com| com.eq_ignore_ascii_case("COM"))
        .map(|_| &rest[3..])?;
    if digits.is_empty()
        || digits.starts_with('0')
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let number: u16 = digits.parse().ok()?;
    (1..=255).contains(&number).then(|| format!("COM{number}"))
}

/// An open COM handle, closed on drop.
struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle came from a successful CreateFileW and is closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// Opens `\\.\COMn` with share mode 0, as `serialport` does.
fn create(name: &SerialPortPath) -> Result<Handle, u32> {
    let wide: Vec<u16> = format!(r"\\.\{}", name.as_str())
        .encode_utf16()
        .chain([0])
        .collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            ptr::null(),
            OPEN_EXISTING,
            0,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        // SAFETY: plain thread-local error read right after the failed call.
        Err(unsafe { GetLastError() })
    }
    else {
        Ok(Handle(handle))
    }
}

fn open_error(
    name: &SerialPortPath,
    code: u32,
) -> Error {
    let error = std::io::Error::from_raw_os_error(code as i32);
    match code {
        ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION => {
            Error::PortBusy(format!("{name}: {error}"))
        }
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => {
            Error::InvalidInput(format!("{name}: no such COM port"))
        }
        _ => Error::PortUnavailable(format!("{name}: {error}")),
    }
}

impl SerialPorts for Host {
    fn parse_name(
        &self,
        text: &str,
    ) -> Option<SerialPortPath> {
        normalize(text).and_then(|name| SerialPortPath::try_make(name).ok())
    }
    fn name_hint(&self) -> &'static str {
        "a COM port name such as COM3"
    }
    fn find_usb(
        &self,
        id: UsbId,
    ) -> Result<Vec<SerialPortPath>, Error> {
        let mut names = port::usb_ports(id)?;
        names.retain_mut(|name| match normalize(name) {
            Some(normal) => {
                *name = normal;
                true
            }
            None => false,
        });
        port::port_names(names)
    }
    fn identify(
        &self,
        name: &SerialPortPath,
    ) -> Result<PortIdentity, Error> {
        let name = self.parse_name(name.as_str()).ok_or_else(|| {
            Error::InvalidInput(format!("{name}: not a COM port name"))
        })?;
        let handle = create(&name).map_err(|code| open_error(&name, code))?;
        // SAFETY: DCB is plain data; GetCommState fills it for a valid handle.
        let mut state: DCB = unsafe { std::mem::zeroed() };
        state.DCBlength = size_of::<DCB>() as u32;
        if unsafe { GetCommState(handle.0, &mut state) } == 0 {
            return Err(Error::InvalidInput(format!(
                "{name}: device is not an OS-identified serial port"
            )));
        }
        drop(handle);
        Ok(PortIdentity { name, device: None })
    }
    fn open(
        &self,
        name: &SerialPortPath,
    ) -> Result<Box<dyn Transport>, Error> {
        port::open(port::builder(name)).map_err(|error| {
            // `serialport` folds "busy" and "missing" into one kind; a probe
            // recovers the OS error code that tells them apart.
            match create(name) {
                Err(code) => open_error(name, code),
                Ok(_) => Error::PortUnavailable(format!("{name}: {error}")),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn com_names_parse_case_insensitively_with_or_without_prefix() {
        for (text, name) in [
            ("COM3", Some("COM3")),
            ("com3", Some("COM3")),
            (r"\\.\COM10", Some("COM10")),
            (r"\\.\com255", Some("COM255")),
            ("COM0", None),
            ("COM03", None),
            ("COM256", None),
            ("COM3:5340", None),
            ("COM", None),
            ("/dev/ttyUSB0", None),
            ("LPT1", None),
        ] {
            assert_eq!(normalize(text).as_deref(), name, "{text}");
        }
    }
}
