//! CPU temperature and package power through PawnIO (<https://pawnio.eu>), the
//! signed driver LibreHardwareMonitor reads them with. Its device takes a
//! signed Pawn module per handle and runs the module's functions on request;
//! vu1ctl talks to it only through its device I/O controls, as PawnIO's
//! license exception allows. It ships no part of PawnIO: the official signed
//! build of the module it loads (IntelMSR or AMDFamily17 from PawnIO.Modules,
//! LGPL-2.1-or-later) is downloaded in process from the pinned release (or
//! the one `install --pawnio-modules-version` picks), checked against its
//! SHA-256 (unless `install --insecure` took it unchecked) and kept in
//! `%ProgramFiles%\vu1\pawnio`, where only administrators may write; a kept
//! module is used as it is, and the driver loads only modules its author
//! signed.
//!
//! Intel CPUs with a package thermal sensor (Sandy Bridge on) give each
//! package's temperature and RAPL power; AMD families 17h to 1Ah (Zen 1 to 5)
//! give Tctl (Tdie too where it differs) of the first package and each
//! package's RAPL power. Only SYSTEM and elevated administrators may open the
//! device: other processes list the readings without values.
//!
//! `vu1ctl install --with-pawnio` installs the driver with its official setup,
//! downloaded the same way.
use std::ffi::OsStr;
use std::mem::offset_of;
use std::path::{
    Path,
    PathBuf,
};
use std::process::Command;
use std::time::{
    Duration,
    Instant,
};
use std::{
    fs,
    io,
    ptr,
    thread,
};

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED,
    ERROR_FILE_NOT_FOUND,
    ERROR_PATH_NOT_FOUND,
    GENERIC_READ,
    GENERIC_WRITE,
    LocalFree,
    WAIT_ABANDONED,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW,
    SDDL_REVISION_1,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW,
    FILE_SHARE_DELETE,
    FILE_SHARE_READ,
    FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::SystemInformation::{
    GROUP_AFFINITY,
    GetLogicalProcessorInformationEx,
    PROCESSOR_RELATIONSHIP,
    RelationProcessorPackage,
    SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
};
use windows_sys::Win32::System::Threading::{
    CreateMutexW,
    GetCurrentThread,
    ReleaseMutex,
    SetThreadGroupAffinity,
    WaitForSingleObject,
};

use super::process::Handle;
use super::{
    fetch,
    install,
    wide,
};
use crate::install::Release;
use crate::sensors::windows::{
    self,
    Channel,
    Energy,
};

/// The driver's device, as `pawnio_open` names it in the NT namespace.
const DEVICE: &str = r"\\.\GLOBALROOT\Device\PawnIO";
/// `CTL_CODE(41394, 0x821, METHOD_BUFFERED, FILE_ANY_ACCESS)`: loads a
/// module into the handle.
const IOCTL_LOAD_BINARY: u32 = 41394 << 16 | 0x821 << 2;
/// `CTL_CODE(41394, 0x841, METHOD_BUFFERED, FILE_ANY_ACCESS)`: runs one of
/// the module's functions: its NUL-padded name, then its `u64` arguments in;
/// its `u64` results out.
const IOCTL_EXECUTE_FN: u32 = 41394 << 16 | 0x841 << 2;
/// The size of a function name in an execute request.
const FUNCTION_NAME: usize = 32;
/// The PawnIO.Modules release whose signed modules are loaded unless
/// `install --pawnio-modules-version` picks another.
const MODULES_VERSION: &str = "0.2.12";
/// IntelMSR.bin's SHA-256 in that release.
const INTEL_MSR_SHA256: &str =
    "30a5a302283de1e080dfee99e686eca91d7e53e911095cb91a320fb961f1ce12";
/// AMDFamily17.bin's SHA-256 in that release.
const AMD_FAMILY_17_SHA256: &str =
    "dae74615761b78bdf064dfb3e136252ddcc6fc727d88f14738d0e5800d427a91";
/// The PawnIO.Setup release `setup` installs unless `install
/// --pawnio-version` picks another, and its setup's SHA-256.
pub(super) const SETUP_VERSION: &str = "2.2.0";
const SETUP_SHA256: &str =
    "1f519a22e47187f70a1379a48ca604981c4fcf694f4e65b734aaa74a9fba3032";

