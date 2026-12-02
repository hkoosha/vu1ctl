//! Drive temperatures from the storage stack (`StorageDeviceTemperatureProperty`):
//! an NVMe drive's composite and sensor temperatures, and what a SATA drive
//! reports. A drive opened without access rights answers any user. Each read
//! opens and closes the drive, so no handle keeps a removable drive from being
//! ejected, and `sample` reads only the drives asked for, so it keeps no other
//! drive awake.
use std::ffi::OsStr;
use std::mem::offset_of;
use std::{
    io,
    ptr,
    slice,
};

use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows_sys::Win32::Storage::FileSystem::{
    BusTypeNvme,
    CreateFileW,
    FILE_SHARE_READ,
    FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    IOCTL_STORAGE_QUERY_PROPERTY,
    PropertyStandardQuery,
    STORAGE_DEVICE_DESCRIPTOR,
    STORAGE_PROPERTY_ID,
    STORAGE_PROPERTY_QUERY,
    STORAGE_TEMPERATURE_DATA_DESCRIPTOR,
    STORAGE_TEMPERATURE_INFO,
    StorageDeviceProperty,
    StorageDeviceTemperatureProperty,
};

use super::process::Handle;
use super::wide;
use crate::sensors::windows::{
    self,
    Channel,
};

/// `\\.\PhysicalDrive<n>` numbers looked at; numbering can have gaps.
const MAX_DRIVES: u32 = 64;
/// Room for a property answer, in 8-byte units: the device descriptor with
/// its strings, or the temperature descriptor with far more than the nine
/// temperatures an NVMe drive can report.
const ANSWER: usize = 128;

/// `\\.\PhysicalDrive<number>`, opened without access rights.
fn open(number: u32) -> io::Result<Handle> {
    let path = wide(OsStr::new(&format!(r"\\.\PhysicalDrive{number}")));
    // SAFETY: a NUL-terminated path and no security attributes or template.
    Handle::new(unsafe {
        CreateFileW(
            path.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            ptr::null(),
            OPEN_EXISTING,
            0,
            ptr::null_mut(),
        )
    })
}

/// The drive's answer to a standard query of `property`, and its length.
fn query(
    drive: &Handle,
    property: STORAGE_PROPERTY_ID,
) -> io::Result<([u64; ANSWER], usize)> {
    let request = STORAGE_PROPERTY_QUERY {
        PropertyId: property,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut answer = [0u64; ANSWER];
    let mut written = 0u32;
    // SAFETY: the request and the answer buffer live for the call and are as
    // long as given; the handle is synchronous.
    if unsafe {
        DeviceIoControl(
            drive.raw(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            ptr::from_ref(&request).cast(),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            answer.as_mut_ptr().cast(),
            size_of_val(&answer) as u32,
            &mut written,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok((answer, written as usize))
}

/// Whether the drive is NVMe, and its model.
fn describe(drive: &Handle) -> io::Result<(bool, String)> {
    let (answer, written) = query(drive, StorageDeviceProperty)?;
    // SAFETY: any u64 array is readable as its bytes.
    let bytes: &[u8] = unsafe {
        slice::from_raw_parts(answer.as_ptr().cast(), size_of_val(&answer))
    };
    let bytes = &bytes[..written.min(bytes.len())];
    if bytes.len() < size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "short device descriptor",
        ));
    }
    // SAFETY: the answer holds a whole descriptor, checked above.
    let descriptor = unsafe {
        bytes
            .as_ptr()
            .cast::<STORAGE_DEVICE_DESCRIPTOR>()
            .read_unaligned()
    };
    let model = match bytes.get(descriptor.ProductIdOffset as usize..) {
        Some(rest) if descriptor.ProductIdOffset != 0 => {
            let end = rest
                .iter()
                .position(|&byte| byte == 0)
                .unwrap_or(rest.len());
            String::from_utf8_lossy(&rest[..end]).trim().to_owned()
        }
        _ => String::new(),
    };
    Ok((descriptor.BusType == BusTypeNvme, model))
}

/// The drive's temperatures as `(index, °C)`.
fn temperatures(drive: &Handle) -> io::Result<Vec<(u16, i16)>> {
    let (answer, written) = query(drive, StorageDeviceTemperatureProperty)?;
    let base = answer.as_ptr().cast::<u8>();
    let first =
        offset_of!(STORAGE_TEMPERATURE_DATA_DESCRIPTOR, TemperatureInfo);
    let written = written.min(size_of_val(&answer));
    if written < first {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "short temperature descriptor",
        ));
    }
    // SAFETY: the answer is 8-aligned and holds the descriptor's header,
    // checked above; `read_unaligned` reads no further than the buffer.
    let count = unsafe {
        base.cast::<STORAGE_TEMPERATURE_DATA_DESCRIPTOR>()
            .read_unaligned()
            .InfoCount
    };
    let count = usize::from(count)
        .min((written - first) / size_of::<STORAGE_TEMPERATURE_INFO>());
    Ok((0..count)
        .map(|index| {
            // SAFETY: entry `index` lies within the bytes written, as
            // `count` is bounded above.
            let info = unsafe {
                base.add(first + index * size_of::<STORAGE_TEMPERATURE_INFO>())
                    .cast::<STORAGE_TEMPERATURE_INFO>()
                    .read_unaligned()
            };
            (info.Index, info.Temperature)
        })
        .collect())
}

