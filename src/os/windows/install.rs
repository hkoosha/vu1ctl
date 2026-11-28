//! `vu1ctl install`/`uninstall` on Windows: copies this executable to
//! `%ProgramFiles%\vu1`, puts that directory on the machine `PATH`, and
//! registers the SCM services `vu1` (the daemon) and `vu1-sensors`
//! (`sensors run`), each under its virtual account `NT SERVICE\<name>` with
//! access to just its own files.
//!
//! Both start delayed-automatically, restart 5 s after a failed run (not
//! after a clean stop), hold only `SeChangeNotifyPrivilege`, and `vu1` gets
//! a preshutdown timeout long enough for the zero/off writes. There is no
//! SCM dependency between them: SCM dependencies are hard (stopping `vu1`
//! would stop `vu1-sensors`), and `sensors run` already retries the daemon.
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
use windows_sys::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST,
    SMTO_ABORTIFHUNG,
    SendMessageTimeoutW,
    WM_SETTINGCHANGE,
};

use crate::install::{
    self,
    Options,
    Scope,
};
use crate::server::rpc::RpcError;

const DAEMON: &str = "vu1";
const SENSORS: &str = "vu1-sensors";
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
/// Added to the daemon's `shutdown_timeout_ms` for its preshutdown timeout.
const PRESHUTDOWN_MARGIN: Duration = Duration::from_secs(5);
/// How long `install` watches a started service for an early failure.
const START_WATCH: Duration = Duration::from_secs(3);
/// How long a running service may take to stop before an update.
const STOP_WAIT: Duration = Duration::from_secs(60);

/// Where everything goes.
struct Layout {
    binary: PathBuf,
    config: PathBuf,
    sensors: PathBuf,
    state: PathBuf,
    logs: PathBuf,
}

fn folder(variable: &str) -> Result<PathBuf, RpcError> {
    env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| {
            RpcError::new(
                "configuration",
                format!("%{variable}% is not set to an absolute path"),
            )
        })
}

fn bin_dir() -> Result<PathBuf, RpcError> {
    Ok(folder("ProgramFiles")?.join("vu1"))
}

fn layout(scope: Scope) -> Result<Layout, RpcError> {
    let binary = bin_dir()?.join("vu1ctl.exe");
    Ok(match scope {
        // The CLI defaults, so `vu1ctl` acts on the files the services use.
        Scope::User => {
            let config = crate::server::config::default_config_dir()?;
            let state = crate::server::config::default_state_dir()?;
            let logs = state.parent().unwrap_or(&state).join("logs");
            Layout {
                binary,
                config: config.join("config.toml"),
                sensors: config.join("vu1.toml"),
                state,
                logs,
            }
        }
        Scope::Machine => {
            let root = folder("ProgramData")?.join("vu1");
            Layout {
                binary,
                config: root.join("config.toml"),
                sensors: root.join("vu1.toml"),
                state: root.join("state"),
                logs: root.join("logs"),
            }
        }
    })
}

