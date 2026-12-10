//! The `smc` source's macOS half: AppleSMC key reads through its IOKit user
//! client, which any user may open, on Intel and Apple Silicon alike.
use std::collections::{
    BTreeMap,
    BTreeSet,
};
use std::{
    fmt,
    mem,
    ptr,
};

use io_kit_sys::ret::{
    IOReturn,
    kIOReturnSuccess,
};
use io_kit_sys::types::{
    IO_OBJECT_NULL,
    io_connect_t,
};
use io_kit_sys::{
    IOConnectCallStructMethod,
    IOObjectRelease,
    IOServiceClose,
    IOServiceGetMatchingService,
    IOServiceMatching,
    IOServiceOpen,
};
use mach2::port::MACH_PORT_NULL;
use mach2::traps::mach_task_self;

use crate::control::error::CommandError;
use crate::os::SensorBackend;
use crate::sensors::binding::SensorValue;
use crate::sensors::reading::{
    Reading,
    SensorId,
};
use crate::sensors::smc::{
    self,
    SmcValue,
};

/// `kSMCHandleYPCEvent`: the user client's struct method for every command.
const HANDLE_EVENT: u32 = 2;
/// SMC commands, in `KeyData::command`.
const READ_BYTES: u8 = 5;
const READ_INDEX: u8 = 8;
const READ_KEY_INFO: u8 = 9;
/// The key whose `ui32` value is the number of keys.
const KEY_COUNT: [u8; 4] = *b"#KEY";

fn source_error(message: impl Into<String>) -> CommandError {
    CommandError::new("sensor_source", message)
}

/// `SMCKeyData_keyInfo_t`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct KeyInfo {
    size: u32,
    data_type: u32,
    _attributes: u8,
}

/// `SMCKeyData_t`, the 80-byte struct every command sends and receives.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct KeyData {
    key: u32,
    /// `SMCKeyData_vers_t`.
    _version: [u8; 6],
    /// `SMCKeyData_pLimitData_t`.
    _limits: [u32; 4],
    info: KeyInfo,
    result: u8,
    _status: u8,
    command: u8,
    index: u32,
    bytes: [u8; 32],
}
const _: () = {
    assert!(mem::offset_of!(KeyData, info) == 28);
    assert!(mem::offset_of!(KeyData, result) == 40);
    assert!(mem::offset_of!(KeyData, index) == 44);
    assert!(mem::offset_of!(KeyData, bytes) == 48);
    assert!(mem::size_of::<KeyData>() == 80);
};

/// A key `smc::wanted` maps, with what `READ_KEY_INFO` said about it.
#[derive(Clone, Copy, Debug)]
struct Key {
    key: [u8; 4],
    info: KeyInfo,
}

/// The `smc` source: opens AppleSMC and lists its keys on first use, then
/// reads the cached keys' values on every `list` and `sample`. A failed open
/// is retried on the next use.
#[derive(Debug, Default)]
pub(super) struct Smc {
    connection: Option<Connection>,
}
impl Smc {
    fn values(&mut self) -> Result<Vec<SmcValue>, CommandError> {
        if self.connection.is_none() {
            self.connection = Some(Connection::open()?);
        }
        let connection = self.connection.as_ref().expect("opened above");
        Ok(connection.values())
    }
}
impl SensorBackend for Smc {
    fn list(&mut self) -> Result<Vec<Reading>, CommandError> {
        Ok(smc::readings(&self.values()?))
    }
    fn sample(
        &mut self,
        ids: &BTreeSet<SensorId>,
    ) -> Result<BTreeMap<SensorId, Option<SensorValue>>, CommandError> {
        Ok(smc::sample(&self.values()?, ids))
    }
}

/// An open AppleSMC user client and the keys worth reading; closed on drop.
struct Connection {
    port: io_connect_t,
    keys: Vec<Key>,
}
impl fmt::Debug for Connection {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        f.debug_struct("Connection")
            .field("port", &self.port)
            .field("keys", &self.keys.len())
            .finish()
    }
}
impl Connection {
    fn open() -> Result<Self, CommandError> {
        // SAFETY: the name is NUL-terminated; IOServiceMatching returns a new
        // dictionary or null.
        let matching = unsafe { IOServiceMatching(c"AppleSMC".as_ptr()) };
        if matching.is_null() {
            return Err(source_error("AppleSMC: cannot build the IOKit query"));
        }
        // SAFETY: `matching` is a valid dictionary, whose one reference the
        // call consumes; MACH_PORT_NULL selects the default main port.
        let service = unsafe {
            IOServiceGetMatchingService(MACH_PORT_NULL, matching.cast_const())
        };
        if service == IO_OBJECT_NULL {
            return Err(source_error(
                "AppleSMC: no SMC service found on this Mac",
            ));
        }
        let mut port: io_connect_t = IO_OBJECT_NULL;
        // SAFETY: `service` is a valid service object and `port` outlives
        // the call; the service object is released once, after the open.
        let opened = unsafe {
            let opened = IOServiceOpen(service, mach_task_self(), 0, &mut port);
            IOObjectRelease(service);
            opened
        };
        if opened != kIOReturnSuccess {
            return Err(source_error(format!(
                "AppleSMC: cannot open the SMC: {}",
                io_return(opened)
            )));
        }
        let mut connection = Self {
            port,
            keys: Vec::new(),
        };
        connection.keys = connection.keys()?;
        Ok(connection)
    }

