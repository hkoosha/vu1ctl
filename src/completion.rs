//! Live shell completion, using the same command tree to find config overrides.
use std::collections::BTreeSet;
use std::ffi::{
    OsStr,
    OsString,
};
use std::io;
use std::path::{
    Path,
    PathBuf,
};
use std::sync::Arc;

use clap::builder::{
    ArgExt,
    OsStringValueParser,
};
use clap_complete::{
    ArgValueCompleter,
    CompletionCandidate,
};

use crate::args::COLORS;
use crate::sensors::config::{
    self,
    Config,
};
use crate::sensors::matching::DialMatch;

/// The private shell callback switch; checked before CLI parsing or logging.
pub const ENV: &str = "_VU1CTL_COMPLETE";

/// Handle shell requests before parsing, without work on ordinary invocations.
pub fn complete(factory: impl Fn() -> clap::Command) {
    let Some(shell) =
        std::env::var_os(ENV).filter(|value| !value.is_empty() && value != "0")
    else {
        return;
    };
    let mut args: Vec<_> = std::env::args_os().collect();
    if let Some(start) = args
        .iter()
        .position(|arg| arg == "--")
        .map(|index| index + 1)
    {
        let words = &mut args[start..];
        let index = if shell == "fish" || shell == "powershell" {
            words.len().saturating_sub(1)
        }
        else {
            std::env::var("_CLAP_COMPLETE_INDEX")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(0)
        };
        let mut command = factory();
        command.build();
        protect_values(&command, words, index);
    }
    let current_dir = std::env::current_dir().ok();
    if clap_complete::CompleteEnv::with_factory(|| command(factory()))
        .var(ENV)
        .try_complete(args, current_dir.as_deref())
        .unwrap_or_else(|error| error.exit())
    {
        std::process::exit(0);
    }
}

// clap_complete 4.6.12 recognizes subcommands before consuming option values
// or honoring `--`. Mask only previously consumed values in its private argv;
// the cursor, real arguments, config selection and current prefix stay intact.
fn protect_values(
    command: &clap::Command,
    args: &mut [OsString],
    index: usize,
) {
    let mut command = command;
    let mut pending: Option<(&clap::Arg, usize)> = None;
    let mut escaped = false;
    for value in args.iter_mut().take(index).skip(1) {
        let text = value.to_str();
        let hyphen =
            text.is_some_and(|text| text.starts_with('-') && text != "-");
        if let Some((option, count)) = pending.take() {
            let range = option.get_num_args().expect("built command");
            let takes_value = !hyphen
                || option.is_allow_hyphen_values_set()
                || (option.is_allow_negative_numbers_set()
                    && text.is_some_and(|text| text.parse::<f64>().is_ok()));
            let subcommand_wins = count >= range.min_values()
                && command.is_subcommand_precedence_over_arg_set()
                && text
                    .and_then(|text| command.find_subcommand(text))
                    .is_some();
            if takes_value && !subcommand_wins {
                if text
                    .and_then(|text| command.find_subcommand(text))
                    .is_some()
                {
                    value.clear();
                }
                if count + 1 < range.max_values() {
                    pending = Some((option, count + 1));
                }
                continue;
            }
        }
        if escaped {
            value.clear();
            continue;
        }
        let Some(text) = text
        else {
            continue;
        };
        if text == "--" {
            escaped = true;
        }
        else if let Some(long) = text.strip_prefix("--") {
            let (name, supplied) = long
                .split_once('=')
                .map_or((long, 0), |(name, _)| (name, 1));
            if let Some(option) = command
                .get_arguments()
                .find(|arg| arg.get_long() == Some(name))
                && option.get_num_args().expect("built command").max_values()
                    > supplied
            {
                pending = Some((option, supplied));
            }
        }
        else if let Some(short) = text.strip_prefix('-') {
            let mut flags = short.chars().peekable();
            while let Some(flag) = flags.next() {
                if let Some(option) = command
                    .get_arguments()
                    .find(|arg| arg.get_short() == Some(flag))
                {
                    let range = option.get_num_args().expect("built command");
                    if range.takes_values() {
                        let supplied = usize::from(flags.peek().is_some());
                        if range.max_values() > supplied {
                            pending = Some((option, supplied));
                        }
                        break;
                    }
                }
            }
        }
        else if let Some(next) = command.find_subcommand(text) {
            command = next;
        }
    }
}

