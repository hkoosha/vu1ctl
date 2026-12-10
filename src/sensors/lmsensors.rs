//! `sensors -j` output: a parser for its restricted, not-quite-JSON grammar.
//! The Linux host runs the program.
use super::binding::SensorValue;
use super::reading::{
    ChipName,
    Reading,
    SensorId,
    SubfeatureName,
    describe,
};
use crate::control::error::CommandError;

fn source_error(message: impl Into<String>) -> CommandError {
    CommandError::new("sensor_source", message)
}

/// Parse `sensors -j` output (lm-sensors `do_a_json_print`/`print_chip_json`):
/// `{"CHIP":{"Adapter":"…","LABEL":{"SUBFEATURE":VALUE,…},…},…}` where labels are printed
/// unescaped and may repeat, and values are printf `%f` numbers (`nan`, `-nan`, `inf`) or a bare `NaN`
/// for unreadable subfeatures. Readings come out in source order; unknown subfeatures are skipped.
pub fn parse(output: &[u8]) -> Result<Vec<Reading>, CommandError> {
    let mut parser = Parser {
        input: output,
        at: 0,
    };
    let root = parser.value(1)?;
    parser.whitespace();
    if parser.at != output.len() {
        return Err(parser.error("trailing data after the top-level object"));
    }
    let Value::Object(chips) = root
    else {
        return Err(source_error(
            "sensors output: top level must be an object",
        ));
    };
    let mut readings = Vec::new();
    for (chip, value) in chips {
        let Value::Object(features) = value
        else {
            return Err(source_error(format!(
                "sensors output: chip {:?} must be an object",
                String::from_utf8_lossy(chip)
            )));
        };
        let chip = std::str::from_utf8(chip)
            .ok()
            .and_then(|chip| ChipName::try_from_str(chip).ok());
        for (label, value) in features {
            let subfeatures = match value {
                Value::String => continue,
                Value::Object(members) => members,
                Value::Number(_) => {
                    return Err(source_error(format!(
                        "sensors output: feature {:?} must be an object",
                        String::from_utf8_lossy(label)
                    )));
                }
            };
            let label = String::from_utf8_lossy(label);
            for (name, value) in subfeatures {
                let Value::Number(value) = value
                else {
                    return Err(source_error(format!(
                        "sensors output: subfeature {:?} must be a number",
                        String::from_utf8_lossy(name)
                    )));
                };
                let (Some(chip), Ok(name)) = (&chip, std::str::from_utf8(name))
                else {
                    continue;
                };
                let Some((name, kind)) = SubfeatureName::recognized(name)
                else {
                    continue;
                };
                let subfeature = describe(&name, kind);
                readings.push(Reading::new(
                    SensorId::from_parts(chip.clone(), name),
                    label.clone().into_owned(),
                    SensorValue::try_make(value).ok(),
                    &subfeature,
                ));
            }
        }
    }
    Ok(readings)
}

/// Strings are only chip-level `"Adapter"` values, which carry nothing a reading needs.
enum Value<'a> {
    String,
    Number(f64),
    Object(Vec<(&'a [u8], Value<'a>)>),
}

const MAX_DEPTH: usize = 3;

struct Parser<'a> {
    input: &'a [u8],
    at: usize,
}
impl<'a> Parser<'a> {
    fn error(
        &self,
        message: &str,
    ) -> CommandError {
        source_error(format!(
            "unparseable sensors output at byte {}: {message}",
            self.at
        ))
    }
    fn whitespace(&mut self) {
        while self
            .input
            .get(self.at)
            .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
        {
            self.at += 1;
        }
    }
    fn expect(
        &mut self,
        byte: u8,
    ) -> Result<(), CommandError> {
        self.whitespace();
        if self.input.get(self.at) != Some(&byte) {
            return Err(self.error(&format!("expected '{}'", byte as char)));
        }
        self.at += 1;
        Ok(())
    }
    fn value(
        &mut self,
        depth: usize,
    ) -> Result<Value<'a>, CommandError> {
        self.whitespace();
        match self.input.get(self.at) {
            Some(b'{') if depth > MAX_DEPTH => {
                Err(self.error("objects nested too deeply"))
            }
            Some(b'{') => self.object(depth),
            Some(b'"') => self.string().map(|_| Value::String),
            Some(_) => self.number().map(Value::Number),
            None => Err(self.error("unexpected end of output")),
        }
    }
    fn object(
        &mut self,
        depth: usize,
    ) -> Result<Value<'a>, CommandError> {
        self.expect(b'{')?;
        let mut members = Vec::new();
        self.whitespace();
        if self.input.get(self.at) == Some(&b'}') {
            self.at += 1;
            return Ok(Value::Object(members));
        }
        loop {
            self.whitespace();
            if self.input.get(self.at) != Some(&b'"') {
                return Err(self.error("expected a key string"));
            }
            let key = self.string()?;
            self.expect(b':')?;
            members.push((key, self.value(depth + 1)?));
            self.whitespace();
            match self.input.get(self.at) {
                Some(b',') => self.at += 1,
                Some(b'}') => {
                    self.at += 1;
                    return Ok(Value::Object(members));
                }
                _ => return Err(self.error("expected ',' or '}'")),
            }
        }
    }
    /// No escape processing: sensors prints labels verbatim, so a string ends at the next '"'.
    fn string(&mut self) -> Result<&'a [u8], CommandError> {
        self.at += 1;
        let length = self.input[self.at..]
            .iter()
            .position(|&b| b == b'"')
            .ok_or_else(|| self.error("unterminated string"))?;
        let text = &self.input[self.at..self.at + length];
        self.at += length + 1;
        Ok(text)
    }
    fn number(&mut self) -> Result<f64, CommandError> {
        let start = self.at;
        let length = self.input[start..]
            .iter()
            .take_while(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')
            })
            .count();
        let token = std::str::from_utf8(&self.input[start..start + length])
            .expect("ASCII token");
        let (negative, magnitude) = match token.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, token),
        };
        let value = match magnitude {
            "nan" | "NaN" => f64::NAN,
            "inf" | "infinity" | "INF" | "Infinity" => {
                if negative {
                    f64::NEG_INFINITY
                }
                else {
                    f64::INFINITY
                }
            }
            _ if decimal(magnitude) => {
                token.parse().map_err(|_| self.error("invalid number"))?
            }
            _ => return Err(self.error(&format!("invalid value {token:?}"))),
        };
        self.at += length;
        Ok(value)
    }
}
/// `digits[.digits][e[+-]digits]` or `.digits…`, as printf `%f`/`%g` writes them.
fn decimal(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut at = 0;
    let digits = |at: &mut usize| {
        let start = *at;
        while bytes.get(*at).is_some_and(u8::is_ascii_digit) {
            *at += 1;
        }
        *at - start
    };
    let mut mantissa = digits(&mut at);
    if bytes.get(at) == Some(&b'.') {
        at += 1;
        mantissa += digits(&mut at);
    }
    if mantissa == 0 {
        return false;
    }
    if matches!(bytes.get(at), Some(b'e' | b'E')) {
        at += 1;
        if matches!(bytes.get(at), Some(b'+' | b'-')) {
            at += 1;
        }
        if digits(&mut at) == 0 {
            return false;
        }
    }
    at == bytes.len()
}