/// Release `version`'s setup.
fn setup_url(version: &str) -> String {
    format!(
        "https://github.com/namazso/PawnIO.Setup/releases/download/{version}/PawnIO_setup.exe"
    )
}
/// Release `version`'s zip of modules, `release_0_2_12.zip` for `0.2.12`.
fn modules_url(version: &str) -> String {
    format!(
        "https://github.com/namazso/PawnIO.Modules/releases/download/{version}/release_{}.zip",
        version.replace('.', "_")
    )
}

const IA32_TEMPERATURE_TARGET: u32 = 0x1a2;
const IA32_PACKAGE_THERM_STATUS: u32 = 0x1b1;
const MSR_RAPL_POWER_UNIT: u32 = 0x606;
const MSR_PKG_ENERGY_STATUS: u32 = 0x611;
const MSR_PWR_UNIT: u32 = 0xc001_0299;
const MSR_PKG_ENERGY_STAT: u32 = 0xc001_029b;
/// THM_TCON_CUR_TMP in the SMN address space: Tctl.
const THM_TCON_CUR_TMP: u32 = 0x0005_9800;
/// The mutex every PawnIO and WinRing0 client holds around PCI configuration
/// access, which SMN reads go through; open to everyone, as
/// LibreHardwareMonitor creates it.
const PCI_MUTEX: &str = r"Global\Access_PCI";
const PCI_MUTEX_SDDL: &str = "D:(A;;GA;;;WD)";
/// How long an SMN read waits for another program's PCI access.
const PCI_WAIT_MS: u32 = 10;
/// How long a first power reading waits for the energy counters to advance.
const PRIME: Duration = Duration::from_millis(100);
/// How long a device that could not be used is left before trying again.
const RETRY: Duration = Duration::from_secs(30);
/// How long after a failed module download the next one is tried: a
/// download stalls the readings for as long as it takes.
const RETRY_DOWNLOAD: Duration = Duration::from_secs(10 * 60);

/// The CPU, as far as PawnIO's modules read it.
#[derive(Clone, Copy, Debug)]
enum Vendor {
    /// With a package thermal sensor, and so RAPL.
    Intel,
    /// Family 17h to 1Ah.
    Amd {
        /// How far Tctl reads above the die, on the parts where it does.
        tctl_offset: Option<f64>,
        /// Whether it has RAPL energy counters.
        rapl: bool,
    },
}
impl Vendor {
    /// This CPU, when a module reads it.
    #[cfg(target_arch = "x86_64")]
    fn detect() -> Option<Self> {
        use std::arch::x86_64::__cpuid;
        let vendor = __cpuid(0);
        let name: Vec<u8> = [
            vendor.ebx,
            vendor.edx,
            vendor.ecx,
        ]
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
        match &name[..] {
            b"GenuineIntel" => {
                // CPUID.06H:EAX[6]: package thermal management.
                (vendor.eax >= 6 && __cpuid(6).eax & 1 << 6 != 0)
                    .then_some(Self::Intel)
            }
            b"AuthenticAMD" => {
                let signature = __cpuid(1).eax;
                let base = (signature >> 8) & 0xf;
                let family = if base == 0xf {
                    base + ((signature >> 20) & 0xff)
                }
                else {
                    base
                };
                if !(0x17..=0x1a).contains(&family) {
                    return None;
                }
                let extended = __cpuid(0x8000_0000).eax;
                let brand: Vec<u8> = if extended >= 0x8000_0004 {
                    (0x8000_0002..=0x8000_0004)
                        .map(__cpuid)
                        .flat_map(|r| {
                            [
                                r.eax,
                                r.ebx,
                                r.ecx,
                                r.edx,
                            ]
                        })
                        .flat_map(u32::to_le_bytes)
                        .take_while(|&byte| byte != 0)
                        .collect()
                }
                else {
                    Vec::new()
                };
                // CPUID.80000007H:EDX[14]: RAPL.
                let rapl = extended >= 0x8000_0007
                    && __cpuid(0x8000_0007).edx & 1 << 14 != 0;
                Some(Self::Amd {
                    tctl_offset: windows::tctl_offset(
                        family,
                        String::from_utf8_lossy(&brand).trim(),
                    ),
                    rapl,
                })
            }
            _ => None,
        }
    }
    /// PawnIO's modules are x86-64 only.
    #[cfg(not(target_arch = "x86_64"))]
    fn detect() -> Option<Self> {
        None
    }
    /// The module that reads this CPU, and its SHA-256.
    fn module(self) -> (&'static str, &'static str) {
        match self {
            Self::Intel => ("IntelMSR.bin", INTEL_MSR_SHA256),
            Self::Amd { .. } => ("AMDFamily17.bin", AMD_FAMILY_17_SHA256),
        }
    }
    fn rapl(self) -> bool {
        match self {
            Self::Intel => true,
            Self::Amd { rapl, .. } => rapl,
        }
    }
    /// The power unit and package energy counter MSRs.
    fn energy_msrs(self) -> (u32, u32) {
        match self {
            Self::Intel => (MSR_RAPL_POWER_UNIT, MSR_PKG_ENERGY_STATUS),
            Self::Amd { .. } => (MSR_PWR_UNIT, MSR_PKG_ENERGY_STAT),
        }
    }
}

