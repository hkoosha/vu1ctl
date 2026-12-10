//! `vu1ctl install`/`uninstall`/`service` on Windows: copies this executable
//! to `%ProgramFiles%\vu1`, puts that directory on the machine `PATH`, and
//! registers the SCM service `vu1`, which runs `sensors run` directly on the
//! hub's serial port under its virtual account `NT SERVICE\vu1`
//! with access to just its own files, or as LocalSystem when PawnIO is
//! installed, since only SYSTEM and administrators may open its device.
//!
//! It starts delayed-automatically, restarts 5 s after a failed run (not
//! after a clean stop) and holds only `SeChangeNotifyPrivilege` either way.
use std::ffi::{
    OsStr,
    OsString,
    c_void,
};
use std::os::windows::ffi::{
    OsStrExt,
    OsStringExt,
};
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
    env,
    fs,
    io,
    mem,
    ptr,
    slice,
    thread,
};

use serde_json::{
    Value,
    json,
};
use windows_service::service::{
    Service,
    ServiceAccess,
    ServiceAction,
    ServiceActionType,
    ServiceConfig,
    ServiceErrorControl,
    ServiceExitCode,
    ServiceFailureActions,
    ServiceFailureResetPeriod,
    ServiceInfo,
    ServiceStartType,
    ServiceState,
    ServiceType,
};
use windows_service::service_manager::{
    ServiceManager,
    ServiceManagerAccess,
};
use windows_sys::Win32::Foundation::{
    CloseHandle,
    ERROR_FILE_NOT_FOUND,
    ERROR_SERVICE_ALREADY_RUNNING,
    ERROR_SERVICE_DOES_NOT_EXIST,
    ERROR_SERVICE_MARKED_FOR_DELETE,
    ERROR_SERVICE_NOT_ACTIVE,
    HANDLE,
    LocalFree,
};
use windows_sys::Win32::Security::{
    GetTokenInformation,
    TOKEN_ELEVATION,
    TOKEN_QUERY,
    TokenElevation,
};
use windows_sys::Win32::System::Registry::{
    HKEY,
    HKEY_LOCAL_MACHINE,
    KEY_QUERY_VALUE,
    KEY_SET_VALUE,
    REG_EXPAND_SZ,
    RegCloseKey,
    RegOpenKeyExW,
    RegQueryValueExW,
    RegSetValueExW,
};
use windows_sys::Win32::System::Services::{
    ChangeServiceConfig2W,
    SERVICE_CONFIG_REQUIRED_PRIVILEGES_INFO,
    SERVICE_REQUIRED_PRIVILEGES_INFOW,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess,
    OpenProcessToken,
};
use windows_sys::Win32::UI::Shell::CommandLineToArgvW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST,
    SMTO_ABORTIFHUNG,
    SendMessageTimeoutW,
    WM_SETTINGCHANGE,
};

use super::{
    pawnio,
    wide,
};
use crate::control::error::CommandError;
use crate::install::{
    self,
    Options,
    Scope,
};
use crate::serial::os::SerialPorts;

/// The service, and the `--service` name its arguments carry.
pub(super) const SERVICE: &str = "vu1";
/// The registry key of the machine environment.
const ENVIRONMENT: &str =
    r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
/// The only privilege the services keep: traversing the user's profile to
/// reach their files.
const PRIVILEGES: &str = "SeChangeNotifyPrivilege";
/// How long a failed service waits before the SCM restarts it.
const RESTART_DELAY: Duration = Duration::from_secs(5);
/// After a day without failures the restart count starts over.
const FAILURE_RESET: Duration = Duration::from_secs(24 * 60 * 60);
/// How long `install` watches a started service for an early failure.
const START_WATCH: Duration = Duration::from_secs(3);
/// How long a running service may take to stop before an update.
const STOP_WAIT: Duration = Duration::from_secs(60);

/// Where everything goes.
struct Layout {
    binary: PathBuf,
    sensors: PathBuf,
    logs: PathBuf,
}

fn folder(variable: &str) -> Result<PathBuf, CommandError> {
    env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| {
            CommandError::new(
                "configuration",
                format!("%{variable}% is not set to an absolute path"),
            )
        })
}

/// `%ProgramFiles%\vu1`, which only administrators may write.
pub(super) fn bin_dir() -> Result<PathBuf, CommandError> {
    Ok(folder("ProgramFiles")?.join("vu1"))
}