/// A drive, and the indexes of the temperatures it last reported.
#[derive(Debug)]
struct Drive {
    number: u32,
    nvme: bool,
    model: String,
    indexes: Vec<u16>,
}
impl Drive {
    /// A channel per temperature the drive reports now, or, when it cannot
    /// be read, per one it reported before, without a value.
    fn channels(&mut self) -> Vec<Channel> {
        let read = open(self.number).and_then(|drive| temperatures(&drive));
        let temperatures: Vec<(u16, Option<i16>)> = match read {
            Ok(temperatures) => {
                self.indexes =
                    temperatures.iter().map(|&(index, _)| index).collect();
                temperatures
                    .into_iter()
                    .map(|(index, celsius)| (index, Some(celsius)))
                    .collect()
            }
            Err(_) => self.indexes.iter().map(|&index| (index, None)).collect(),
        };
        temperatures
            .into_iter()
            .map(|(index, celsius)| {
                Channel::drive_temperature(
                    self.number,
                    self.nvme,
                    &self.model,
                    index,
                    celsius,
                )
            })
            .collect()
    }
}

/// Every drive that opens and describes itself; describing needs no access
/// to the medium.
fn drives() -> Vec<Drive> {
    let mut drives = Vec::new();
    for number in 0..MAX_DRIVES {
        let drive = match open(number) {
            Ok(drive) => drive,
            Err(error)
                if error.raw_os_error()
                    == Some(ERROR_FILE_NOT_FOUND as i32) =>
            {
                continue;
            }
            Err(error) => {
                tracing::debug!("PhysicalDrive{number}: {error}");
                continue;
            }
        };
        if let Ok((nvme, model)) = describe(&drive) {
            drives.push(Drive {
                number,
                nvme,
                model,
                indexes: Vec::new(),
            });
        }
    }
    drives
}

/// The drives, found on first use and again on every `list`. Drives without
/// temperatures (virtual disks, most USB bridges) give no channels.
#[derive(Debug, Default)]
pub(super) struct Drives {
    drives: Option<Vec<Drive>>,
}
impl Drives {
    /// The channels of the drives `wanted` accepts, reading only those;
    /// `refresh` looks for drives again.
    pub(super) fn channels(
        &mut self,
        wanted: &dyn Fn(&str) -> bool,
        refresh: bool,
    ) -> Vec<Channel> {
        if refresh || self.drives.is_none() {
            self.drives = Some(drives());
        }
        self.drives
            .iter_mut()
            .flatten()
            .filter(|drive| {
                wanted(&windows::drive_chip(drive.number, drive.nvme))
            })
            .flat_map(Drive::channels)
            .collect()
    }
}