/// Opens the PawnIO device.
fn open_device() -> io::Result<Handle> {
    let path = wide(OsStr::new(DEVICE));
    // SAFETY: a NUL-terminated path and no security attributes or template.
    Handle::new(unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null(),
            OPEN_EXISTING,
            0,
            ptr::null_mut(),
        )
    })
}

/// Whether the PawnIO driver runs, whether or not this process may use it.
pub(super) fn installed() -> bool {
    match open_device() {
        Ok(_) => true,
        Err(error) => error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32),
    }
}

/// Whether `setup` can install PawnIO here: its modules run on x86-64 only.
pub(super) fn setup_available() -> bool {
    cfg!(target_arch = "x86_64")
}

/// Installs PawnIO without asking or showing anything: downloads the setup
/// of `release` (the pinned one when None) into `directory`, which only
/// administrators may write, checks it (see `fetch::checked`), runs it and
/// deletes it.
pub(super) fn setup(
    directory: &Path,
    release: Option<&Release>,
    insecure: bool,
) -> Result<(), String> {
    let (version, sha256) = match release {
        Some(release) => (release.version.as_str(), release.sha256.as_deref()),
        None => (SETUP_VERSION, Some(SETUP_SHA256)),
    };
    let program = fetch::checked(
        fetch::download(&setup_url(version))?,
        sha256,
        "PawnIO_setup.exe",
        insecure,
    )?;
    let path = directory.join("PawnIO_setup.exe");
    fetch::store(&path, &program)?;
    let status = Command::new(&path)
        .args([
            "-install",
            "-silent",
        ])
        .status();
    let _ = fs::remove_file(&path);
    match status {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!(
            "PawnIO {version} setup failed ({status}); install it from https://pawnio.eu to see why"
        )),
        Err(e) => Err(format!("cannot run PawnIO setup: {e}")),
    }
}

/// Where the downloaded module is kept.
pub(super) fn module_dir() -> Result<PathBuf, String> {
    install::bin_dir()
        .map(|directory| directory.join("pawnio"))
        .map_err(|error| error.message)
}

/// Module `name` of release `version`, downloaded, checked (see
/// `fetch::checked`) and kept.
fn download_module(
    path: &Path,
    name: &str,
    version: &str,
    sha256: Option<&str>,
    insecure: bool,
) -> Result<Vec<u8>, String> {
    let archive = fetch::download(&modules_url(version))?;
    let blob = crate::zip::extract(&archive, name)?;
    let blob = fetch::checked(blob, sha256, name, insecure)?;
    fetch::store(path, &blob)?;
    Ok(blob)
}

/// Module `name`: the kept copy, whichever release `install` took it from,
/// else the pinned release's, downloaded, checked and kept.
fn module(
    name: &str,
    sha256: &str,
) -> Result<Vec<u8>, String> {
    let path = module_dir()?.join(name);
    if let Ok(kept) = fs::read(&path) {
        return Ok(kept);
    }
    download_module(&path, name, MODULES_VERSION, Some(sha256), false)
}