fn layout(scope: Scope) -> Result<Layout, CommandError> {
    let binary = bin_dir()?.join("vu1ctl.exe");
    Ok(match scope {
        // The CLI defaults, so `vu1ctl` acts on the file the service uses.
        Scope::User => {
            let state = crate::control::config::default_state_dir()?;
            Layout {
                binary,
                sensors: crate::control::config::default_config_dir()?
                    .join("vu1.toml"),
                logs: state.parent().unwrap_or(&state).join("logs"),
            }
        }
        Scope::Machine => {
            let root = folder("ProgramData")?.join("vu1");
            Layout {
                binary,
                sensors: root.join("vu1.toml"),
                logs: root.join("logs"),
            }
        }
    })
}

/// The global arguments with which the service reaches the hub directly:
/// `--target PORT` for `--serial-port`, else `--auto-serial`, which finds
/// the single attached hub again at every start.
fn hub_args(options: &Options) -> Result<Vec<OsString>, CommandError> {
    let Some(text) = &options.serial_port
    else {
        return Ok(vec!["--auto-serial".into()]);
    };
    let serial = crate::serial::os::host();
    let port = serial.parse_name(text).ok_or_else(|| {
        CommandError::validation(format!(
            "--serial-port must be {}",
            serial.name_hint()
        ))
    })?;
    Ok(vec![
        "--target".into(),
        port.as_str().into(),
    ])
}

fn failed(
    action: impl std::fmt::Display,
    error: impl std::fmt::Display,
) -> CommandError {
    CommandError::new("service", format!("{action}: {error}"))
}

fn os_code(error: &windows_service::Error) -> Option<u32> {
    match error {
        windows_service::Error::Winapi(error) => {
            error.raw_os_error().map(|code| code as u32)
        }
        _ => None,
    }
}

/// Whether this process runs elevated (UAC "Run as administrator").
fn elevated() -> bool {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: the pseudo handle of this process and an out pointer.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
        == 0
    {
        return false;
    }
    let mut elevation = TOKEN_ELEVATION::default();
    let mut length = 0;
    // SAFETY: `elevation` is the TOKEN_ELEVATION this class returns.
    let queried = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            (&raw mut elevation).cast(),
            mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut length,
        )
    };
    // SAFETY: opened above, closed once.
    unsafe { CloseHandle(token) };
    queried != 0 && elevation.TokenIsElevated != 0
}

fn require_elevation(command: &str) -> Result<(), CommandError> {
    if elevated() {
        return Ok(());
    }
    Err(CommandError::new(
        "permission",
        format!(
            "{command} changes system services: run it from a terminal opened with \"Run as administrator\""
        ),
    ))
}

fn manager() -> Result<ServiceManager, CommandError> {
    ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )
    .map_err(|e| failed("cannot open the service control manager", e))
}

const ACCESS: ServiceAccess = ServiceAccess::QUERY_STATUS
    .union(ServiceAccess::START)
    .union(ServiceAccess::STOP)
    .union(ServiceAccess::QUERY_CONFIG)
    .union(ServiceAccess::CHANGE_CONFIG)
    .union(ServiceAccess::DELETE);

/// Service `name` opened for `access`, or `None` when it is not installed.
fn open(
    manager: &ServiceManager,
    name: &str,
    access: ServiceAccess,
) -> Result<Option<Service>, CommandError> {
    match manager.open_service(name, access) {
        Ok(service) => Ok(Some(service)),
        Err(e) if os_code(&e) == Some(ERROR_SERVICE_DOES_NOT_EXIST) => Ok(None),
        Err(e) => Err(failed(format!("cannot open service {name}"), e)),
    }
}

/// The installed service, opened for `access`.
fn installed(
    manager: &ServiceManager,
    access: ServiceAccess,
) -> Result<Service, CommandError> {
    open(manager, SERVICE, access)?.ok_or_else(|| {
        CommandError::new(
            "service",
            format!(
                "service {SERVICE} is not installed: run `vu1ctl install` first"
            ),
        )
    })
}

