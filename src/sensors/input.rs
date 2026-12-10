//! What a dial reads: a sensor from the configured source, or a number from a
//! command's output or a file's content, read whole each tick. With the
//! `source_json` feature, a jq filter can reduce JSON output to that number.
use std::io::{
    self,
    Read,
};
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;
use std::{
    fmt,
    fs,
};

use super::binding::SensorValue;
use super::cpu::Cpus;
use super::network::Network;
use super::preset::Preset;
use super::reading::SensorId;
use crate::control::error::CommandError;
use crate::process::{
    self,
    MAX_OUTPUT,
};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Input {
    /// Read through the configured sensor source.
    Sensor(SensorId),
    /// Read on its own each tick.
    External(External),
    /// An interface's throughput since the previous tick.
    Network(Network),
    /// The utilisation of all logical CPUs since the previous tick.
    Cpu(Cpus),
    /// Whatever the preset finds on this machine, looked up when first read.
    Detected(Preset),
}
impl Input {
    pub fn sensor(&self) -> Option<&SensorId> {
        match self {
            Self::Sensor(id) => Some(id),
            _ => None,
        }
    }
    /// Whether reading it may run a command: a command, or a preset input that
    /// may detect one.
    pub fn may_run_command(&self) -> bool {
        match self {
            Self::External(external) => {
                matches!(external.origin, Origin::Command(_))
            }
            Self::Detected(preset) => preset.may_run_command(),
            Self::Sensor(_) | Self::Network(_) | Self::Cpu(_) => false,
        }
    }
    /// The jq filter of a command or file input.
    pub fn filter(&self) -> Option<&str> {
        match self {
            Self::External(external) => external.filter(),
            _ => None,
        }
    }
}
impl fmt::Display for Input {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        match self {
            Self::Sensor(id) => write!(f, "sensor {id}"),
            Self::External(external) => external.fmt(f),
            Self::Network(network) => network.fmt(f),
            Self::Cpu(cpus) => cpus.fmt(f),
            Self::Detected(preset) => {
                write!(f, "the detected {}", preset.what())
            }
        }
    }
}

/// What a debugged read saw, logged with its reading.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Trace {
    /// The command's output or the file's content: what a jq filter receives.
    pub output: Option<String>,
    /// The jq filter's first output, the only one used.
    pub jq: Option<String>,
}

/// A command or file whose output holds the reading.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct External {
    origin: Origin,
    format: Format,
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Origin {
    /// Program and its arguments, run without a shell.
    Command(Vec<String>),
    File(PathBuf),
}
impl External {
    /// `argv` is the program followed by its arguments; `filter` is a jq filter
    /// for JSON output, or None for output that is a number.
    pub fn command(
        argv: Vec<String>,
        filter: Option<String>,
    ) -> Result<Self, CommandError> {
        if argv.first().is_none_or(String::is_empty) {
            return Err(CommandError::validation("a command needs a program"));
        }
        Ok(Self {
            origin: Origin::Command(argv),
            format: Format::new(filter)?,
        })
    }
    pub fn file(
        path: PathBuf,
        filter: Option<String>,
    ) -> Result<Self, CommandError> {
        if path.as_os_str().is_empty() {
            return Err(CommandError::validation("a file input needs a path"));
        }
        Ok(Self {
            origin: Origin::File(path),
            format: Format::new(filter)?,
        })
    }
    pub fn origin(&self) -> &Origin {
        &self.origin
    }
    /// The jq filter, for JSON output.
    pub fn filter(&self) -> Option<&str> {
        self.format.filter()
    }
    /// Runs the command (killed past `timeout`) or reads the file, and parses the reading.
    /// With a `trace`, records the output and the jq filter's first output.
    pub fn read(
        &self,
        timeout: Duration,
        trace: Option<&mut Trace>,
    ) -> Result<SensorValue, String> {
        let bytes = match &self.origin {
            Origin::Command(argv) => {
                let mut command = Command::new(&argv[0]);
                command.args(&argv[1..]);
                process::capture(command, timeout, |error| {
                    CommandError::new(
                        "sensor_source",
                        match error.kind() {
                            io::ErrorKind::NotFound => {
                                format!("program `{}` not found", argv[0])
                            }
                            _ => format!("cannot run `{}`: {error}", argv[0]),
                        },
                    )
                })
                .map_err(|error| error.message)?
            }
            Origin::File(path) => read_capped(path)
                .map_err(|error| format!("{}: {error}", path.display()))?,
        };
        let jq = trace.map(|trace| {
            trace.output = Some(String::from_utf8_lossy(&bytes).into_owned());
            &mut trace.jq
        });
        self.format
            .read(&bytes, jq)
            .map_err(|error| format!("{self}: {error}"))
    }
}
impl fmt::Display for External {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        match &self.origin {
            Origin::Command(argv) => write!(f, "command `{}`", argv.join(" ")),
            Origin::File(path) => write!(f, "file {}", path.display()),
        }
    }
}