fn failed(
    action: impl std::fmt::Display,
    error: impl std::fmt::Display,
) -> RpcError {
    RpcError::new("service", format!("{action}: {error}"))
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

fn require_elevation(command: &str) -> Result<(), RpcError> {
    if elevated() {
        return Ok(());
    }
    Err(RpcError::new(
        "permission",
        format!(
            "{command} changes system services: run it from a terminal opened with \"Run as administrator\""
        ),
    ))
}

fn manager() -> Result<ServiceManager, RpcError> {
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

/// Service `name`, or `None` when it is not installed.
fn open(
    manager: &ServiceManager,
    name: &str,
) -> Result<Option<Service>, RpcError> {
    match manager.open_service(name, ACCESS) {
        Ok(service) => Ok(Some(service)),
        Err(e) if os_code(&e) == Some(ERROR_SERVICE_DOES_NOT_EXIST) => Ok(None),
        Err(e) => Err(failed(format!("cannot open service {name}"), e)),
    }
}

/// Polls `service` until `done` accepts its state or `timeout` passes;
/// returns the last state and exit code.
fn watch(
    service: &Service,
    timeout: Duration,
    done: impl Fn(ServiceState) -> bool,
) -> Result<(ServiceState, ServiceExitCode), RpcError> {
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
) -> Result<(), RpcError> {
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
        return Err(RpcError::new(
            "service",
            format!(
                "service {name} did not stop within {} s",
                STOP_WAIT.as_secs()
            ),
        ));
    }
    Ok(())
}

/// One service definition.
struct Definition {
    name: &'static str,
    display_name: &'static str,
    description: &'static str,
    log: PathBuf,
    arguments: Vec<OsString>,
    preshutdown: Option<Duration>,
}
impl Definition {
    fn account(&self) -> String {
        format!(r"NT SERVICE\{}", self.name)
    }
}

/// Creates or updates service `definition` to run `binary`.
fn register(
    manager: &ServiceManager,
    existing: Option<Service>,
    definition: &Definition,
    binary: &Path,
) -> Result<Service, RpcError> {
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
        account_password: None,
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
                RpcError::new(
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
    if let Some(timeout) = definition.preshutdown {
        configure(
            "preshutdown timeout",
            service.set_preshutdown_timeout(timeout),
        )?;
    }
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
) -> Result<(), RpcError> {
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
) -> Result<(), RpcError> {
    if let Some(directory) = file.parent() {
        grant(directory, account, "(OI)(IO)R")?;
    }
    grant(file, account, "R")
}

fn create_dir(path: &Path) -> Result<(), RpcError> {
    fs::create_dir_all(path).map_err(|e| {
        RpcError::new("storage", format!("{}: {e}", path.display()))
    })
}

/// Copies this executable to `binary` unless it already runs from there.
fn copy_self(binary: &Path) -> Result<bool, RpcError> {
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
    fn open() -> Result<Self, RpcError> {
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
    fn path(&self) -> Result<OsString, RpcError> {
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
    ) -> Result<(), RpcError> {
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

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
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
fn add_to_path(directory: &Path) -> Result<bool, RpcError> {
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
fn remove_from_path(directory: &Path) -> Result<bool, RpcError> {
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

/// Starts `service` and reports how it is doing a moment later.
fn start(
    service: &Service,
    definition: &Definition,
) -> Result<Value, RpcError> {
    let name = definition.name;
    match service.start::<&OsStr>(&[]) {
        Ok(()) => {}
        Err(e) if os_code(&e) == Some(ERROR_SERVICE_ALREADY_RUNNING) => {}
        Err(e) => {
            return Err(failed(format!("cannot start service {name}"), e));
        }
    }
    // The service reports running once registered; a bad configuration or
    // a missing hub stops it shortly after.
    let started = Instant::now();
    let (state, exit_code) =
        watch(service, START_WATCH, |state| state == ServiceState::Stopped)?;
    let mut report = json!({
        "name": name,
        "state": state_name(state),
        "log": definition.log,
    });
    if state == ServiceState::Stopped {
        let code = match exit_code {
            ServiceExitCode::Win32(code)
            | ServiceExitCode::ServiceSpecific(code) => code,
        };
        report["exit_code"] = json!(code);
        report["hint"] = json!(format!(
            "stopped {:.1} s after starting; see the log, fix the cause, then run Start-Service {name}",
            started.elapsed().as_secs_f64()
        ));
    }
    Ok(report)
}

pub(super) fn install(options: &Options) -> Result<Value, RpcError> {
    require_elevation("install")?;
    let layout = layout(options.scope.unwrap_or(Scope::User))?;
    // Everything that can fail without side effects comes first.
    let daemon_config =
        install::daemon_config(&layout.config, options.serial_port.as_deref())?;
    let manager = manager()?;
    let existing = [
        open(&manager, DAEMON)?,
        open(&manager, SENSORS)?,
    ];
    // An update replaces the executable the services run.
    for (service, name) in existing
        .iter()
        .zip([
            DAEMON,
            SENSORS,
        ])
        .rev()
    {
        if let Some(service) = service {
            stop(service, name)?;
        }
    }
    let copied = copy_self(&layout.binary)?;
    let mut created = Vec::new();
    if let Some(text) = daemon_config {
        install::create(&layout.config, &text)?;
        created.push(layout.config.clone());
    }
    if !layout.sensors.try_exists().unwrap_or(false) {
        install::create(&layout.sensors, install::SENSORS_CONFIG)?;
        created.push(layout.sensors.clone());
    }
    for directory in [
        &layout.state,
        &layout.logs,
    ] {
        create_dir(directory)?;
    }
    let shutdown_timeout = crate::server::config::Config::load(&layout.config)
        .map_or_else(
            |_| crate::server::config::Config::default().shutdown_timeout,
            |config| config.shutdown_timeout,
        );
    let daemon_log = layout.logs.join("vu1.log");
    let daemon = Definition {
        name: DAEMON,
        display_name: "VU1 dial daemon",
        description: "Serves VU1 dials over TCP/HTTP/UDP RPC.",
        arguments: vec![
            "--service".into(),
            DAEMON.into(),
            "--log-file".into(),
            daemon_log.clone().into(),
            "daemon".into(),
            "--config".into(),
            layout.config.clone().into(),
            "--state-dir".into(),
            layout.state.clone().into(),
        ],
        log: daemon_log,
        preshutdown: Some(shutdown_timeout + PRESHUTDOWN_MARGIN),
    };
    let sensors_log = layout.logs.join("vu1-sensors.log");
    let sensors = Definition {
        name: SENSORS,
        display_name: "VU1 sensors",
        description: "Streams sensor readings to VU1 dials.",
        arguments: vec![
            "--service".into(),
            SENSORS.into(),
            "--log-file".into(),
            sensors_log.clone().into(),
            "sensors".into(),
            "--config".into(),
            layout.sensors.clone().into(),
            "run".into(),
        ],
        log: sensors_log,
        preshutdown: None,
    };
    let [
        existing_daemon,
        existing_sensors,
    ] = existing;
    let daemon_service =
        register(&manager, existing_daemon, &daemon, &layout.binary)?;
    let sensors_service =
        register(&manager, existing_sensors, &sensors, &layout.binary)?;
    // The virtual accounts exist once their services do. Full control of the
    // state directory: the daemon re-applies its protected DACL.
    grant(&layout.state, &daemon.account(), "(OI)(CI)F")?;
    grant(&layout.logs, &daemon.account(), "(OI)(CI)M")?;
    grant(&layout.logs, &sensors.account(), "(OI)(CI)M")?;
    grant_read(&layout.config, &daemon.account())?;
    grant_read(&layout.sensors, &sensors.account())?;
    let on_path =
        add_to_path(layout.binary.parent().unwrap_or(&layout.binary))?;
    let services = vec![
        start(&daemon_service, &daemon)?,
        start(&sensors_service, &sensors)?,
    ];
    Ok(json!({
        "binary": layout.binary,
        "binary_updated": copied,
        "added_to_path": on_path,
        "config": layout.config,
        "sensors_config": layout.sensors,
        "state_dir": layout.state,
        "log_dir": layout.logs,
        "created": created,
        "services": services,
        "notes": [
            "Sensor readings come from LibreHardwareMonitor: run it with Options > Remote Web Server enabled (port 8085).",
            "Bind dials with `vu1ctl sensors preset` or `vu1ctl sensors bind`; open a new terminal first so vu1ctl is on PATH.",
        ],
    }))
}

pub(super) fn uninstall() -> Result<Value, RpcError> {
    require_elevation("uninstall")?;
    let manager = manager()?;
    let mut services = Vec::new();
    for name in [
        SENSORS,
        DAEMON,
    ] {
        let state = match open(&manager, name)? {
            Some(service) => {
                stop(&service, name)?;
                service.delete().map_err(|e| {
                    failed(format!("cannot delete service {name}"), e)
                })?;
                "deleted"
            }
            None => "not installed",
        };
        services.push(json!({"name": name, "state": state}));
    }
    let directory = bin_dir()?;
    let removed_from_path = remove_from_path(&directory)?;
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
    let mut notes = vec!["Configuration, state and logs were kept.".to_owned()];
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