/// Polls `service` until `done` accepts its state or `timeout` passes;
/// returns the last state and exit code.
fn watch(
    service: &Service,
    timeout: Duration,
    done: impl Fn(ServiceState) -> bool,
) -> Result<(ServiceState, ServiceExitCode), CommandError> {
    let deadline = Instant::now() + timeout;
    loop {
        let status = service
            .query_status()
            .map_err(|e| failed("cannot query a service", e))?;
        if done(status.current_state) || Instant::now() >= deadline {
            return Ok((status.current_state, status.exit_code));
        }
        thread::sleep(Duration::from_millis(200));
    }
}

/// Stops `service` and waits until it has stopped.
fn stop(
    service: &Service,
    name: &str,
) -> Result<(), CommandError> {
    match service.stop() {
        Ok(_) => {}
        Err(e) if os_code(&e) == Some(ERROR_SERVICE_NOT_ACTIVE) => {
            return Ok(());
        }
        Err(e) => return Err(failed(format!("cannot stop service {name}"), e)),
    }
    let (state, _) =
        watch(service, STOP_WAIT, |state| state == ServiceState::Stopped)?;
    if state != ServiceState::Stopped {
        return Err(CommandError::new(
            "service",
            format!(
                "service {name} did not stop within {} s",
                STOP_WAIT.as_secs()
            ),
        ));
    }
    Ok(())
}

/// The service definition `install` registers.
struct Definition {
    name: &'static str,
    display_name: &'static str,
    description: &'static str,
    arguments: Vec<OsString>,
    /// Runs as LocalSystem, which may open PawnIO's device, rather than as
    /// its virtual account.
    system: bool,
}
impl Definition {
    fn account(&self) -> String {
        if self.system {
            "LocalSystem".to_owned()
        }
        else {
            format!(r"NT SERVICE\{}", self.name)
        }
    }
}

/// Creates or updates service `definition` to run `binary`.
fn register(
    manager: &ServiceManager,
    existing: Option<Service>,
    definition: &Definition,
    binary: &Path,
) -> Result<Service, CommandError> {
    let name = definition.name;
    let info = ServiceInfo {
        name: name.into(),
        display_name: definition.display_name.into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: binary.to_path_buf(),
        launch_arguments: definition.arguments.clone(),
        dependencies: Vec::new(),
        account_name: Some(definition.account().into()),
        // A virtual account takes none, LocalSystem an empty one.
        account_password: definition.system.then(OsString::new),
    };
    let service = match existing {
        Some(service) => {
            service
                .change_config(&info)
                .map_err(|e| failed(format!("cannot update service {name}"), e))?;
            service
        }
        None => manager.create_service(&info, ACCESS).map_err(|e| {
            if os_code(&e) == Some(ERROR_SERVICE_MARKED_FOR_DELETE) {
                CommandError::new(
                    "service",
                    format!(
                        "service {name} is still being deleted: close the Services console and Event Viewer, then run install again"
                    ),
                )
            }
            else {
                failed(format!("cannot create service {name}"), e)
            }
        })?,
    };
    let configure = |what: &str, result: windows_service::Result<()>| {
        result
            .map_err(|e| failed(format!("cannot set the {what} of {name}"), e))
    };
    configure(
        "description",
        service.set_description(definition.description),
    )?;
    configure("delayed start", service.set_delayed_auto_start(true))?;
    configure(
        "failure actions",
        service.update_failure_actions(ServiceFailureActions {
            reset_period: ServiceFailureResetPeriod::After(FAILURE_RESET),
            reboot_msg: None,
            command: None,
            actions: Some(vec![
                ServiceAction {
                    action_type: ServiceActionType::Restart,
                    delay: RESTART_DELAY,
                };
                3
            ]),
        }),
    )?;
    // A nonzero exit code counts as a failure, not only a crash.
    configure(
        "failure flag",
        service.set_failure_actions_on_non_crash_failures(true),
    )?;
    configure("required privileges", required_privileges(&service))?;
    Ok(service)
}

