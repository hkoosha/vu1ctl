use std::fs::File;
use std::io::{
    self,
    Write,
};
use std::path::{
    Path,
    PathBuf,
};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{
    AtomicBool,
    Ordering,
};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use clap::{
    Args,
    CommandFactory,
    Parser,
    Subcommand,
};
use serde_json::{
    Map,
    Value,
    json,
};
use vu1ctl::args::{
    ColorNames,
    color_channel,
    dial_uid,
    parse_color,
    percent,
    period_millis,
    timeout_millis,
    whole,
};
use vu1ctl::completion::UidCompletion;
use vu1ctl::delivery::{
    request,
    send,
    wait_delivery,
};
use vu1ctl::demo;
use vu1ctl::install::ServiceAction;
use vu1ctl::os::{
    ServiceHost,
    ServiceInstaller,
};
use vu1ctl::persist::{
    self,
    Change,
};
use vu1ctl::sensors::cli::{
    self as sensors,
    RunArgs,
    RunOptions,
    SensorsArgs,
    SensorsCommand,
};
use vu1ctl::serial::backlight::{
    ColorChannel,
    Rgb,
};
use vu1ctl::serial::device::DialUid;
use vu1ctl::serial::easing::EasingStep;
use vu1ctl::serial::needle::{
    CalibrationValue,
    Percent,
    RawDialValue,
};
use vu1ctl::server::client::{
    Client,
    stream_stdin,
};
use vu1ctl::server::direct;
use vu1ctl::server::os::{
    Stdin,
    Stop,
};
use vu1ctl::server::rpc::{
    Request,
    RpcError,
};
use vu1ctl::server::store::{
    DialName,
    MAX_SOURCE_BYTES,
    read_bounded,
};
use vu1ctl::server::stream::{
    Delimiter,
    Encoding,
    Field,
    Selection,
};
use vu1ctl::server::target::Target;