/// Keeps this CPU's module of `release` (the pinned one when None) unless the
/// kept one already has the expected SHA-256, so the service needs no
/// network to start; nothing for a CPU no module reads.
pub(super) fn prefetch(
    release: Option<&Release>,
    insecure: bool,
) -> Result<(), String> {
    let Some(vendor) = Vendor::detect()
    else {
        return Ok(());
    };
    let (name, pinned) = vendor.module();
    let (version, sha256) = match release {
        Some(release) => (release.version.as_str(), release.sha256.as_deref()),
        None => (MODULES_VERSION, Some(pinned)),
    };
    let path = module_dir()?.join(name);
    if let (Ok(kept), Some(sha256)) = (fs::read(&path), sha256)
        && fetch::sha256(&kept)? == sha256
    {
        return Ok(());
    }
    download_module(&path, name, version, sha256, insecure).map(drop)
}

/// Sends `code` with `input` and returns how many bytes of `output` the
/// driver wrote.
fn control(
    device: &Handle,
    code: u32,
    input: &[u8],
    output: &mut [u8],
) -> io::Result<usize> {
    let mut written = 0u32;
    // SAFETY: both buffers live for the call and are as long as given; the
    // handle is synchronous.
    let done = unsafe {
        DeviceIoControl(
            device.raw(),
            code,
            input.as_ptr().cast(),
            u32::try_from(input.len()).map_err(io::Error::other)?,
            output.as_mut_ptr().cast(),
            u32::try_from(output.len()).map_err(io::Error::other)?,
            &mut written,
            ptr::null_mut(),
        )
    };
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(written as usize)
}

/// A device handle with a module loaded.
#[derive(Debug)]
struct Module(Handle);
impl Module {
    /// Loads `blob` into `device`.
    fn load(
        device: Handle,
        blob: &[u8],
    ) -> io::Result<Self> {
        control(&device, IOCTL_LOAD_BINARY, blob, &mut [])?;
        Ok(Self(device))
    }
    /// Runs `function` on one argument with one result.
    fn call(
        &self,
        function: &str,
        argument: u64,
    ) -> io::Result<u64> {
        let mut request = [0u8; FUNCTION_NAME + 8];
        request[..function.len()].copy_from_slice(function.as_bytes());
        request[FUNCTION_NAME..].copy_from_slice(&argument.to_le_bytes());
        let mut result = [0u8; 8];
        match control(&self.0, IOCTL_EXECUTE_FN, &request, &mut result)? {
            8 => Ok(u64::from_le_bytes(result)),
            written => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{function} returned {written} bytes"),
            )),
        }
    }
    /// The MSR on the processor this thread runs on.
    fn msr(
        &self,
        msr: u32,
    ) -> io::Result<u64> {
        self.call("ioctl_read_msr", msr.into())
    }
    /// An SMN register; the PCI mutex must be held.
    fn smn(
        &self,
        address: u32,
    ) -> io::Result<u32> {
        self.call("ioctl_read_smn", address.into())
            .map(|value| value as u32)
    }
}

/// The PCI access mutex, created open to everyone when no other program has
/// created it.
fn pci_mutex() -> io::Result<Handle> {
    let sddl = wide(OsStr::new(PCI_MUTEX_SDDL));
    let mut descriptor = ptr::null_mut();
    // SAFETY: a NUL-terminated SDDL string and an out pointer; the
    // descriptor is freed below.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let name = wide(OsStr::new(PCI_MUTEX));
    // SAFETY: valid attributes and a NUL-terminated name; an existing
    // mutex is opened instead.
    let mutex = unsafe { CreateMutexW(&attributes, 0, name.as_ptr()) };
    let mutex = Handle::new(mutex);
    // SAFETY: allocated by the conversion above, freed once.
    unsafe { LocalFree(descriptor) };
    mutex
}

/// `read`'s result while holding `mutex`, or None when another program holds
/// it longer than `PCI_WAIT_MS`.
fn holding<T>(
    mutex: &Handle,
    read: impl FnOnce() -> T,
) -> Option<T> {
    // SAFETY: an open mutex handle.
    match unsafe { WaitForSingleObject(mutex.raw(), PCI_WAIT_MS) } {
        WAIT_OBJECT_0 | WAIT_ABANDONED => {
            let result = read();
            // SAFETY: this thread owns the mutex.
            unsafe { ReleaseMutex(mutex.raw()) };
            Some(result)
        }
        _ => None,
    }
}