/// Strips every privilege but `PRIVILEGES` from the service's token.
fn required_privileges(service: &Service) -> windows_service::Result<()> {
    // A double-NUL-terminated list of one name.
    let mut names: Vec<u16> = OsStr::new(PRIVILEGES)
        .encode_wide()
        .chain([
            0,
            0,
        ])
        .collect();
    let info = SERVICE_REQUIRED_PRIVILEGES_INFOW {
        pmszRequiredPrivileges: names.as_mut_ptr(),
    };
    // SAFETY: an open service handle and the info structure of this level,
    // whose list outlives the call.
    if unsafe {
        ChangeServiceConfig2W(
            service.raw_handle(),
            SERVICE_CONFIG_REQUIRED_PRIVILEGES_INFO,
            (&raw const info).cast::<c_void>(),
        )
    } == 0
    {
        return Err(windows_service::Error::Winapi(io::Error::last_os_error()));
    }
    Ok(())
}

/// Grants `account` the icacls `rights` on `path`.
fn grant(
    path: &Path,
    account: &str,
    rights: &str,
) -> Result<(), CommandError> {
    let icacls = folder("SystemRoot")?.join(r"System32\icacls.exe");
    let output = Command::new(icacls)
        .arg(path)
        .arg("/grant")
        .arg(format!("{account}:{rights}"))
        .output()
        .map_err(|e| failed("cannot run icacls", e))?;
    if !output.status.success() {
        return Err(failed(
            format!("cannot grant {account} access to {}", path.display()),
            String::from_utf8_lossy(&output.stdout).trim(),
        ));
    }
    Ok(())
}

/// Read access to `file` and to the files that later replace it in its
/// directory (inherit-only), since the CLI rewrites it atomically.
fn grant_read(
    file: &Path,
    account: &str,
) -> Result<(), CommandError> {
    if let Some(directory) = file.parent() {
        grant(directory, account, "(OI)(IO)R")?;
    }
    grant(file, account, "R")
}

fn create_dir(path: &Path) -> Result<(), CommandError> {
    fs::create_dir_all(path).map_err(|e| {
        CommandError::new("storage", format!("{}: {e}", path.display()))
    })
}

/// Copies this executable to `binary` unless it already runs from there.
fn copy_self(binary: &Path) -> Result<bool, CommandError> {
    let current = env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|e| failed("cannot locate this executable", e))?;
    if fs::canonicalize(binary).is_ok_and(|target| target == current) {
        return Ok(false);
    }
    if let Some(directory) = binary.parent() {
        create_dir(directory)?;
    }
    fs::copy(&current, binary).map_err(|e| {
        failed(format!("cannot copy vu1ctl to {}", binary.display()), e)
    })?;
    Ok(true)
}

/// An open `HKLM\…\Environment` key, closed on drop.
struct EnvironmentKey(HKEY);
impl EnvironmentKey {
    fn open() -> Result<Self, CommandError> {
        let name = wide(OsStr::new(ENVIRONMENT));
        let mut key: HKEY = ptr::null_mut();
        // SAFETY: a predefined root key, a NUL-terminated subkey name and an
        // out pointer.
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                name.as_ptr(),
                0,
                KEY_QUERY_VALUE | KEY_SET_VALUE,
                &mut key,
            )
        };
        if status != 0 {
            return Err(failed(
                "cannot open the machine environment",
                io::Error::from_raw_os_error(status as i32),
            ));
        }
        Ok(Self(key))
    }
    /// The unexpanded machine `Path`; empty when unset.
    fn path(&self) -> Result<OsString, CommandError> {
        let name = wide(OsStr::new("Path"));
        let mut bytes = 0;
        // SAFETY: a size query on an open key.
        let status = unsafe {
            RegQueryValueExW(
                self.0,
                name.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut bytes,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(OsString::new());
        }
        let mut units = vec![0_u16; (bytes as usize).div_ceil(2)];
        // SAFETY: `units` holds `bytes` bytes.
        let status = if status == 0 {
            unsafe {
                RegQueryValueExW(
                    self.0,
                    name.as_ptr(),
                    ptr::null(),
                    ptr::null_mut(),
                    units.as_mut_ptr().cast(),
                    &mut bytes,
                )
            }
        }
        else {
            status
        };
        if status != 0 {
            return Err(failed(
                "cannot read the machine Path",
                io::Error::from_raw_os_error(status as i32),
            ));
        }
        units.truncate(bytes as usize / 2);
        while units.last() == Some(&0) {
            units.pop();
        }
        Ok(OsString::from_wide(&units))
    }
    fn set_path(
        &self,
        value: &OsStr,
    ) -> Result<(), CommandError> {
        let name = wide(OsStr::new("Path"));
        let data = wide(value);
        // SAFETY: an open key and a NUL-terminated REG_EXPAND_SZ value.
        let status = unsafe {
            RegSetValueExW(
                self.0,
                name.as_ptr(),
                0,
                REG_EXPAND_SZ,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            )
        };
        if status != 0 {
            return Err(failed(
                "cannot write the machine Path",
                io::Error::from_raw_os_error(status as i32),
            ));
        }
        let environment = wide(OsStr::new("Environment"));
        // Tells Explorer, and terminals it starts later, to reload it.
        // SAFETY: a broadcast with a NUL-terminated string that outlives it.
        unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                0,
                environment.as_ptr() as isize,
                SMTO_ABORTIFHUNG,
                5000,
                ptr::null_mut(),
            )
        };
        Ok(())
    }
}
impl Drop for EnvironmentKey {
    fn drop(&mut self) {
        // SAFETY: opened in `open`, closed once.
        unsafe { RegCloseKey(self.0) };
    }
}

