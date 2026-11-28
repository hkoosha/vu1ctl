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
use crate::process::{
    self,
    MAX_OUTPUT,
};
use crate::server::rpc::RpcError;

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
    ) -> Result<Self, RpcError> {
        if argv.first().is_none_or(String::is_empty) {
            return Err(RpcError::validation("a command needs a program"));
        }
        Ok(Self {
            origin: Origin::Command(argv),
            format: Format::new(filter)?,
        })
    }
    pub fn file(
        path: PathBuf,
        filter: Option<String>,
    ) -> Result<Self, RpcError> {
        if path.as_os_str().is_empty() {
            return Err(RpcError::validation("a file input needs a path"));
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
    /// With `debug`, logs the raw output, filter and first jq result.
    pub fn read(
        &self,
        timeout: Duration,
        debug: bool,
    ) -> Result<SensorValue, String> {
        let bytes = match &self.origin {
            Origin::Command(argv) => {
                let mut command = Command::new(&argv[0]);
                command.args(&argv[1..]);
                process::capture(command, timeout, |error| {
                    RpcError::new(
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
        if debug {
            tracing::info!(target: super::DEBUG_LOG, input = %self, output = ?String::from_utf8_lossy(&bytes), filter = ?self.filter(), "external input output");
        }
        self.format
            .read(&bytes, debug)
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
    fn new(filter: Option<String>) -> Result<Self, RpcError> {
        match filter {
            None => Ok(Self::Number),
            #[cfg(feature = "source_json")]
            Some(text) => json::Filter::new(text)
                .map(Self::Json)
                .map_err(RpcError::validation),
            #[cfg(not(feature = "source_json"))]
            Some(_) => Err(RpcError::validation(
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
        _debug: bool,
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
            Self::Json(filter) => filter.number(bytes, _debug)?,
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
        /// The filter's first output on `bytes` parsed as one JSON value.
        pub fn number(
            &self,
            bytes: &[u8],
            debug: bool,
        ) -> Result<f64, String> {
            let input = read::parse_single(bytes)
                .map_err(|error| format!("output is not JSON: {error}"))?;
            let ctx = Ctx::<Data>::new(&self.compiled.lut, Vars::new([]));
            let first =
                self.compiled.id.run((ctx, input)).map(unwrap_valr).next();
            let text = &self.text;
            if debug {
                match &first {
                    Some(Ok(value)) => {
                        tracing::info!(target: super::super::DEBUG_LOG, filter = text, output = %value, "jq first output (only this output is used)");
                    }
                    Some(Err(error)) => {
                        tracing::info!(target: super::super::DEBUG_LOG, filter = text, error = %error, "jq evaluation failed");
                    }
                    None => {
                        tracing::info!(target: super::super::DEBUG_LOG, filter = text, "jq produced no output");
                    }
                }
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