/// At most `MAX_OUTPUT` bytes of `path`.
fn read_capped(path: &std::path::Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_OUTPUT as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_OUTPUT {
        return Err(io::Error::other(format!(
            "longer than {MAX_OUTPUT} bytes"
        )));
    }
    Ok(bytes)
}

/// How the output becomes a reading.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Format {
    /// The whole output, surrounding whitespace aside, parsed as a Rust `f64`.
    Number,
    #[cfg(feature = "source_json")]
    /// JSON reduced to a number by the filter's first output.
    Json(json::Filter),
}
impl Format {
    fn new(filter: Option<String>) -> Result<Self, CommandError> {
        match filter {
            None => Ok(Self::Number),
            #[cfg(feature = "source_json")]
            Some(text) => json::Filter::new(text)
                .map(Self::Json)
                .map_err(CommandError::validation),
            #[cfg(not(feature = "source_json"))]
            Some(_) => Err(CommandError::validation(
                "jq filters need vu1ctl built with the source_json feature",
            )),
        }
    }
    fn filter(&self) -> Option<&str> {
        match self {
            Self::Number => None,
            #[cfg(feature = "source_json")]
            Self::Json(filter) => Some(filter.text()),
        }
    }
    fn read(
        &self,
        bytes: &[u8],
        _jq: Option<&mut Option<String>>,
    ) -> Result<SensorValue, String> {
        let number = match self {
            Self::Number => {
                let text = String::from_utf8_lossy(bytes);
                let text = text.trim();
                text.parse::<f64>().map_err(|_| {
                    format!("`{}` is not a number", excerpt(text))
                })?
            }
            #[cfg(feature = "source_json")]
            Self::Json(filter) => filter.number(bytes, _jq)?,
        };
        SensorValue::try_make(number)
            .map_err(|_| format!("{number} is not a finite number"))
    }
}