/// The `;`-separated entries of `path` other than `directory`, compared
/// case-insensitively and ignoring a trailing backslash.
fn other_entries(
    path: &OsStr,
    directory: &Path,
) -> (Vec<String>, bool) {
    let normalize = |entry: &str| entry.trim_end_matches('\\').to_lowercase();
    let wanted = normalize(&directory.to_string_lossy());
    let text = path.to_string_lossy();
    let mut found = false;
    let entries = text
        .split(';')
        .filter(|entry| !entry.is_empty())
        .filter(|entry| {
            let ours = normalize(entry) == wanted;
            found |= ours;
            !ours
        })
        .map(str::to_owned)
        .collect();
    (entries, found)
}

/// Appends `directory` to the machine `Path` unless it is there; returns
/// whether it changed.
fn add_to_path(directory: &Path) -> Result<bool, CommandError> {
    let key = EnvironmentKey::open()?;
    let current = key.path()?;
    if other_entries(&current, directory).1 {
        return Ok(false);
    }
    let mut value = current;
    if !value.is_empty() && !value.to_string_lossy().ends_with(';') {
        value.push(";");
    }
    value.push(directory.as_os_str());
    key.set_path(&value)?;
    Ok(true)
}

/// Removes `directory` from the machine `Path`; returns whether it was there.
fn remove_from_path(directory: &Path) -> Result<bool, CommandError> {
    let key = EnvironmentKey::open()?;
    let (entries, found) = other_entries(&key.path()?, directory);
    if found {
        key.set_path(OsStr::new(&entries.join(";")))?;
    }
    Ok(found)
}

fn state_name(state: ServiceState) -> &'static str {
    match state {
        ServiceState::Stopped => "stopped",
        ServiceState::StartPending => "starting",
        ServiceState::StopPending => "stopping",
        ServiceState::Running => "running",
        ServiceState::ContinuePending => "continuing",
        ServiceState::PausePending => "pausing",
        ServiceState::Paused => "paused",
    }
}

/// The words of a service command line, as the started process gets them.
fn split_command_line(line: &OsStr) -> Result<Vec<OsString>, CommandError> {
    // An empty line would split into the path of this process.
    if line.is_empty() {
        return Err(CommandError::new(
            "service",
            format!("service {SERVICE} has an empty command line"),
        ));
    }
    let line = wide(line);
    let mut count = 0;
    // SAFETY: `line` is NUL-terminated; the array returned is freed below.
    let words = unsafe { CommandLineToArgvW(line.as_ptr(), &mut count) };
    if words.is_null() {
        return Err(failed(
            format!("cannot split the command line of service {SERVICE}"),
            io::Error::last_os_error(),
        ));
    }
    let split = (0..usize::try_from(count).unwrap_or(0))
        .map(|index| {
            // SAFETY: the array holds `count` NUL-terminated strings, each
            // readable up to and including its NUL.
            unsafe {
                let word = *words.add(index);
                let mut length = 0;
                while *word.add(length) != 0 {
                    length += 1;
                }
                OsString::from_wide(slice::from_raw_parts(word, length))
            }
        })
        .collect();
    // SAFETY: allocated by CommandLineToArgvW, freed once after its last use.
    unsafe { LocalFree(words.cast()) };
    Ok(split)
}