    /// Every key `smc::wanted` maps, with its type and size. Keys whose
    /// index or info cannot be read are left out.
    fn keys(&self) -> Result<Vec<Key>, CommandError> {
        let count = self
            .info(KEY_COUNT)
            .and_then(|info| self.read(KEY_COUNT, info))
            .map_err(|e| {
                source_error(format!(
                    "AppleSMC: cannot read the key count: {e}"
                ))
            })?;
        let count: [u8; 4] = count.as_slice().try_into().map_err(|_| {
            source_error(format!(
                "AppleSMC: the key count has {} bytes, not 4",
                count.len()
            ))
        })?;
        let mut keys = Vec::new();
        for index in 0..u32::from_be_bytes(count) {
            let key = match self.key_at(index) {
                Ok(key) => key,
                Err(e) => {
                    tracing::debug!("AppleSMC: key {index}: {e}");
                    continue;
                }
            };
            if !smc::wanted(&key) {
                continue;
            }
            match self.info(key) {
                Ok(info) => keys.push(Key { key, info }),
                Err(e) => tracing::debug!("AppleSMC: {}: {e}", name(key)),
            }
        }
        Ok(keys)
    }

    /// The current value of every cached key; an unreadable one has no bytes.
    fn values(&self) -> Vec<SmcValue> {
        self.keys
            .iter()
            .map(|key| SmcValue {
                key: key.key,
                data_type: key.info.data_type.to_be_bytes(),
                bytes: self.read(key.key, key.info).unwrap_or_else(|e| {
                    tracing::debug!("AppleSMC: {}: {e}", name(key.key));
                    Vec::new()
                }),
            })
            .collect()
    }

    fn info(
        &self,
        key: [u8; 4],
    ) -> Result<KeyInfo, String> {
        let output = self.call(KeyData {
            key: u32::from_be_bytes(key),
            command: READ_KEY_INFO,
            ..KeyData::default()
        })?;
        Ok(output.info)
    }

    fn read(
        &self,
        key: [u8; 4],
        info: KeyInfo,
    ) -> Result<Vec<u8>, String> {
        let output = self.call(KeyData {
            key: u32::from_be_bytes(key),
            info: KeyInfo {
                size: info.size,
                ..KeyInfo::default()
            },
            command: READ_BYTES,
            ..KeyData::default()
        })?;
        let size = usize::try_from(info.size)
            .unwrap_or(usize::MAX)
            .min(output.bytes.len());
        Ok(output.bytes[..size].to_vec())
    }

    fn key_at(
        &self,
        index: u32,
    ) -> Result<[u8; 4], String> {
        let output = self.call(KeyData {
            command: READ_INDEX,
            index,
            ..KeyData::default()
        })?;
        Ok(output.key.to_be_bytes())
    }

    fn call(
        &self,
        input: KeyData,
    ) -> Result<KeyData, String> {
        let mut output = KeyData::default();
        let mut output_size = mem::size_of::<KeyData>();
        // SAFETY: `port` is an open AppleSMC connection; both buffers are
        // `KeyData`, the struct the method takes and fills, and outlive the
        // call.
        let status = unsafe {
            IOConnectCallStructMethod(
                self.port,
                HANDLE_EVENT,
                ptr::from_ref(&input).cast(),
                mem::size_of::<KeyData>(),
                ptr::from_mut(&mut output).cast(),
                &mut output_size,
            )
        };
        if status != kIOReturnSuccess {
            return Err(io_return(status));
        }
        match output.result {
            0 => Ok(output),
            0x84 => Err("no such key".to_owned()),
            code => Err(format!("SMC result code {code:#04x}")),
        }
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: `port` is an open connection, closed only here.
        unsafe {
            IOServiceClose(self.port);
        }
    }
}

fn io_return(code: IOReturn) -> String {
    format!("IOReturn {code:#010x}")
}

fn name(key: [u8; 4]) -> String {
    String::from_utf8_lossy(&key).into_owned()
}