/// UID-taking positions, without changing their value parsers or validation.
#[derive(Clone, Copy, Debug)]
pub enum UidCompletion {
    Uid,
    UidOrColor,
    /// A configured dial: the UID or the name of a `[[dial]]` entry.
    Dial,
}
impl ArgExt for UidCompletion {}

/// Add lazy UID completers to the annotated arguments for this shell request.
pub fn command(command: clap::Command) -> clap::Command {
    let args: Vec<_> = std::env::args_os()
        .skip_while(|arg| arg != "--")
        .skip(1)
        .collect();
    let path = if args.is_empty() {
        config::default_path().ok()
    }
    else {
        config_path(command.clone(), &args)
    }
    .map(Arc::new);
    attach(command, &path)
}

fn attach(
    command: clap::Command,
    path: &Option<Arc<PathBuf>>,
) -> clap::Command {
    command
        .mut_args(|arg| {
            let Some(kind) = arg.get::<UidCompletion>().copied()
            else {
                return arg;
            };
            let path = path.clone();
            arg.add(ArgValueCompleter::new(move |current: &OsStr| {
                candidates(current, path.as_deref().map(PathBuf::as_path), kind)
            }))
        })
        .mut_subcommands(|command| attach(command, path))
}

// Incomplete UIDs and other values must not stop clap before a config override
// later in the command line. Keep option arity, escaping and subcommand scope,
// but parse values as OS strings in this private copy of the command tree.
fn raw_values(command: clap::Command) -> clap::Command {
    command
        .mut_args(|arg| {
            if arg.get_action().takes_values() {
                arg.value_parser(OsStringValueParser::new())
            }
            else {
                arg
            }
        })
        .mut_subcommands(raw_values)
}

fn config_path(
    command: clap::Command,
    args: &[OsString],
) -> Option<PathBuf> {
    let matches = raw_values(command)
        .ignore_errors(true)
        .try_get_matches_from(args)
        .ok();
    let explicit = matches.as_ref().and_then(|matches| {
        if let Some(sensors) = matches.subcommand_matches("sensors") {
            sensors.get_one::<OsString>("config")
        }
        else {
            matches.get_one::<OsString>("sensors_config")
        }
    });
    explicit
        .map(PathBuf::from)
        .or_else(|| config::default_path().ok())
}

fn candidates(
    current: &OsStr,
    path: Option<&Path>,
    kind: UidCompletion,
) -> Vec<CompletionCandidate> {
    let Some(current) = current.to_str()
    else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    if let Some(config) = path.and_then(|path| Config::load(path).ok()) {
        // UIDs the entries and [uids] name, and the names of both.
        let uids: BTreeSet<String> = config
            .dials
            .iter()
            .map(|dial| &dial.uid)
            .chain(config.uids.values())
            .filter_map(|target| match target {
                DialMatch::Uid(uid) => Some(uid.to_string()),
                DialMatch::Glob(_) => None,
            })
            .collect();
        if current.len() <= 24
            && current.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            for uid in uids {
                if uid[..current.len()].eq_ignore_ascii_case(current) {
                    candidates.push(CompletionCandidate::new(uid));
                }
            }
        }
        if matches!(kind, UidCompletion::Dial) {
            let names: BTreeSet<&str> = config
                .dials
                .iter()
                .map(|dial| dial.name.as_str())
                .chain(config.uids.keys().map(|name| name.as_str()))
                .collect();
            for name in names {
                if name.starts_with(current) {
                    candidates.push(CompletionCandidate::new(name));
                }
            }
        }
    }
    if matches!(kind, UidCompletion::UidOrColor) {
        candidates.extend(
            COLORS
                .iter()
                .filter(|(name, _)| name.starts_with(current))
                .map(|(name, _)| CompletionCandidate::new(*name)),
        );
    }
    candidates
}

/// Generate live registration code for every supported shell.
/// The installed binary must remain on PATH as `vu1ctl`.
pub fn generate(
    shell: clap_complete::Shell,
    out: &mut dyn io::Write,
) -> io::Result<()> {
    let shells = clap_complete::env::Shells::builtins();
    let name = shell.to_string();
    let shell = shells.completer(&name).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "unsupported completion shell",
        )
    })?;
    shell.write_registration(ENV, "vu1ctl", "vu1ctl", "vu1ctl", out)
}