/// The words of the service's command line, from its configuration.
fn command(config: &ServiceConfig) -> Result<Vec<String>, CommandError> {
    Ok(split_command_line(config.executable_path.as_os_str())?
        .iter()
        .map(|word| word.to_string_lossy().into_owned())
        .collect())
}

/// The `--log-file` of service command line `command`.
fn log_file(command: &[String]) -> Option<&str> {
    command
        .windows(2)
        .find(|pair| pair[0] == "--log-file")
        .map(|pair| pair[1].as_str())
}

/// The service's state, whether it starts with Windows, and its command
/// line with the log it names.
fn describe(service: &Service) -> Result<Value, CommandError> {
    let query = |e| failed(format!("cannot query service {SERVICE}"), e);
    let status = service.query_status().map_err(query)?;
    let config = service.query_config().map_err(query)?;
    let command = command(&config)?;
    let log = log_file(&command).map(str::to_owned);
    Ok(json!({
        "name": SERVICE,
        "state": state_name(status.current_state),
        "enabled": config.start_type == ServiceStartType::AutoStart,
        "command": command,
        "log": log,
    }))
}

/// Changes the service's definition with `edit`, starting from what it is.
fn reconfigure(
    service: &Service,
    edit: impl FnOnce(&mut ServiceInfo),
) -> Result<(), CommandError> {
    let config = service
        .query_config()
        .map_err(|e| failed(format!("cannot query service {SERVICE}"), e))?;
    let mut command =
        split_command_line(config.executable_path.as_os_str())?.into_iter();
    let executable = command.next().map(PathBuf::from).unwrap_or_default();
    let mut info = ServiceInfo {
        name: SERVICE.into(),
        display_name: config.display_name,
        service_type: config.service_type,
        start_type: config.start_type,
        error_control: config.error_control,
        executable_path: executable,
        launch_arguments: command.collect(),
        dependencies: config.dependencies,
        account_name: config.account_name,
        // Unchanged: a virtual account has none.
        account_password: None,
    };
    edit(&mut info);
    service
        .change_config(&info)
        .map_err(|e| failed(format!("cannot update service {SERVICE}"), e))
}

/// Starts `service` and reports how it is doing a moment later.
fn start(service: &Service) -> Result<Value, CommandError> {
    match service.start::<&OsStr>(&[]) {
        Ok(()) => {}
        Err(e) if os_code(&e) == Some(ERROR_SERVICE_ALREADY_RUNNING) => {}
        Err(e) => {
            return Err(failed(format!("cannot start service {SERVICE}"), e));
        }
    }
    // The service reports running once registered; a bad configuration or
    // a missing hub stops it shortly after.
    let started = Instant::now();
    let (state, exit_code) =
        watch(service, START_WATCH, |state| state == ServiceState::Stopped)?;
    let mut report = describe(service)?;
    if state == ServiceState::Stopped {
        let code = match exit_code {
            ServiceExitCode::Win32(code)
            | ServiceExitCode::ServiceSpecific(code) => code,
        };
        report["exit_code"] = json!(code);
        report["hint"] = json!(format!(
            "stopped {:.1} s after starting; see the log, fix the cause, then run `vu1ctl service start`",
            started.elapsed().as_secs_f64()
        ));
    }
    Ok(report)
}