#[derive(Parser)]
#[command(
    name = "vu1ctl",
    version,
    about = "Control VU1 dials, stream hardware sensors to them, or run the VU1 daemon"
)]
struct Cli {
    /// Daemon or hub to use: host:port, http(s)://host:port, udp://host:port, a Unix socket or a serial device [default: localhost:5340]
    #[arg(short = 't', long, global = true)]
    target: Option<String>,
    /// Use the single attached VU1 hub directly over serial; not combinable with --target. Commands given neither default to it when the [daemon] table of vu1.toml sets `auto_serial = true`
    #[arg(short = 'a', long, global = true)]
    auto_serial: bool,
    /// Print results as JSON
    #[arg(long, global = true)]
    json: bool,
    /// How long to wait for the daemon or hub, in milliseconds, 1–300000
    #[arg(long = "timeout-ms", value_name = "TIMEOUT_MS", global = true, default_value = "10000", value_parser = timeout_millis)]
    timeout: Duration,
    /// Also save what `backlight`, `dial backlight`, `dial set` or `dial reset` sends to vu1.toml, so `sensors run` keeps it: for the dial, or without a UID (or with -g) as the default; other commands ignore it
    #[arg(short = 'p', long, global = true)]
    persist: bool,
    /// Instead of sending, remove what -p saves for `backlight`, `dial backlight` or `dial set`: the dial's own setting, or without a UID (or with -g) the default
    #[arg(long, global = true)]
    forget: bool,
    #[arg(long, global = true, value_name = "PATH", help = default_help("The vu1.toml -p and --forget write and whose [daemon] auto_serial applies; `dial list` lists its [[dial]] entries first, in file order, and `hub compare` compares them with the bus", vu1ctl::sensors::config::default_path(), "; `sensors` commands take `sensors --config` instead"))]
    sensors_config: Option<PathBuf>,
    /// Write diagnostics to this file instead of stderr; at startup a file over 10 MiB is renamed to PATH.1
    #[arg(long, global = true, value_name = "PATH")]
    log_file: Option<PathBuf>,
    /// Run `daemon` or `sensors run` as service NAME of the OS service manager (the Windows SCM); for service definitions
    #[arg(long, global = true, value_name = "NAME", hide = true)]
    service: Option<String>,
    #[command(subcommand)]
    command: Top,
}
#[derive(Subcommand)]
enum Top {
    /// Manage the hub and its dial bus
    #[command(subcommand)]
    Hub(Hub),
    /// Control individual dials
    #[command(subcommand)]
    Dial(Dial),
    /// Set the backlight of one dial, or without a UID of every online dial
    ///
    /// COLOR is a name (off, black, white, red, green, blue, yellow, cyan, magenta, orange, purple, in any case) or R,G,B with each channel 0–255.
    Backlight {
        /// Dial UID, from `vu1ctl dial list`; left out for every online dial
        #[arg(value_name = "UID", value_parser = ColorNames(uid_or_color), hide_possible_values = true, add = UidCompletion::UidOrColor)]
        first: Option<UidOrColor>,
        /// A colour name such as yellow, or R,G,B
        #[arg(value_parser = ColorNames(parse_color))]
        color: Option<Rgb>,
        /// Wait until the dial shows it
        #[arg(long)]
        wait: bool,
    },
    /// Query the daemon
    #[command(subcommand)]
    Server(Server),
    /// Stream hardware sensor readings to dials and manage their bindings
    Sensors(SensorsArgs),
    /// Stream sensor readings to the dials until interrupted; short for `sensors run`
    Run(RunArgs),
    /// Run the VU1 daemon in the foreground
    ///
    /// The daemon owns the hub and serves socket, HTTP and UDP clients.
    Daemon {
        #[arg(long, help = default_help("The vu1.toml whose [daemon] table configures the daemon", vu1ctl::sensors::config::default_path(), ""))]
        config: Option<PathBuf>,
        #[arg(long, help = default_help("Directory for dial names and images", vu1ctl::server::config::default_state_dir(), ""))]
        state_dir: Option<PathBuf>,
        /// Longest the startup provisioning may take, in milliseconds, 1–300000 [default: serial_operation_timeout_ms]; startup_timeout_ms still bounds it, and startup_provision = false skips it
        #[arg(long = "provision-timeout-ms", value_name = "TIMEOUT_MS", value_parser = timeout_millis)]
        provision_timeout: Option<Duration>,
    },
    /// Print a shell completion script, e.g. `vu1ctl completions bash`
    Completions { shell: clap_complete::Shell },
    /// Install the service that runs `vu1ctl sensors run` for you, directly on the hub (no daemon)
    ///
    /// Fails first when a vu1.toml it would keep does not load on this OS. Windows (from a terminal opened with "Run as administrator"): copies this executable to %ProgramFiles%\vu1 and puts that on the machine PATH, creates vu1.toml when it is missing, registers the service vu1 to start with Windows and to restart 5 s after a failure, and starts it; running it again updates the installation. Linux: writes /etc/systemd/system/vu1.service, which runs as a transient account in the serial port's group without capabilities, and /etc/vu1/vu1.toml when it is missing. macOS: writes the disabled LaunchDaemon /Library/LaunchDaemons/com.vu1.plist doing the same as nobody, and /Library/Application Support/vu1/vu1.toml. On Linux and macOS only root can change the configuration, the executable is expected on the service manager's search path, and `vu1ctl service` starts and enables it. Everywhere, running it again restores the default service definition, undoing `service edit`.
    Install {
        /// Windows only: user keeps vu1.toml in %APPDATA%\vu1 and logs in %LOCALAPPDATA%\vu1, the files the CLI uses by default; machine puts both in %ProgramData%\vu1. Linux and macOS install machine-wide only [default: user on Windows, machine elsewhere]
        #[arg(long, value_enum)]
        scope: Option<vu1ctl::install::Scope>,
        /// The hub's serial port the service opens, e.g. COM3 or /dev/serial/by-id/usb-… [default: the single attached hub, found again at each start]
        #[arg(long, value_name = "PORT")]
        serial_port: Option<String>,
        /// Windows only: also install PawnIO 2.2.0 (https://pawnio.eu), the signed driver the windows sensor source reads CPU temperature and power through, unless it is installed; the service then runs as LocalSystem, which may open it
        #[arg(long)]
        with_pawnio: bool,
        /// Windows only: use PawnIO's setup and module even when their SHA-256 is not the expected one (a new upstream build, say), and allow --pawnio-version and --pawnio-modules-version without their --…-sha; only the download over HTTPS from github.com vouches for them then
        #[arg(long)]
        insecure: bool,
        /// Windows only: the PawnIO.Setup release (GitHub tag) --with-pawnio installs instead of 2.2.0; needs --pawnio-sha unless --insecure
        #[arg(long, value_name = "TAG")]
        pawnio_version: Option<String>,
        /// The SHA-256 of that release's PawnIO_setup.exe
        #[arg(long, value_name = "SHA256", requires = "pawnio_version")]
        pawnio_sha: Option<String>,
        /// Windows only: the PawnIO.Modules release (GitHub tag) whose CPU module is loaded instead of 0.2.12; needs --pawnio-modules-sha unless --insecure
        #[arg(long, value_name = "TAG")]
        pawnio_modules_version: Option<String>,
        /// The SHA-256 of this CPU's module in that release: IntelMSR.bin on Intel, AMDFamily17.bin on AMD
        #[arg(
            long,
            value_name = "SHA256",
            requires = "pawnio_modules_version"
        )]
        pawnio_modules_sha: Option<String>,
    },
    /// Remove what `install` set up: Windows stops and deletes the service and removes the program and its PATH entry; Linux and macOS delete the unit or plist only. Configuration and logs stay
    Uninstall,
    /// Run, stop or change the installed service through the OS service manager (systemctl, launchctl, the Windows SCM), or print its log
    ///
    /// Changing the service needs root, or on Windows a terminal opened with "Run as administrator"; `status` and `logs` do not.
    #[command(subcommand)]
    Service(ServiceCommand),
    /// Show random gauges on every dial until interrupted
    ///
    /// Each dial acts out changing scenes with generated faces, needle motion and backlight effects. The dials keep the last scene.
    Demo {
        /// Stop after this long, e.g. 90s or 5m [default: until interrupted]
        #[arg(long,value_parser=sensors::parse_duration)]
        duration: Option<Duration>,
    },
}
#[derive(Subcommand)]
enum ServiceCommand {
    /// Show whether the service runs, whether it starts with the system, and its command line
    Status,
    /// Start the service
    Start,
    /// Stop the service
    Stop,
    /// Stop the service if it runs, then start it; applies `service edit`
    Restart,
    /// Start the service with the system (Windows: automatic, delayed)
    Enable,
    /// No longer start the service with the system; `service start` still does
    Disable,
    /// Print the service's log: the systemd journal of vu1.service, /Library/Logs/vu1.log on macOS, or the --log-file of its command line on Windows
    ///
    /// Without --lines it prints every line, the rotated PATH.1 of a log file first; with --follow the last 10, then what the service logs next, until interrupted. On Linux reading the journal of a system service may need the systemd-journal or adm group.
    Logs {
        /// Then print what the service logs next, until interrupted
        #[arg(short = 'f', long)]
        follow: bool,
        /// Print only the last N lines [default: all, 10 with --follow]
        #[arg(short = 'n', long, value_name = "N")]
        lines: Option<usize>,
    },
    /// Replace the arguments the service runs vu1ctl with, keeping the rest of its definition
    ///
    /// Give every argument after the program, after `--`, e.g. `vu1ctl service edit -- --target /dev/ttyUSB0 sensors --config /etc/vu1/vu1.toml run`. `service status` shows the current ones, `service restart` applies them and `vu1ctl install` restores the defaults. They must make a vu1ctl command line; on Windows one with `--service vu1`, which the service control manager needs.
    Edit {
        /// The arguments after `vu1ctl`
        #[arg(last = true, required = true, value_name = "ARGUMENTS")]
        arguments: Vec<String>,
    },
}
#[derive(Subcommand)]
enum Hub {
    /// Rescan the bus and list the dials found
    Scan,
    /// Rescan the bus and compare the dials found with the [[dial]] entries of vu1.toml (--sensors-config)
    ///
    /// Lists the UIDs configured, in file order, the dials found, by bus index, and the UIDs only one side has: configured but not on the bus, and on the bus but not configured.
    Compare,
    /// Provision newly attached dials on the bus
    Provision,
    /// Reset the dial bus hardware
    Reset,
    /// Switch dial power on or off
    Power {
        #[arg(value_parser=["on","off"])]
        state: String,
    },
    /// Scan the hub's I2C bus (diagnostics)
    I2cScan,
}
#[derive(Subcommand)]
enum Server {
    /// Show daemon and controller health
    Status,
}
#[derive(Args)]
struct RgbArgs {
    /// Red, 0–255
    #[arg(long, default_value = "0", value_parser = color_channel)]
    red: ColorChannel,
    /// Green, 0–255
    #[arg(long, default_value = "0", value_parser = color_channel)]
    green: ColorChannel,
    /// Blue, 0–255
    #[arg(long, default_value = "0", value_parser = color_channel)]
    blue: ColorChannel,
}
impl RgbArgs {
    fn rgb(&self) -> Rgb {
        Rgb {
            red: self.red,
            green: self.green,
            blue: self.blue,
        }
    }
}
/// One dial by UID, or every online dial with --global.
#[derive(Args, Clone, Copy)]
struct Dials {
    /// Dial UID, from `vu1ctl dial list`
    #[arg(required_unless_present = "global", conflicts_with = "global", value_parser = dial_uid, add = UidCompletion::Uid)]
    uid: Option<DialUid>,
    /// Apply to every online dial instead of one UID
    #[arg(short = 'g', long)]
    global: bool,
}
/// The first `dial set` value: a UID, or with --global the percentage.
#[derive(Clone, Copy)]
enum UidOrPercent {
    Uid(DialUid),
    Percent(Percent),
}
/// The first `backlight` value: a UID, or without one the colour.
#[derive(Clone, Copy)]
enum UidOrColor {
    Uid(DialUid),
    Color(Rgb),
}
fn dial_name(text: &str) -> Result<DialName, String> {
    DialName::try_from_str(text).map_err(|_| {
        "a name has 3–30 letters, digits, spaces, hyphens or underscores".into()
    })
}
fn uid_or_percent(text: &str) -> Result<UidOrPercent, String> {
    if let Ok(uid) = text.parse() {
        return Ok(UidOrPercent::Uid(uid));
    }
    percent(text).map(UidOrPercent::Percent).map_err(|_| {
        format!(
            "`{text}` is neither a dial UID (24 hexadecimal characters) nor a percentage 0–100"
        )
    })
}
fn uid_or_color(text: &str) -> Result<UidOrColor, String> {
    if let Ok(uid) = text.parse() {
        return Ok(UidOrColor::Uid(uid));
    }
    parse_color(text).map(UidOrColor::Color)
}
/// `backlight [UID] [COLOR]`: the dial (`None`: every online dial) and the colour.
fn backlight_args(
    first: Option<UidOrColor>,
    color: Option<Rgb>,
) -> Result<(Option<DialUid>, Option<Rgb>), RpcError> {
    match (first, color) {
        (Some(UidOrColor::Uid(uid)), color) => Ok((Some(uid), color)),
        (Some(UidOrColor::Color(color)), None) => Ok((None, Some(color))),
        (Some(UidOrColor::Color(_)), Some(_)) => Err(error(
            "validation",
            "the first of two values must be a dial UID",
        )),
        (None, color) => Ok((None, color)),
    }
}
#[derive(Subcommand)]
enum Dial {
    /// List online dials
    List,
    /// Show a dial's state
    Show {
        #[command(flatten)]
        dials: Dials,
    },
    /// Re-read a dial's identity and metadata from the hardware
    Reload {
        #[command(flatten)]
        dials: Dials,
    },
    /// Name a dial; names are kept by the daemon
    #[command(allow_missing_positional = true)]
    Name {
        #[command(flatten)]
        dials: Dials,
        /// 3–30 letters, digits, spaces, hyphens or underscores
        #[arg(value_parser = dial_name)]
        name: DialName,
    },
    /// Light a dial in one colour with the needle at 50 % to find it; `off` turns both off
    #[command(allow_missing_positional = true)]
    Identify {
        #[command(flatten)]
        dials: Dials,
        #[arg(value_parser=["red","green","blue","off"])]
        color: String,
    },
    /// Apply an easing preset to the needle and backlight
    #[command(allow_missing_positional = true)]
    Behavior {
        #[command(flatten)]
        dials: Dials,
        #[arg(value_parser=["responsive","balanced","smooth"])]
        preset: String,
    },
    /// Send the given values to a dial again (software only, not a hardware reboot)
    Reset {
        #[command(flatten)]
        dials: Dials,
        /// Needle percentage, 0–100
        #[arg(long, value_parser = percent)]
        value: Option<Percent>,
        /// Backlight red, 0–255; omitted channels are 0
        #[arg(long, value_parser = color_channel)]
        red: Option<ColorChannel>,
        /// Backlight green, 0–255
        #[arg(long, value_parser = color_channel)]
        green: Option<ColorChannel>,
        /// Backlight blue, 0–255
        #[arg(long, value_parser = color_channel)]
        blue: Option<ColorChannel>,
        /// Background image, a 200×144 PNG or JPEG
        #[arg(long)]
        image: Option<PathBuf>,
    },
    /// Get, set or check a dial's background image
    #[command(subcommand)]
    Image(Image),
    /// Move the needle to a percentage
    Set {
        /// Dial UID; with --global, the percentage
        #[arg(value_name="UID",value_parser=uid_or_percent,required_unless_present="global", add = UidCompletion::Uid)]
        first: Option<UidOrPercent>,
        /// 0–100
        #[arg(conflicts_with = "stdin", value_parser = percent)]
        percent: Option<Percent>,
        /// Apply to every online dial: `dial set -g 50`
        #[arg(short = 'g', long, conflicts_with = "stdin")]
        global: bool,
        /// Read newline-separated percentages from stdin
        #[arg(long)]
        stdin: bool,
        /// Wait until the dial shows it
        #[arg(long)]
        wait: bool,
    },
    /// Stream numbers from stdin to a dial's needle or one backlight channel
    Stream {
        #[arg(value_parser = dial_uid, add = UidCompletion::Uid)]
        uid: DialUid,
        /// Read the numbers from stdin (required)
        #[arg(long, required = true)]
        stdin: bool,
        /// Byte that ends each number on the wire, 0–255
        #[arg(long, default_value = "255", value_parser = whole("a delimiter byte", 0..=255, Delimiter::try_make))]
        delimiter: Delimiter,
        /// What the numbers drive
        #[arg(long,default_value="needle",value_parser=["needle","red","green","blue"])]
        field: String,
        /// Wire encoding [default: binary for the needle, decimal for colours]
        #[arg(long,value_parser=["binary","decimal"])]
        encoding: Option<String>,
    },
    /// Set the needle's raw position, 0–65535, bypassing calibration
    #[command(allow_missing_positional = true)]
    Raw {
        #[command(flatten)]
        dials: Dials,
        /// Raw position, 0–65535
        #[arg(value_parser = whole("a raw position", 0..=65_535, RawDialValue::try_make))]
        value: RawDialValue,
    },
    /// Set the backlight colour
    Backlight {
        #[command(flatten)]
        dials: Dials,
        #[command(flatten)]
        channels: RgbArgs,
        /// Wait until the dial shows it
        #[arg(long)]
        wait: bool,
    },
    /// Store the raw needle position for 50 % (--half) or 100 % (--max)
    Calibrate {
        #[command(flatten)]
        dials: Dials,
        /// Raw position, 0–65535, that shows 50 %
        #[arg(long, required_unless_present = "max", conflicts_with = "max", value_parser = whole("a raw position", 0..=65_535, CalibrationValue::try_make))]
        half: Option<CalibrationValue>,
        /// Raw position, 0–65535, that shows 100 %
        #[arg(long, required_unless_present = "half", conflicts_with = "half", value_parser = whole("a raw position", 0..=65_535, CalibrationValue::try_make))]
        max: Option<CalibrationValue>,
    },
    /// Show or set how smoothly the needle and backlight move
    #[command(subcommand)]
    Easing(Easing),
    /// Show the size of a dial's receive buffer
    RxBuffer {
        #[command(flatten)]
        dials: Dials,
    },
}
#[derive(Subcommand)]
enum Image {
    /// Save the image the daemon stores for a dial
    Get {
        #[command(flatten)]
        dials: Dials,
        /// File to write; with --global, one per dial named FILE-UID
        #[arg(long)]
        output: PathBuf,
    },
    /// Show a 200×144 PNG or JPEG on a dial
    #[command(allow_missing_positional = true)]
    Set {
        #[command(flatten)]
        dials: Dials,
        /// 200×144 PNG or JPEG
        file: PathBuf,
        /// Send it even when the dial already shows these bytes
        #[arg(long)]
        force: bool,
        /// Wait until the dial shows it
        #[arg(long)]
        wait: bool,
    },
    /// Print the CRC32 of the image the daemon stores for a dial
    Crc {
        #[command(flatten)]
        dials: Dials,
    },
}
#[derive(Subcommand)]
enum Easing {
    /// Show the needle and backlight easing steps and periods
    Get {
        #[command(flatten)]
        dials: Dials,
    },
    /// Set the easing step and/or period of the needle or backlight
    // Not named `target`: clap would merge it with the global --target selector.
    #[command(allow_missing_positional = true)]
    Set {
        #[command(flatten)]
        dials: Dials,
        #[arg(value_parser=["needle","backlight"])]
        component: String,
        /// How far it moves per period
        #[arg(long, required_unless_present = "period", value_parser = whole("an easing step", 0..=u32::MAX, EasingStep::try_make))]
        step: Option<EasingStep>,
        /// Milliseconds between steps
        #[arg(long = "period-ms", value_name = "PERIOD_MS", required_unless_present = "step", value_parser = period_millis)]
        period: Option<Duration>,
    },
}
impl Dial {
    /// The selection of commands that act on dials one at a time.
    fn dials(&self) -> Option<Dials> {
        match self {
            Dial::List | Dial::Stream { .. } => None,
            Dial::Set { first, global, .. } => Some(Dials {
                uid: match first {
                    Some(UidOrPercent::Uid(uid)) => Some(*uid),
                    _ => None,
                },
                global: *global,
            }),
            Dial::Show { dials }
            | Dial::Reload { dials }
            | Dial::Name { dials, .. }
            | Dial::Identify { dials, .. }
            | Dial::Behavior { dials, .. }
            | Dial::Reset { dials, .. }
            | Dial::Raw { dials, .. }
            | Dial::Backlight { dials, .. }
            | Dial::Calibrate { dials, .. }
            | Dial::RxBuffer { dials }
            | Dial::Image(
                Image::Get { dials, .. }
                | Image::Set { dials, .. }
                | Image::Crc { dials },
            )
            | Dial::Easing(Easing::Get { dials } | Easing::Set { dials, .. }) => {
                Some(*dials)
            }
        }
    }
}
fn error(
    code: &str,
    message: impl Into<String>,
) -> RpcError {
    RpcError {
        code: code.into(),
        message: message.into(),
        details: None,
    }
}
fn source(file: &Path) -> Result<String, RpcError> {
    Ok(STANDARD.encode(read_bounded(file, MAX_SOURCE_BYTES)?))
}
/// `what` with its default path for `--help`: this OS's location, or why
/// there is none.
fn default_help(
    what: &str,
    path: Result<PathBuf, RpcError>,
    rest: &str,
) -> String {
    match path {
        Ok(path) => format!("{what} [default: {}]{rest}", path.display()),
        Err(error) => {
            format!("{what} [default: none: {}]{rest}", error.message)
        }
    }
}
struct Invocation {
    request: Request,
    wait: bool,
    output: Option<PathBuf>,
}
fn command(command: &Top) -> Result<Invocation, RpcError> {
    let (operation, arguments) = match command {
        Top::Completions { .. }
        | Top::Install { .. }
        | Top::Uninstall
        | Top::Service(_)
        | Top::Daemon { .. }
        | Top::Sensors(_)
        | Top::Run(_)
        | Top::Demo { .. }
        | Top::Backlight { .. } => {
            return Err(error(
                "internal",
                "command is handled before target dispatch",
            ));
        }
        Top::Hub(command) => match command {
            Hub::Scan | Hub::Compare => ("hub.scan", json!({})),
            Hub::I2cScan => ("hub.i2c_scan", json!({})),
            Hub::Provision => ("hub.provision", json!({})),
            Hub::Reset => ("hub.reset", json!({})),
            Hub::Power { state } => ("hub.power", json!({"on":state=="on"})),
        },
        Top::Server(Server::Status) => ("server.status", json!({})),
        Top::Dial(dial) => match dial.dials() {
            Some(Dials { uid: Some(uid), .. }) => {
                return dial_command(dial, uid);
            }
            Some(Dials { uid: None, .. }) => {
                return Err(error("validation", "give a dial UID or --global"));
            }
            None => match dial {
                Dial::List => ("dial.list", json!({})),
                _ => {
                    return Err(error(
                        "internal",
                        "stream dispatch was not selected",
                    ));
                }
            },
        },
    };
    Ok(Invocation {
        request: request(operation, arguments),
        wait: false,
        output: None,
    })
}
/// The request of a per-dial command for one dial.
fn dial_command(
    dial: &Dial,
    uid: DialUid,
) -> Result<Invocation, RpcError> {
    let mut wait = false;
    let mut output = None;
    let (operation, arguments) = match dial {
        Dial::Show { .. } => ("dial.show", json!({"uid":uid})),
        Dial::Reload { .. } => ("dial.reload", json!({"uid":uid})),
        Dial::Name { name, .. } => {
            ("dial.name", json!({"uid":uid,"name":name}))
        }
        Dial::Identify { color, .. } => {
            ("dial.identify", json!({"uid":uid,"color":color}))
        }
        Dial::Behavior { preset, .. } => {
            ("dial.behavior", json!({"uid":uid,"preset":preset}))
        }
        Dial::Reset {
            value,
            red,
            green,
            blue,
            image,
            ..
        } => {
            let mut args = Map::new();
            args.insert("uid".into(), json!(uid));
            if let Some(value) = value {
                args.insert("value".into(), json!(value));
            }
            for (key, channel) in [
                ("red", red),
                ("green", green),
                ("blue", blue),
            ] {
                if let Some(channel) = channel {
                    args.insert(key.into(), json!(channel));
                }
            }
            if let Some(file) = image {
                args.insert("source_base64".into(), json!(source(file)?));
            }
            ("dial.reset", Value::Object(args))
        }
        Dial::Set {
            first,
            percent,
            global,
            wait: w,
            stdin: false,
        } => {
            wait = w.to_owned();
            (
                "dial.set",
                json!({"uid":uid,"value":set_value(*first,*percent,*global)?}),
            )
        }
        Dial::Raw { value, .. } => {
            ("dial.raw", json!({"uid":uid,"value":value}))
        }
        Dial::Backlight {
            channels, wait: w, ..
        } => {
            wait = w.to_owned();
            (
                "dial.backlight",
                json!({"uid":uid,"red":channels.red,"green":channels.green,"blue":channels.blue}),
            )
        }
        Dial::Calibrate { half, max, .. } => (
            "dial.calibrate",
            json!({"uid":uid,"value":half.or(*max).ok_or_else(||error("validation","calibration requires --half or --max"))?,"half":half.is_some()}),
        ),
        Dial::RxBuffer { .. } => ("dial.rx_buffer", json!({"uid":uid})),
        Dial::Easing(Easing::Get { .. }) => {
            ("dial.easing.get", json!({"uid":uid}))
        }
        Dial::Easing(Easing::Set {
            component,
            step,
            period,
            ..
        }) => {
            let mut args = json!({"uid":uid,"target":component});
            if let Some(step) = step {
                args["step"] = json!(step);
            }
            if let Some(period) = period {
                args["period_ms"] = json!(period.as_millis());
            }
            ("dial.easing.set", args)
        }
        Dial::Image(Image::Get { output: file, .. }) => {
            output = Some(file.clone());
            ("dial.image.get", json!({"uid":uid}))
        }
        Dial::Image(Image::Crc { .. }) => {
            ("dial.image.crc", json!({"uid":uid}))
        }
        Dial::Image(Image::Set {
            file,
            force,
            wait: w,
            ..
        }) => {
            wait = w.to_owned();
            (
                "dial.image.set",
                json!({"uid":uid,"source_base64":source(file)?,"force":force}),
            )
        }
        Dial::List | Dial::Stream { .. } | Dial::Set { stdin: true, .. } => {
            return Err(error("internal", "not a per-dial request"));
        }
    };
    Ok(Invocation {
        request: request(operation, arguments),
        wait,
        output,
    })
}
/// The percentage of `dial set`: `UID PERCENT`, or with --global `PERCENT` alone.
fn set_value(
    first: Option<UidOrPercent>,
    percent: Option<Percent>,
    global: bool,
) -> Result<Percent, RpcError> {
    match (global, first, percent) {
        (true, Some(UidOrPercent::Percent(value)), None)
        | (false, Some(UidOrPercent::Uid(_)), Some(value)) => Ok(value),
        (true, ..) => Err(error(
            "validation",
            "with --global give only the percentage, e.g. `dial set -g 50`",
        )),
        _ => Err(error("validation", "give a dial UID and a percentage")),
    }
}
fn selection(
    uid: DialUid,
    field: &str,
    encoding: Option<&str>,
    delimiter: Delimiter,
) -> Result<Selection, RpcError> {
    let field = match field {
        "needle" => Field::Needle,
        "red" => Field::Red,
        "green" => Field::Green,
        "blue" => Field::Blue,
        _ => return Err(error("validation", "unsupported field")),
    };
    let encoding = match encoding {
        Some("binary") => Encoding::Binary,
        Some("decimal") => Encoding::Decimal,
        None if matches!(field, Field::Needle) => Encoding::Binary,
        None => Encoding::Decimal,
        _ => return Err(error("validation", "unsupported encoding")),
    };
    let selection = Selection {
        uid,
        field,
        encoding,
        delimiter,
        keepalive: true,
    };
    selection.validate()?;
    Ok(selection)
}
fn daemon_only(command: &Top) -> bool {
    matches!(
        command,
        Top::Server(_)
            | Top::Dial(
                Dial::Name { .. }
                    | Dial::Image(Image::Get { .. } | Image::Crc { .. })
            )
    )
}
/// The vu1.toml of -p, --forget and `dial list`.
fn sensors_path(path: Option<PathBuf>) -> Result<PathBuf, RpcError> {
    path.map_or_else(vu1ctl::sensors::config::default_path, Ok)
}
/// The vu1.toml `cli` reads: `sensors --config` or `run --config`, else
/// `--sensors-config`, else the default one.
fn command_config(cli: &Cli) -> Result<PathBuf, RpcError> {
    let given = match &cli.command {
        Top::Sensors(args) => args.config.clone(),
        Top::Run(args) => args.config.clone(),
        _ => None,
    };
    sensors_path(given.or_else(|| cli.sensors_config.clone()))
}
/// Puts `dial list`'s dials in the order of their `[[dial]]` entries in
/// `config`, each with its `order` there counting from 1 and the entry's name
/// as `entry`; dials without an entry follow by bus index, with a null order
/// and entry.
fn arrange(
    result: &mut Value,
    config: &vu1ctl::sensors::config::Config,
) {
    let Some(dials) = result.get_mut("dials").and_then(Value::as_array_mut)
    else {
        return;
    };
    let uid = |dial: &Value| {
        dial.get("uid")
            .and_then(Value::as_str)
            .and_then(|uid| uid.parse::<DialUid>().ok())
    };
    let resolution = config.resolve(&dials.iter().filter_map(uid).collect());
    for dial in dials.iter_mut() {
        let entry = uid(dial).and_then(|uid| resolution.entry(uid));
        if let Some(object) = dial.as_object_mut() {
            object.insert("order".into(), json!(entry.map(|index| index + 1)));
            object.insert(
                "entry".into(),
                json!(entry.map(|index| config.dials[index].name.as_str())),
            );
        }
    }
    dials.sort_by_key(|dial| {
        let order = dial["order"].as_u64();
        (order.is_none(), order, dial["index"].as_u64())
    });
}
/// `hub compare`: the `[[dial]]` entries of `config` (read from `path`) in
/// file order, the dials `scan` found by bus index, the entries no found dial
/// matches, the found dials no entry drives, and patterns that match several.
fn compare(
    scan: &Value,
    path: &Path,
    config: &vu1ctl::sensors::config::Config,
) -> Result<Value, RpcError> {
    let mut found = scan
        .get("dials")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            error("malformed_reply", "hub.scan returned no dial array")
        })?
        .iter()
        .map(|dial| {
            let uid = dial
                .get("uid")
                .and_then(Value::as_str)
                .and_then(|uid| uid.parse::<DialUid>().ok())
                .ok_or_else(|| {
                    error("malformed_reply", "scanned dial has no valid UID")
                })?;
            Ok((uid, dial.get("index").and_then(Value::as_u64)))
        })
        .collect::<Result<Vec<_>, RpcError>>()?;
    found.sort_by_key(|&(_, index)| index);
    let online = found.iter().map(|&(uid, _)| uid).collect();
    let resolution = config.resolve(&online);
    let configured: Vec<Value> = config
        .dials
        .iter()
        .map(|dial| json!({"name": dial.name.as_str(), "uid": dial.uid.to_string()}))
        .collect();
    let missing: Vec<&Value> = resolution
        .unmatched
        .iter()
        .map(|&index| &configured[index])
        .collect();
    let unconfigured: Vec<DialUid> = found
        .iter()
        .map(|&(uid, _)| uid)
        .filter(|&uid| !resolution.claims(uid))
        .collect();
    let found: Vec<Value> = found
        .iter()
        .map(|(uid, index)| json!({"uid": uid, "index": index}))
        .collect();
    Ok(json!({
        "config": path,
        "configured": configured,
        "found": found,
        "missing": missing,
        "unconfigured": unconfigured,
        "ambiguous": resolution.problems,
    }))
}
/// Settings for a dial, or with `None` the defaults.
type Settings = (Option<DialUid>, Vec<Change>);
/// What -p saves for `command`: the settings it sends. `None` for commands -p
/// ignores and for a `dial reset` sending neither value nor colour.
fn persistable(command: &Top) -> Result<Option<Settings>, RpcError> {
    let Top::Dial(dial) = command
    else {
        return Ok(None);
    };
    let changes = match dial {
        Dial::Backlight { channels, .. } => {
            vec![Change::Backlight(Some(channels.rgb()))]
        }
        Dial::Set {
            first,
            percent,
            global,
            stdin: false,
            ..
        } => vec![Change::Value(Some(set_value(*first, *percent, *global)?))],
        Dial::Reset {
            value,
            red,
            green,
            blue,
            ..
        } => {
            // Omitted channels are sent as 0.
            let off = Rgb::default();
            let color = (red.is_some() || green.is_some() || blue.is_some())
                .then(|| Rgb {
                    red: red.unwrap_or(off.red),
                    green: green.unwrap_or(off.green),
                    blue: blue.unwrap_or(off.blue),
                });
            value
                .map(|value| Change::Value(Some(value)))
                .into_iter()
                .chain(color.map(|color| Change::Backlight(Some(color))))
                .collect()
        }
        _ => return Ok(None),
    };
    let uid = dial.dials().and_then(|dials| dials.uid);
    Ok((!changes.is_empty()).then_some((uid, changes)))
}
/// What --forget removes for `command`: the dial's own setting, or without a
/// UID the default.
fn forgettable(command: &Top) -> Result<(Option<DialUid>, Change), RpcError> {
    match command {
        Top::Backlight { first, color, .. } => {
            match backlight_args(*first, *color)? {
                (uid, None) => Ok((uid, Change::Backlight(None))),
                (_, Some(_)) => {
                    Err(error("validation", "--forget takes no colour"))
                }
            }
        }
        Top::Dial(Dial::Backlight { dials, .. }) => {
            Ok((dials.uid, Change::Backlight(None)))
        }
        Top::Dial(Dial::Set {
            first,
            percent: None,
            stdin: false,
            ..
        }) if !matches!(first, Some(UidOrPercent::Percent(_))) => Ok((
            match first {
                Some(UidOrPercent::Uid(uid)) => Some(*uid),
                _ => None,
            },
            Change::Value(None),
        )),
        Top::Dial(Dial::Set { stdin: false, .. }) => {
            Err(error("validation", "--forget takes no percentage"))
        }
        _ => Err(error(
            "validation",
            "--forget applies only to `backlight`, `dial backlight` and `dial set`",
        )),
    }
}
fn run(
    mut cli: Cli,
    stop: Arc<AtomicBool>,
) -> Result<Value, RpcError> {
    if cli.forget {
        let (uid, change) = forgettable(&cli.command)?;
        let path = sensors_path(cli.sensors_config)?;
        persist::persist(&path, uid, &[change])?;
        return Ok(
            json!({"config": path, "uid": uid, "forgot": [change.name()]}),
        );
    }
    cli.command = match cli.command {
        Top::Backlight { first, color, wait } => {
            let (uid, color) = backlight_args(first, color)?;
            let color = color.ok_or_else(|| {
                error(
                    "validation",
                    "give a COLOR, e.g. `vu1ctl backlight yellow`",
                )
            })?;
            Top::Dial(Dial::Backlight {
                dials: Dials {
                    uid,
                    global: uid.is_none(),
                },
                channels: RgbArgs {
                    red: color.red,
                    green: color.green,
                    blue: color.blue,
                },
                wait,
            })
        }
        command => command,
    };
    if let Top::Dial(Dial::Set {
        first,
        percent,
        global,
        stdin: false,
        ..
    }) = &cli.command
    {
        set_value(*first, *percent, *global)?;
    }
    // Saved before anything is sent: an unusable vu1.toml or a setting that
    // does not apply stops the command first.
    let persisted = if cli.persist
        && let Some((uid, changes)) = persistable(&cli.command)?
    {
        let path = sensors_path(cli.sensors_config.take())?;
        persist::persist(&path, uid, &changes)?;
        Some(path)
    }
    else {
        None
    };
    // Likewise read first: an unusable vu1.toml stops `dial list` and
    // `hub compare` before they are sent; `hub compare` needs the file.
    let arranged = if matches!(cli.command, Top::Dial(Dial::List)) {
        let path = sensors_path(cli.sensors_config.clone())?;
        Some(vu1ctl::sensors::config::Config::load_or_default(&path)?)
    }
    else {
        None
    };
    let compared = if matches!(cli.command, Top::Hub(Hub::Compare)) {
        let path = sensors_path(cli.sensors_config.clone())?;
        let config = vu1ctl::sensors::config::Config::load(&path)?;
        Some((path, config))
    }
    else {
        None
    };
    let mut result = dispatch(cli, stop)?;
    if let Some(config) = arranged {
        arrange(&mut result, &config);
    }
    if let Some((path, config)) = compared {
        result = compare(&result, &path, &config)?;
    }
    if let (Some(path), Some(object)) = (persisted, result.as_object_mut()) {
        object.insert("persisted".into(), json!(path));
    }
    Ok(result)
}
/// Sends the command to its target.
fn dispatch(
    cli: Cli,
    stop: Arc<AtomicBool>,
) -> Result<Value, RpcError> {
    let target = if cli.auto_serial {
        None
    }
    else {
        Some(Target::parse(cli.target.as_deref())?)
    };
    // Direct-only rejection precedes hub discovery and opening the serial port, including commands with daemon-owned source files.
    if target
        .as_ref()
        .is_none_or(|target| matches!(target, Target::Serial(_)))
        && daemon_only(&cli.command)
    {
        return Err(error(
            "validation",
            "operation requires daemon state and is unavailable in direct serial mode",
        ));
    }
    let target = match target {
        Some(target) => target,
        None => Target::auto_serial()?,
    };
    let timeout = cli.timeout;
    let selected = match &cli.command {
        Top::Dial(Dial::Stream {
            uid,
            field,
            encoding,
            delimiter,
            ..
        }) => Some(selection(*uid, field, encoding.as_deref(), *delimiter)?),
        Top::Dial(Dial::Set {
            first, stdin: true, ..
        }) => match first {
            Some(UidOrPercent::Uid(uid)) => {
                Some(selection(*uid, "needle", None, Delimiter::make(255))?)
            }
            _ => {
                return Err(error(
                    "validation",
                    "`dial set --stdin` needs a dial UID",
                ));
            }
        },
        _ => None,
    };
    if let Some(selection) = selected {
        return match target {
            Target::Serial(port) => {
                let stdin = vu1ctl::server::os::host();
                let input = stdin
                    .duplicate()
                    .and_then(|file| stdin.interruptible(file, vec![stop]))
                    .map_err(|e| error("input", e.to_string()))?;
                direct::stream_stdin(port.name(), selection, input, timeout)
            }
            _ => stream_stdin(
                &target,
                selection,
                vu1ctl::server::os::host()
                    .duplicate()
                    .map_err(|e| error("input", e.to_string()))?,
                timeout,
                stop,
            ),
        };
    }
    if matches!(target, Target::Udp { .. }) {
        return Err(error(
            "validation",
            "UDP targets support selected-dial streams only",
        ));
    }
    if let Top::Dial(dial) = &cli.command
        && dial.dials().is_some_and(|dials| dials.global)
    {
        return each_dial(dial, &target, timeout, &stop);
    }
    let invocation = command(&cli.command)?;
    let result = match &target {
        Target::Serial(port) => {
            direct::execute(port.name(), invocation.request, timeout, &stop)?
        }
        _ => {
            let mut client = Client::connect(&target, timeout)?;
            let result = send(&mut client, invocation.request)?;
            if invocation.wait {
                wait_delivery(&mut client, result, timeout, &stop)?
            }
            else {
                result
            }
        }
    };
    if stop.load(Ordering::Acquire) {
        return Err(interrupted(result));
    }
    match invocation.output {
        Some(output) => save_image(result, &output),
        None => Ok(result),
    }
}
fn interrupted(details: Value) -> RpcError {
    RpcError {code:"interrupted".into(),message:"command interrupted; the observed result is retained and no in-flight hardware cancellation is claimed".into(),details:Some(details)}
}
/// Writes the source image of an image result to `output`, replacing the bytes in the result by the file name.
fn save_image(
    mut result: Value,
    output: &Path,
) -> Result<Value, RpcError> {
    let encoded = result
        .get("source_base64")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            error("malformed_reply", "image result has no source bytes")
        })?;
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|e| error("malformed_reply", e.to_string()))?;
    let mut file = File::create(output)
        .map_err(|e| error("storage", format!("{}: {e}", output.display())))?;
    file.write_all(&bytes)
        .and_then(|_| file.flush())
        .map_err(|e| error("storage", format!("{}: {e}", output.display())))?;
    if let Some(object) = result.as_object_mut() {
        object.remove("source_base64");
        object.insert("output".into(), json!(output));
        object.insert("bytes".into(), json!(bytes.len()));
    }
    Ok(result)
}
/// Runs a per-dial command for every online dial and reports each outcome; any
/// failure fails the whole command after every dial was tried.
fn each_dial(
    dial: &Dial,
    target: &Target,
    timeout: Duration,
    stop: &AtomicBool,
) -> Result<Value, RpcError> {
    let outcomes = match target {
        Target::Serial(port) => direct::execute_each(
            port.name(),
            |uid| dial_command(dial, uid).map(|invocation| invocation.request),
            timeout,
            stop,
        )?,
        _ => {
            let mut client = Client::connect(target, timeout)?;
            let listed = send(&mut client, request("dial.list", json!({})))?;
            let uids = listed
                .get("dials")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    error("malformed_reply", "dial.list returned no dial array")
                })?
                .iter()
                .map(|dial| {
                    dial.get("uid")
                        .and_then(Value::as_str)
                        .and_then(|uid| uid.parse::<DialUid>().ok())
                        .ok_or_else(|| {
                            error(
                                "malformed_reply",
                                "listed dial has no valid UID",
                            )
                        })
                })
                .collect::<Result<Vec<_>, _>>()?;
            let mut outcomes = Vec::with_capacity(uids.len());
            for uid in uids {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                let outcome = dial_command(dial, uid).and_then(|invocation| {
                    let result = send(&mut client, invocation.request)?;
                    let result = if invocation.wait {
                        wait_delivery(&mut client, result, timeout, stop)?
                    }
                    else {
                        result
                    };
                    match invocation.output {
                        Some(output) => save_image(
                            result,
                            &sensors::per_dial_path(&output, &uid.to_string()),
                        ),
                        None => Ok(result),
                    }
                });
                outcomes.push((uid, outcome));
            }
            outcomes
        }
    };
    if outcomes.is_empty() {
        return Err(error("validation", "no dials are online"));
    }
    let results: Vec<Value> = outcomes
        .iter()
        .map(|(uid, outcome)| match outcome {
            Ok(result) => json!({"uid":uid,"result":result}),
            Err(error) => json!({"uid":uid,"error":error}),
        })
        .collect();
    let summary = json!({"global":true,"results":results});
    if stop.load(Ordering::Acquire) {
        return Err(interrupted(summary));
    }
    let failed: Vec<_> = outcomes
        .iter()
        .filter_map(|(uid, outcome)| {
            outcome.as_ref().err().map(|error| (uid, error))
        })
        .collect();
    match failed.first() {
        None => Ok(summary),
        Some((uid, first)) => Err(RpcError {
            code: first.code.clone(),
            message: format!(
                "{} of {} dials failed; dial {uid}: {}",
                failed.len(),
                outcomes.len(),
                first.message
            ),
            details: Some(summary),
        }),
    }
}
fn exit_code(error: &RpcError) -> u8 {
    match error.code.as_str() {
        "validation"
        | "invalid_input"
        | "unknown_operation"
        | "configuration"
        | "unsupported_transport"
        | "tls_feature_required" => 2,
        "transport_unavailable"
        | "target_stat"
        | "tls"
        | "port_unavailable"
        | "port_busy"
        | "disconnected"
        | "sensor_source" => 3,
        _ => 4,
    }
}
fn human(result: &Value) {
    if let Some(dials) = result.get("dials").and_then(Value::as_array) {
        println!("{} online dial(s)", dials.len());
        for dial in dials {
            // Only `dial list` arranges dials by order.
            let order = dial
                .get("order")
                .map(|order| format!("order {:<3} ", number(order)))
                .unwrap_or_default();
            println!(
                "{order}{}  index {}  {}",
                dial.get("uid").and_then(Value::as_str).unwrap_or("?"),
                dial.get("index").unwrap_or(&Value::Null),
                dial.get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("unnamed")
            );
        }
    }
    else if let Some(configured) =
        result.get("configured").and_then(Value::as_array)
    {
        println!(
            "configured in {} ({}):",
            text(&result["config"]),
            configured.len()
        );
        for uid in configured {
            println!("  {}", text(uid));
        }
        let found = result["found"].as_array().map_or(&[][..], Vec::as_slice);
        println!("found on the bus ({}):", found.len());
        for dial in found {
            println!(
                "  {}  index {}",
                text(&dial["uid"]),
                number(&dial["index"])
            );
        }
        for (key, title) in [
            ("missing", "configured, not on the bus"),
            ("unconfigured", "on the bus, not configured"),
        ] {
            let uids = result[key].as_array().map_or(&[][..], Vec::as_slice);
            println!("{title} ({}):", uids.len());
            for uid in uids {
                println!("  {}", text(uid));
            }
        }
    }
    else if let Some(crc) = result.get("crc32").and_then(Value::as_str) {
        println!(
            "CRC32 {crc} (exists: {})",
            result.get("exists").unwrap_or(&Value::Null)
        );
    }
    else if let Some(readings) =
        result.get("readings").and_then(Value::as_array)
    {
        for reading in readings {
            println!(
                "{:<44} {:>10} {:<4} {}",
                text(&reading["id"]),
                number(&reading["value"]),
                text(&reading["unit"]),
                text(&reading["label"])
            );
        }
    }
    else if let Some(results) =
        result.get("results").and_then(Value::as_array)
    {
        for entry in results {
            let outcome = match (entry.get("error"), entry.get("result")) {
                (Some(error), _) => {
                    format!("error: {}", text(&error["message"]))
                }
                (None, Some(result)) => result.get("output").map_or_else(
                    || "ok".to_owned(),
                    |output| format!("saved {}", text(output)),
                ),
                (None, None) => "-".to_owned(),
            };
            println!("{}  {outcome}", text(&entry["uid"]));
        }
        if let Some(path) = result.get("persisted") {
            println!("saved to {}", text(path));
        }
    }
    else if let Some(assigned) =
        result.get("assigned").and_then(Value::as_array)
    {
        for dial in assigned {
            let shows = match dial["preset"].as_str() {
                Some(preset) => {
                    format!("{preset:<13} {}", text(&dial["input"]))
                }
                None => "unchanged".to_owned(),
            };
            println!(
                "order {:<3} dial {:<2} {}  {shows}",
                number(&dial["order"]),
                number(&dial["index"]),
                text(&dial["uid"])
            );
        }
        println!("saved to {}", text(&result["config"]));
    }
    else if let Some(presets) =
        result.get("presets").and_then(Value::as_array)
    {
        for preset in presets {
            let found = preset["found"].as_str().map_or_else(
                || format!("not found: {}", text(&preset["error"])),
                |found| format!("found {found}"),
            );
            println!(
                "{:<13} {:>5}..{:<5} {found}",
                text(&preset["name"]),
                number(&preset["min"]),
                number(&preset["max"])
            );
        }
    }
    else if let Some(bindings) =
        result.get("bindings").and_then(Value::as_array)
    {
        for binding in bindings {
            let status = binding
                .get("status")
                .and_then(Value::as_str)
                .map(|status| format!("  {status}"))
                .unwrap_or_default();
            println!(
                "{}  {}  value {}  needle {}  backlight {}{status}",
                text(&binding["uid"]),
                binding
                    .get("input")
                    .and_then(Value::as_str)
                    .or_else(|| binding.get("sensor").and_then(Value::as_str))
                    .unwrap_or("-"),
                number(&binding["value"]),
                number(&binding["percent"]),
                color(&binding["color"])
            );
        }
    }
    else if let Some(services) =
        result.get("services").and_then(Value::as_array)
    {
        for (key, label) in [
            ("binary", "binary"),
            ("sensors_config", "sensors config"),
            ("log_dir", "logs"),
        ] {
            if let Some(path) = result.get(key) {
                println!("{label:<15} {}", text(path));
            }
        }
        for path in result["created"].as_array().into_iter().flatten() {
            println!("{:<15} {}", "created", text(path));
        }
        for service in services {
            let enabled = match service.get("enabled").and_then(Value::as_bool)
            {
                Some(true) => "  starts with the system",
                Some(false) => "  not started with the system",
                None => "",
            };
            println!(
                "service {:<12} {}{enabled}",
                text(&service["name"]),
                text(&service["state"])
            );
            if let Some(command) =
                service.get("command").and_then(Value::as_array)
            {
                let words: Vec<&str> = command.iter().map(text).collect();
                println!("  command {}", words.join(" "));
            }
            if let Some(log) = service.get("log").and_then(Value::as_str) {
                println!("  log     {log}");
            }
            if let Some(hint) = service.get("hint") {
                println!("  {}", text(hint));
            }
        }
        for note in result["notes"].as_array().into_iter().flatten() {
            println!("{}", text(note));
        }
    }
    else {
        match serde_json::to_string_pretty(result) {
            Ok(text) => println!("{text}"),
            Err(error) => eprintln!("output: {error}"),
        }
    }
}
fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("-")
}
fn number(value: &Value) -> String {
    value.as_f64().map_or_else(
        || "-".into(),
        |value| {
            let text = format!("{value:.3}");
            text.trim_end_matches('0').trim_end_matches('.').to_owned()
        },
    )
}
fn color(value: &Value) -> String {
    let channels: Vec<String> = [
        "red",
        "green",
        "blue",
    ]
    .iter()
    .filter_map(|key| value.get(key).map(|channel| channel.to_string()))
    .collect();
    if channels.len() == 3 {
        channels.join(",")
    }
    else {
        "-".into()
    }
}
/// Commands that never contact a dial reject `-t`/`-a` instead of silently ignoring them.
fn uses_target(command: &Top) -> bool {
    match command {
        Top::Completions { .. }
        | Top::Install { .. }
        | Top::Uninstall
        | Top::Service(_)
        | Top::Daemon { .. } => false,
        Top::Sensors(args) => sensors::uses_target(args),
        _ => true,
    }
}
/// `vu1ctl service`: the OS service manager acting on the installed service.
fn service(command: &ServiceCommand) -> Result<Value, RpcError> {
    let host = vu1ctl::os::host();
    let action = match command {
        ServiceCommand::Status => return host.status(),
        ServiceCommand::Logs { .. } => {
            return Err(error(
                "internal",
                "`service logs` is handled before reporting",
            ));
        }
        ServiceCommand::Edit { arguments } => {
            service_arguments(arguments, host.service_name())?;
            return host.set_arguments(arguments);
        }
        ServiceCommand::Start => ServiceAction::Start,
        ServiceCommand::Stop => ServiceAction::Stop,
        ServiceCommand::Restart => ServiceAction::Restart,
        ServiceCommand::Enable => ServiceAction::Enable,
        ServiceCommand::Disable => ServiceAction::Disable,
    };
    host.control(action)
}
/// `vu1ctl service logs`: text on stdout, so not combinable with --json.
fn service_logs(
    lines: Option<usize>,
    follow: bool,
    json: bool,
) -> u8 {
    if json {
        return fail(
            &error(
                "validation",
                "`service logs` prints the log as it is: drop --json",
            ),
            json,
        );
    }
    let lines = lines.or(follow.then_some(10));
    match vu1ctl::os::host().logs(lines, follow) {
        Ok(()) => 0,
        Err(error) => fail(&error, json),
    }
}
/// Fails unless `arguments` make a vu1ctl command line, with `--service
/// NAME` when the service manager needs it, before the service is touched.
fn service_arguments(
    arguments: &[String],
    name: Option<&str>,
) -> Result<(), RpcError> {
    let cli = Cli::try_parse_from(
        std::iter::once("vu1ctl").chain(arguments.iter().map(String::as_str)),
    )
    .map_err(|parse| {
        let message = parse.to_string();
        error(
            "validation",
            format!(
                "not a vu1ctl command line: {}",
                message.lines().next().unwrap_or_default()
            ),
        )
    })?;
    match name {
        Some(name) if cli.service.as_deref() != Some(name) => Err(error(
            "validation",
            format!(
                "the arguments must keep `--service {name}`: the service manager starts nothing else"
            ),
        )),
        _ => Ok(()),
    }
}
/// Under a service manager stderr goes nowhere: failures also go to the log.
static SERVICE_RUN: AtomicBool = AtomicBool::new(false);
fn fail(
    error: &RpcError,
    json: bool,
) -> u8 {
    if SERVICE_RUN.load(Ordering::Relaxed) {
        tracing::error!("{error}");
    }
    eprintln!("{error}");
    if json {
        println!("{}", json!({"error":error}));
    }
    exit_code(error)
}
/// How long the service manager should expect a stop to take.
fn stop_wait(command: &Top) -> Duration {
    match command {
        Top::Daemon { config, .. } => config
            .clone()
            .map_or_else(vu1ctl::sensors::config::default_path, Ok)
            .and_then(|path| vu1ctl::server::config::Config::load(&path))
            .map_or_else(
                |_| vu1ctl::server::config::Config::default().shutdown_timeout,
                |config| config.shutdown_timeout,
            ),
        _ => Duration::from_secs(10),
    }
}
fn main() -> ExitCode {
    vu1ctl::completion::complete(Cli::command);
    let mut cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(parse) => {
            let informational = matches!(
                parse.kind(),
                clap::error::ErrorKind::DisplayHelp
                    | clap::error::ErrorKind::DisplayVersion
            );
            let _ = parse.print();
            if !informational && std::env::args_os().any(|arg| arg == "--json")
            {
                println!(
                    "{}",
                    json!({"error":error("validation",parse.to_string())})
                );
            }
            return if informational {
                ExitCode::SUCCESS
            }
            else {
                ExitCode::from(2)
            };
        }
    };
    // Registration, like callbacks above, must not initialize logging.
    if matches!(cli.command, Top::Completions { .. }) {
        return ExitCode::from(execute(cli, None));
    }
    // `run` is `sensors run`: everything past parsing sees only the latter.
    cli.command = match cli.command {
        Top::Run(args) => Top::Sensors(args.into()),
        command => command,
    };
    let json = cli.json;
    // Diagnostics only on stderr, e.g. RUST_LOG=vu1ctl::serial=debug prints every serial line.
    // Long-running services log their lifecycle by default.
    let service = matches!(
        &cli.command,
        Top::Daemon { .. }
            | Top::Demo { .. }
            | Top::Sensors(SensorsArgs {
                command: SensorsCommand::Run(RunOptions { once: false, .. }),
                ..
            })
    );
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| {
            tracing_subscriber::EnvFilter::new(if service {
                "info".to_owned()
            }
            else {
                format!(
                    "warn,{}=info",
                    vu1ctl::serial::controller::PROGRESS_LOG
                )
            })
        })
        .add_directive(
            format!("{}=info", vu1ctl::sensors::DEBUG_LOG)
                .parse()
                .expect("the dial debug log directive is valid"),
        );
    match &cli.log_file {
        Some(path) => match vu1ctl::log_file::open(path) {
            Ok(file) => tracing_subscriber::fmt()
                .with_writer(std::sync::Mutex::new(file))
                .with_ansi(false)
                .with_env_filter(filter)
                .init(),
            Err(e) => {
                return ExitCode::from(fail(
                    &error(
                        "configuration",
                        format!("--log-file {}: {e}", path.display()),
                    ),
                    json,
                ));
            }
        },
        None => tracing_subscriber::fmt()
            .with_writer(io::stderr)
            .with_env_filter(filter)
            .init(),
    }
    let Some(name) = cli.service.clone()
    else {
        return ExitCode::from(execute(cli, None));
    };
    let serviceable = matches!(
        &cli.command,
        Top::Daemon { .. }
            | Top::Sensors(SensorsArgs {
                command: SensorsCommand::Run(RunOptions { once: false, .. }),
                ..
            })
    );
    if !serviceable {
        return ExitCode::from(fail(
            &error(
                "validation",
                "--service applies only to `daemon` and `sensors run`",
            ),
            json,
        ));
    }
    SERVICE_RUN.store(true, Ordering::Relaxed);
    let stop = match Stop::install() {
        Ok(stop) => stop,
        Err(e) => {
            return ExitCode::from(fail(
                &error("signal", format!("signal setup: {e}")),
                json,
            ));
        }
    };
    let wait = stop_wait(&cli.command);
    let body_stop = stop.clone();
    let result = vu1ctl::os::host().run(
        &name,
        &stop,
        wait,
        Box::new(move || execute(cli, Some(body_stop))),
    );
    match result {
        Ok(code) => ExitCode::from(code),
        Err(error) => ExitCode::from(fail(&error, json)),
    }
}
/// Runs the parsed command; `stop` is the installed stop when a service
/// manager runs it, else commands that need one install it here.
fn execute(
    mut cli: Cli,
    stop: Option<Stop>,
) -> u8 {
    let json = cli.json;
    // Checked here, not by clap: clap misses conflicts between globals given at different subcommand levels.
    if cli.persist && cli.forget {
        return fail(
            &error("validation", "--persist cannot be combined with --forget"),
            json,
        );
    }
    if cli.forget
        && let Err(error) = forgettable(&cli.command)
    {
        return fail(&error, json);
    }
    if cli.auto_serial && cli.target.is_some() {
        return fail(
            &error(
                "validation",
                "--auto-serial cannot be combined with --target",
            ),
            json,
        );
    }
    if (cli.target.is_some() || cli.auto_serial) && !uses_target(&cli.command) {
        return fail(
            &error(
                "validation",
                "--target/--auto-serial do not apply to this command",
            ),
            json,
        );
    }
    // `auto_serial = true` in the [daemon] table of the vu1.toml the command
    // reads makes -a the default of commands given neither -t nor -a.
    // Without a config directory there is no file.
    if !cli.auto_serial
        && cli.target.is_none()
        && !cli.forget
        && uses_target(&cli.command)
        && let Ok(path) = command_config(&cli)
    {
        match vu1ctl::server::config::Config::auto_serial_default(&path) {
            Ok(auto) => cli.auto_serial = auto,
            Err(error) => return fail(&error, json),
        }
    }
    // Pure output: no target resolution, signal handlers or hardware access.
    if let Top::Completions { shell } = cli.command {
        return match vu1ctl::completion::generate(shell, &mut io::stdout()) {
            Ok(()) => 0,
            Err(e) => {
                fail(&error("io", format!("completion script: {e}")), json)
            }
        };
    }
    // Service registration: no target, signal handlers or dial traffic.
    match &cli.command {
        Top::Install {
            scope,
            serial_port,
            with_pawnio,
            insecure,
            pawnio_version,
            pawnio_sha,
            pawnio_modules_version,
            pawnio_modules_sha,
        } => {
            return report(
                vu1ctl::os::host().install(&vu1ctl::install::Options {
                    scope: *scope,
                    serial_port: serial_port.clone(),
                    with_pawnio: *with_pawnio,
                    insecure: *insecure,
                    pawnio_version: pawnio_version.clone(),
                    pawnio_sha: pawnio_sha.clone(),
                    pawnio_modules_version: pawnio_modules_version.clone(),
                    pawnio_modules_sha: pawnio_modules_sha.clone(),
                }),
                json,
            );
        }
        Top::Uninstall => {
            return report(vu1ctl::os::host().uninstall(), json);
        }
        Top::Service(ServiceCommand::Logs { lines, follow }) => {
            return service_logs(*lines, *follow, json);
        }
        Top::Service(command) => return report(service(command), json),
        _ => {}
    }
    let stop = match stop.map_or_else(Stop::install, Ok) {
        Ok(stop) => stop,
        Err(e) => {
            eprintln!("signal setup: {e}");
            return 3;
        }
    };
    let result = match cli.command {
        // The daemon owns the hub through its config.
        Top::Daemon {
            config,
            state_dir,
            provision_timeout,
        } => {
            return match vu1ctl::server::daemon::run(
                config,
                state_dir,
                provision_timeout,
                &stop,
            ) {
                Ok(()) => 0,
                Err(error) => fail(&error, json),
            };
        }
        Top::Sensors(args) => {
            let (target, auto) = (cli.target, cli.auto_serial);
            sensors::execute(
                args,
                || {
                    if auto {
                        Target::auto_serial()
                    }
                    else {
                        Target::parse(target.as_deref())
                    }
                },
                cli.timeout,
                stop.flag(),
            )
        }
        Top::Demo { duration } => {
            let target = if cli.auto_serial {
                Target::auto_serial()
            }
            else {
                Target::parse(cli.target.as_deref())
            };
            target.and_then(|target| {
                demo::run(target, cli.timeout, duration, stop.flag())
            })
        }
        _ => run(cli, stop.flag().clone()),
    };
    report(result, json)
}
/// Prints a command's result as JSON or for people; returns the exit code.
fn report(
    result: Result<Value, RpcError>,
    json: bool,
) -> u8 {
    match result {
        Ok(result) => {
            if json {
                println!("{result}");
            }
            else {
                human(&result);
            }
            0
        }
        Err(error) => fail(&error, json),
    }
}