/// The first logical processor of each package, as a group affinity.
fn packages() -> io::Result<Vec<(u16, usize)>> {
    let mut length = 0u32;
    // SAFETY: a size query.
    unsafe {
        GetLogicalProcessorInformationEx(
            RelationProcessorPackage,
            ptr::null_mut(),
            &mut length,
        )
    };
    // Room for a whole entry past the end, so every entry can be read as one.
    let entry_size = size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>();
    let mut buffer = vec![0u64; (length as usize + entry_size).div_ceil(8)];
    // SAFETY: `buffer` holds at least `length` bytes.
    if unsafe {
        GetLogicalProcessorInformationEx(
            RelationProcessorPackage,
            buffer.as_mut_ptr().cast(),
            &mut length,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let base = buffer.as_ptr().cast::<u8>();
    let mut packages = Vec::new();
    let mut offset = 0;
    while offset < length as usize {
        // SAFETY: an entry starts at `offset`, within the `length` bytes
        // written, and the buffer extends a whole entry past them.
        let entry = unsafe {
            base.add(offset)
                .cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>()
                .read_unaligned()
        };
        if entry.Size == 0 {
            break;
        }
        if entry.Relationship == RelationProcessorPackage {
            // SAFETY: a package entry holds a PROCESSOR_RELATIONSHIP.
            let count =
                usize::from(unsafe { entry.Anonymous.Processor }.GroupCount);
            let masks = offset
                + offset_of!(
                    SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
                    Anonymous
                )
                + offset_of!(PROCESSOR_RELATIONSHIP, GroupMask);
            let end = masks + count * size_of::<GROUP_AFFINITY>();
            if end > offset + entry.Size as usize {
                break;
            }
            let first = (0..count)
                .map(|index| {
                    // SAFETY: the masks lie within the entry, checked above.
                    unsafe {
                        base.add(masks + index * size_of::<GROUP_AFFINITY>())
                            .cast::<GROUP_AFFINITY>()
                            .read_unaligned()
                    }
                })
                .find(|mask| mask.Mask != 0);
            if let Some(mask) = first {
                packages.push((mask.Group, 1 << mask.Mask.trailing_zeros()));
            }
        }
        offset += entry.Size as usize;
    }
    Ok(packages)
}

/// This thread pinned to one processor until dropped.
struct Pinned(GROUP_AFFINITY);
impl Pinned {
    fn to((group, mask): (u16, usize)) -> io::Result<Self> {
        let affinity = GROUP_AFFINITY {
            Mask: mask,
            Group: group,
            Reserved: [0; 3],
        };
        let mut previous = GROUP_AFFINITY {
            Mask: 0,
            Group: 0,
            Reserved: [0; 3],
        };
        // SAFETY: this thread's pseudo handle, a valid affinity and an out
        // pointer.
        if unsafe {
            SetThreadGroupAffinity(GetCurrentThread(), &affinity, &mut previous)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(previous))
    }
}
impl Drop for Pinned {
    fn drop(&mut self) {
        // SAFETY: this thread's pseudo handle and the affinity it had.
        unsafe {
            SetThreadGroupAffinity(GetCurrentThread(), &self.0, ptr::null_mut())
        };
    }
}

/// Why the module did not load.
enum Failure {
    /// The device did not open.
    Open(io::Error),
    /// The module could not be had.
    Fetch(String),
    /// The driver refused the module.
    Load(io::Error),
}

/// Whether PawnIO can be used.
#[derive(Debug)]
enum State {
    Ready {
        module: Module,
        /// The PCI mutex, for AMD's SMN reads; None when it cannot be had,
        /// and then neither can Tctl.
        pci: Option<Handle>,
    },
    /// The driver is not installed: no readings.
    Missing { retry: Instant },
    /// The driver runs, but this process may not use it or the module does
    /// not load: readings without values.
    Unusable { retry: Instant },
}
impl State {
    /// When to try again to load the module.
    fn retry(&self) -> Option<Instant> {
        match self {
            Self::Ready { .. } => None,
            Self::Missing { retry } | Self::Unusable { retry } => Some(*retry),
        }
    }
}

/// CPU temperature and package power through PawnIO.
#[derive(Debug)]
pub(super) struct Cpu {
    vendor: Vendor,
    /// The first logical processor of each package, as `(group, mask)`.
    packages: Vec<(u16, usize)>,
    state: Option<State>,
    /// Why the device could not be used, when last logged.
    logged: Option<String>,
    energy: Vec<Energy>,
    /// Joules per count, once read.
    energy_unit: Option<f64>,
}
impl Cpu {
    /// This machine's CPUs, when a PawnIO module reads them.
    pub(super) fn new() -> Option<Self> {
        let vendor = Vendor::detect()?;
        let packages = match packages() {
            Ok(packages) if !packages.is_empty() => packages,
            Ok(_) => return None,
            Err(error) => {
                tracing::warn!("cannot list the CPU packages: {error}");
                return None;
            }
        };
        Some(Self {
            vendor,
            energy: vec![Energy::default(); packages.len()],
            packages,
            state: None,
            logged: None,
            energy_unit: None,
        })
    }
    /// Opens the device and loads the module unless that is done or not due
    /// again yet.
    fn connect(&mut self) {
        let now = Instant::now();
        if self
            .state
            .as_ref()
            .is_some_and(|state| state.retry().is_none_or(|at| now < at))
        {
            return;
        }
        let retry = now + RETRY;
        let (name, sha256) = self.vendor.module();
        let loaded = open_device().map_err(Failure::Open).and_then(|device| {
            let blob = module(name, sha256).map_err(Failure::Fetch)?;
            Module::load(device, &blob).map_err(Failure::Load)
        });
        let (state, problem) = match loaded {
            Ok(module) => {
                let pci = match self.vendor {
                    Vendor::Amd { .. } => pci_mutex()
                        .inspect_err(|error| {
                            tracing::warn!(
                                "cannot open the {PCI_MUTEX} mutex, so no Tctl: {error}"
                            );
                        })
                        .ok(),
                    Vendor::Intel => None,
                };
                (State::Ready { module, pci }, None)
            }
            Err(Failure::Open(error)) => match error.raw_os_error().map(|code| code as u32) {
                Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) => (
                    State::Missing { retry },
                    Some("CPU temperature and power need PawnIO, which is not installed: `vu1ctl install --with-pawnio` installs it, or see https://pawnio.eu".to_owned()),
                ),
                Some(ERROR_ACCESS_DENIED) => (
                    State::Unusable { retry },
                    Some("CPU temperature and power are unavailable: PawnIO opens only for administrators, so run vu1ctl elevated or `vu1ctl install` again, which runs the service as LocalSystem when PawnIO is installed".to_owned()),
                ),
                _ => (
                    State::Unusable { retry },
                    Some(format!(
                        "CPU temperature and power are unavailable: cannot open PawnIO: {error}"
                    )),
                ),
            },
            Err(Failure::Fetch(error)) => (
                State::Unusable {
                    retry: now + RETRY_DOWNLOAD,
                },
                Some(format!(
                    "CPU temperature and power are unavailable: cannot get PawnIO's {name} module: {error}"
                )),
            ),
            Err(Failure::Load(error)) => (
                State::Unusable { retry },
                Some(format!(
                    "CPU temperature and power are unavailable: PawnIO did not load its {name} module ({error}); update PawnIO from https://pawnio.eu"
                )),
            ),
        };
        if problem != self.logged {
            match (&state, &problem) {
                (_, None) => {
                    tracing::info!("reading CPU sensors through PawnIO")
                }
                (State::Missing { .. }, Some(problem)) => {
                    tracing::info!("{problem}");
                }
                (_, Some(problem)) => tracing::warn!("{problem}"),
            }
            self.logged = problem;
        }
        self.state = Some(state);
    }
    /// The channels of the chips `wanted` accepts, read when PawnIO can be
    /// used; none when it is not installed.
    pub(super) fn channels(
        &mut self,
        wanted: &dyn Fn(&str) -> bool,
    ) -> Vec<Channel> {
        self.connect();
        // Out of `self` while it is read, so reading may update the rest.
        let state = self.state.take();
        let channels = match &state {
            Some(State::Ready { module, pci }) => {
                self.read(Some(module), pci.as_ref(), wanted)
            }
            Some(State::Unusable { .. }) => self.read(None, None, wanted),
            Some(State::Missing { .. }) | None => Vec::new(),
        };
        self.state = state;
        channels
    }
    /// The channels of the chips `wanted` accepts, with values when `module`
    /// is given.
    fn read(
        &mut self,
        module: Option<&Module>,
        pci: Option<&Handle>,
        wanted: &dyn Fn(&str) -> bool,
    ) -> Vec<Channel> {
        let temperature = match self.vendor {
            Vendor::Intel => false,
            Vendor::Amd { .. } => wanted(&windows::k10temp_chip()),
        };
        let mut channels = Vec::new();
        if temperature {
            let tctl = module.zip(pci).and_then(|(module, pci)| {
                holding(pci, || module.smn(THM_TCON_CUR_TMP))?.ok()
            });
            let tctl = tctl.map(windows::tctl);
            channels.push(Channel::tctl(tctl));
            if let Vendor::Amd {
                tctl_offset: Some(offset),
                ..
            } = self.vendor
            {
                channels.push(Channel::tdie(tctl.map(|tctl| tctl - offset)));
            }
        }
        let wanted_packages: Vec<(usize, bool, bool)> = (0..self
            .packages
            .len())
            .map(|index| {
                let package = index as u32;
                (
                    index,
                    matches!(self.vendor, Vendor::Intel)
                        && wanted(&windows::coretemp_chip(package)),
                    self.vendor.rapl() && wanted(&windows::rapl_chip(package)),
                )
            })
            .filter(|&(_, temperature, power)| temperature || power)
            .collect();
        if let Some(module) = module {
            // A first power reading waits for the counters to advance.
            let now = Instant::now();
            let unprimed: Vec<usize> = wanted_packages
                .iter()
                .filter(|&&(index, _, power)| {
                    power && !self.energy[index].primed(now)
                })
                .map(|&(index, ..)| index)
                .collect();
            for &index in &unprimed {
                self.package(module, index, false, true);
            }
            if !unprimed.is_empty() {
                thread::sleep(PRIME);
            }
        }
        for (index, temperature, power) in wanted_packages {
            let (celsius, watts) = match module {
                Some(module) => self.package(module, index, temperature, power),
                None => (None, None),
            };
            let package = index as u32;
            if temperature {
                channels.push(Channel::coretemp(package, celsius));
            }
            if power {
                channels.push(Channel::package_power(package, watts));
            }
        }
        channels
    }
    /// Package `index`'s temperature (Intel) and power, as asked, read on one
    /// of its processors.
    fn package(
        &mut self,
        module: &Module,
        index: usize,
        temperature: bool,
        power: bool,
    ) -> (Option<f64>, Option<f64>) {
        let pinned = if self.packages.len() > 1 {
            match Pinned::to(self.packages[index]) {
                Ok(pinned) => Some(pinned),
                Err(error) => {
                    tracing::debug!(
                        "cannot run on CPU package {index}: {error}"
                    );
                    self.energy[index].forget();
                    return (None, None);
                }
            }
        }
        else {
            None
        };
        let celsius = temperature
            .then(|| {
                let target = module.msr(IA32_TEMPERATURE_TARGET).ok()?;
                let status = module.msr(IA32_PACKAGE_THERM_STATUS).ok()?;
                Some(windows::coretemp(target, status))
            })
            .flatten();
        let watts = power
            .then(|| {
                let (unit, counter) = self.vendor.energy_msrs();
                let unit = match self.energy_unit {
                    Some(unit) => unit,
                    None => {
                        let unit = windows::energy_unit(module.msr(unit).ok()?);
                        *self.energy_unit.insert(unit)
                    }
                };
                match module.msr(counter) {
                    Ok(count) => self.energy[index].power(
                        count as u32,
                        Instant::now(),
                        unit,
                    ),
                    Err(_) => {
                        self.energy[index].forget();
                        None
                    }
                }
            })
            .flatten();
        drop(pinned);
        (celsius, watts)
    }
}