pub(super) fn install(options: &Options) -> Result<Value, CommandError> {
    require_elevation("install")?;
    let layout = layout(options.scope.unwrap_or(Scope::User))?;
    // Everything that can fail without side effects comes first.
    let hub_args = hub_args(options)?;
    if options.pawnio() && !pawnio::setup_available() {
        return Err(CommandError::validation(
            "--with-pawnio and the other PawnIO options: PawnIO's CPU modules \
             run on x86-64 Windows only",
        ));
    }
    let (setup_release, modules_release) = options.pawnio_releases()?;
    if modules_release.is_some() && !options.with_pawnio && !pawnio::installed()
    {
        return Err(CommandError::validation(
            "--pawnio-modules-version picks the module of an installed PawnIO, \
             and none is installed: add --with-pawnio",
        ));
    }
    install::check_sensors_config(&layout.sensors)?;
    let manager = manager()?;
    let existing = open(&manager, SERVICE, ACCESS)?;
    // An update replaces the executable the service runs.
    if let Some(service) = &existing {
        stop(service, SERVICE)?;
    }
    let copied = copy_self(&layout.binary)?;
    // PawnIO's setup refuses to run over an installed PawnIO. It runs from the
    // program directory, which only administrators may write.
    let pawnio_setup = options.with_pawnio && !pawnio::installed();
    if pawnio_setup {
        pawnio::setup(
            layout.binary.parent().unwrap_or(&layout.binary),
            setup_release.as_ref(),
            options.insecure,
        )
        .map_err(|e| CommandError::new("service", e))?;
    }
    let pawnio_running = pawnio::installed();
    // The module now, so the service needs no network when it starts.
    let prefetched = (pawnio_setup || pawnio_running)
        .then(|| pawnio::prefetch(modules_release.as_ref(), options.insecure));
    let mut created = Vec::new();
    if !layout.sensors.try_exists().unwrap_or(false) {
        install::create(&layout.sensors, install::SENSORS_CONFIG)?;
        created.push(layout.sensors.clone());
    }
    create_dir(&layout.logs)?;
    let mut arguments: Vec<OsString> = vec![
        "--service".into(),
        SERVICE.into(),
        "--log-file".into(),
        layout.logs.join("vu1.log").into(),
    ];
    arguments.extend(hub_args);
    arguments.extend([
        "sensors".into(),
        "--config".into(),
        layout.sensors.clone().into(),
        "run".into(),
    ]);
    let definition = Definition {
        name: SERVICE,
        display_name: "VU1 dials",
        description: "Streams sensor readings to VU1 dials directly over the hub's serial port.",
        arguments,
        system: pawnio_setup || pawnio_running,
    };
    let service = register(&manager, existing, &definition, &layout.binary)?;
    let mut notes = Vec::new();
    if pawnio_setup {
        notes.push(format!(
            "Installed PawnIO {}{}",
            setup_release
                .as_ref()
                .map_or(pawnio::SETUP_VERSION, |release| &release.version),
            if pawnio_running {
                "."
            }
            else {
                ", but its driver does not run yet: restart Windows."
            }
        ));
    }
    else if options.with_pawnio {
        notes.push(
            "PawnIO was already installed and is left as it is.".to_owned(),
        );
    }
    if let Some(Err(error)) = prefetched {
        notes.push(format!(
            "Could not download PawnIO's CPU module yet ({error}); the service tries again while it runs."
        ));
    }
    // LocalSystem reaches the user's files anyway; the virtual account
    // exists once its service does.
    if !definition.system {
        grant(&layout.logs, &definition.account(), "(OI)(CI)M")?;
        grant_read(&layout.sensors, &definition.account())?;
    }
    let on_path =
        add_to_path(layout.binary.parent().unwrap_or(&layout.binary))?;
    let services = vec![start(&service)?];
    notes.push(if definition.system {
        "PawnIO is installed, so the service runs as LocalSystem (holding only SeChangeNotifyPrivilege) and the windows source reads CPU temperature and power too. It also runs `--command` inputs as LocalSystem: whatever can write vu1.toml decides them.".to_owned()
    }
    else {
        format!(
            "The service runs as NT SERVICE\\{SERVICE}: the windows source reads GPU, drive and ACPI thermal zone temperatures. For CPU temperature and power, run `vu1ctl install --with-pawnio`, which installs PawnIO (https://pawnio.eu)."
        )
    });
    notes.extend([
        "With `source = \"lhm\"`, run LibreHardwareMonitor with Options > Remote Web Server enabled (port 8085).".to_owned(),
        "Bind dials with `vu1ctl sensors preset` or `vu1ctl sensors bind`; open a new terminal first so vu1ctl is on PATH.".to_owned(),
        "The service holds the hub's port while it runs: `vu1ctl service stop` before other commands that reach the hub, `vu1ctl service start` after.".to_owned(),
    ]);
    Ok(json!({
        "binary": layout.binary,
        "binary_updated": copied,
        "added_to_path": on_path,
        "sensors_config": layout.sensors,
        "log_dir": layout.logs,
        "created": created,
        "account": definition.account(),
        "pawnio_installed": pawnio_setup,
        "services": services,
        "notes": notes,
    }))
}