/// `text` cut to a length that keeps log lines readable.
fn excerpt(text: &str) -> String {
    const LIMIT: usize = 40;
    match text.char_indices().nth(LIMIT) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

#[cfg(feature = "source_json")]
mod json {
    use std::cmp::Ordering;
    use std::fmt;
    use std::rc::Rc;

    use jaq_core::data::JustLut;
    use jaq_core::load::{
        self,
        Arena,
        File,
        Loader,
    };
    use jaq_core::{
        Compiler,
        Ctx,
        Native,
        Vars,
        compile,
        unwrap_valr,
    };
    use jaq_json::{
        Val,
        read,
    };
    use jaq_std::ValT;

    use super::excerpt;

    type Data = JustLut<Val>;

    /// A compiled jq filter, compared by its text.
    #[derive(Clone)]
    pub struct Filter {
        text: String,
        compiled: Rc<compile::Filter<Native<Data>>>,
    }
    impl Filter {
        pub fn new(text: String) -> Result<Self, String> {
            let defs = jaq_core::defs()
                .chain(jaq_std::defs())
                .chain(jaq_json::defs());
            let funs = jaq_core::funs()
                .chain(jaq_std::funs())
                .chain(jaq_json::funs());
            let arena = Arena::default();
            let modules = Loader::new(defs)
                .load(
                    &arena,
                    File {
                        code: text.as_str(),
                        path: (),
                    },
                )
                .map_err(|errors| {
                    let reasons: Vec<String> = errors
                        .into_iter()
                        .flat_map(|(_, error)| load_reasons(error))
                        .collect();
                    format!(
                        "jq filter `{text}` is invalid: {}",
                        reasons.join("; ")
                    )
                })?;
            let compiled = Compiler::default()
                .with_funs(funs)
                .compile(modules)
                .map_err(|errors| {
                    let reasons: Vec<String> = errors
                        .into_iter()
                        .flat_map(|(_, undefined)| undefined)
                        .map(|(name, kind)| {
                            format!("undefined {} `{name}`", kind.as_str())
                        })
                        .collect();
                    format!(
                        "jq filter `{text}` is invalid: {}",
                        reasons.join("; ")
                    )
                })?;
            Ok(Self {
                text,
                compiled: Rc::new(compiled),
            })
        }
        pub fn text(&self) -> &str {
            &self.text
        }
        /// The filter's first output on `bytes` parsed as one JSON value; `jq`
        /// receives that output as text.
        pub fn number(
            &self,
            bytes: &[u8],
            jq: Option<&mut Option<String>>,
        ) -> Result<f64, String> {
            let input = read::parse_single(bytes)
                .map_err(|error| format!("output is not JSON: {error}"))?;
            let ctx = Ctx::<Data>::new(&self.compiled.lut, Vars::new([]));
            let first =
                self.compiled.id.run((ctx, input)).map(unwrap_valr).next();
            let text = &self.text;
            if let (Some(jq), Some(Ok(value))) = (jq, &first) {
                *jq = Some(value.to_string());
            }
            match first {
                None => Err(format!("jq filter `{text}` gave nothing")),
                Some(Err(error)) => {
                    Err(format!("jq filter `{text}` failed: {error}"))
                }
                Some(Ok(value)) => value.as_f64().ok_or_else(|| {
                    format!(
                        "jq filter `{text}` gave {}, not a number",
                        excerpt(&value.to_string())
                    )
                }),
            }
        }
    }
    fn load_reasons(error: load::Error<&str>) -> Vec<String> {
        // What follows the error position: the rest of the filter.
        let at = |rest: &str| match rest.trim_start() {
            "" => "at the end".to_owned(),
            rest => format!("at `{}`", excerpt(rest)),
        };
        match error {
            load::Error::Io(errors) => errors
                .into_iter()
                .map(|(path, message)| format!("{path}: {message}"))
                .collect(),
            load::Error::Lex(errors) => errors
                .into_iter()
                .map(|(expected, rest)| {
                    format!("expected {} {}", expected.as_str(), at(rest))
                })
                .collect(),
            load::Error::Parse(errors) => errors
                .into_iter()
                .map(|(expected, rest)| {
                    format!("expected {} {}", expected.as_str(), at(rest))
                })
                .collect(),
        }
    }
    impl fmt::Debug for Filter {
        fn fmt(
            &self,
            f: &mut fmt::Formatter<'_>,
        ) -> fmt::Result {
            f.debug_tuple("Filter").field(&self.text).finish()
        }
    }
    impl PartialEq for Filter {
        fn eq(
            &self,
            other: &Self,
        ) -> bool {
            self.text == other.text
        }
    }
    impl Eq for Filter {}
    impl PartialOrd for Filter {
        fn partial_cmp(
            &self,
            other: &Self,
        ) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }
    impl Ord for Filter {
        fn cmp(
            &self,
            other: &Self,
        ) -> Ordering {
            self.text.cmp(&other.text)
        }
    }
}