pub(super) fn uninstall() -> Result<Value, CommandError> {
    require_elevation("uninstall")?;
    let manager = manager()?;
    let state = match open(&manager, SERVICE, ACCESS)? {
        Some(service) => {
            stop(&service, SERVICE)?;
            service.delete().map_err(|e| {
                failed(format!("cannot delete service {SERVICE}"), e)
            })?;
            "deleted"
        }
        None => "not installed",
    };
    let services = vec![json!({"name": SERVICE, "state": state})];
    let directory = bin_dir()?;
    let removed_from_path = remove_from_path(&directory)?;
    if let Ok(modules) = pawnio::module_dir() {
        let _ = fs::remove_dir_all(modules);
    }
    let binary = directory.join("vu1ctl.exe");
    let current = env::current_exe().and_then(fs::canonicalize).ok();
    let running_installed = fs::canonicalize(&binary)
        .is_ok_and(|installed| Some(installed) == current);
    let binary_removed = !running_installed
        && match fs::remove_file(&binary) {
            Ok(()) => {
                let _ = fs::remove_dir(&directory);
                true
            }
            Err(_) => false,
        };
    let mut notes = vec!["Configuration and logs were kept.".to_owned()];
    if pawnio::installed() {
        notes.push(
            "PawnIO stays, since other programs may use it; remove it under Settings > Apps if nothing does.".to_owned(),
        );
    }
    if running_installed {
        notes.push(format!(
            "Delete {} yourself: it is the running executable.",
            directory.display()
        ));
    }
    Ok(json!({
        "services": services,
        "binary": binary,
        "binary_removed": binary_removed,
        "removed_from_path": removed_from_path,
        "notes": notes,
    }))
}

fn query_manager() -> Result<ServiceManager, CommandError> {
    ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|e| failed("cannot open the service control manager", e))
}

/// Needs no elevation: querying is open to every user.
pub(super) fn status() -> Result<Value, CommandError> {
    let service = installed(
        &query_manager()?,
        ServiceAccess::QUERY_STATUS | ServiceAccess::QUERY_CONFIG,
    )?;
    Ok(json!({"services": [describe(&service)?]}))
}

/// The `--log-file` the service's command line names; needs no elevation.
pub(super) fn logs(
    lines: Option<usize>,
    follow: bool,
) -> Result<(), CommandError> {
    let service = installed(&query_manager()?, ServiceAccess::QUERY_CONFIG)?;
    let config = service
        .query_config()
        .map_err(|e| failed(format!("cannot query service {SERVICE}"), e))?;
    let command = command(&config)?;
    let log = log_file(&command).ok_or_else(|| {
        CommandError::new(
            "service",
            format!(
                "service {SERVICE} runs without --log-file, so it keeps no log: `vu1ctl install` restores it"
            ),
        )
    })?;
    crate::log_file::print(Path::new(log), lines, follow)
}

pub(super) fn control(
    action: install::ServiceAction
) -> Result<Value, CommandError> {
    require_elevation("service")?;
    let manager = manager()?;
    let service = installed(&manager, ACCESS)?;
    let report = match action {
        install::ServiceAction::Start => start(&service)?,
        install::ServiceAction::Stop => {
            stop(&service, SERVICE)?;
            describe(&service)?
        }
        install::ServiceAction::Restart => {
            stop(&service, SERVICE)?;
            start(&service)?
        }
        install::ServiceAction::Enable => {
            reconfigure(&service, |info| {
                info.start_type = ServiceStartType::AutoStart;
            })?;
            service.set_delayed_auto_start(true).map_err(|e| {
                failed(format!("cannot set the delayed start of {SERVICE}"), e)
            })?;
            describe(&service)?
        }
        // Manual: no start with Windows, while starting by hand still works.
        install::ServiceAction::Disable => {
            reconfigure(&service, |info| {
                info.start_type = ServiceStartType::OnDemand;
            })?;
            describe(&service)?
        }
    };
    Ok(json!({"services": [report]}))
}

pub(super) fn set_arguments(
    arguments: &[String]
) -> Result<Value, CommandError> {
    require_elevation("service edit")?;
    let manager = manager()?;
    let service = installed(&manager, ACCESS)?;
    reconfigure(&service, |info| {
        info.launch_arguments = arguments.iter().map(OsString::from).collect();
    })?;
    Ok(json!({
        "services": [describe(&service)?],
        "notes": ["A running service keeps its old arguments until `vu1ctl service restart`."],
    }))
}
