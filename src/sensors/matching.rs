//! Names that stand for one or more things: `*` globs over dial UIDs and
//! network interfaces, the `uid` of a `[[dial]]` entry (a UID or a glob), its
//! `name`, and how the command line names a dial: by either.
use std::fmt;
use std::str::FromStr;

use serde::{
    Deserialize,
    Serialize,
};

use crate::serial::device::DialUid;

/// Whether `text` matches `pattern`, in which `*` stands for any run of
/// characters (none included) and every other character for itself.
pub fn glob_matches(
    pattern: &str,
    text: &str,
) -> bool {
    let pattern = pattern.as_bytes();
    let text = text.as_bytes();
    // The last `*` seen and the text position it was tried from: on a
    // mismatch it takes one more character.
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && pattern[p] == b'*' {
            star = Some((p, t));
            p += 1;
        }
        else if p < pattern.len() && pattern[p] == text[t] {
            p += 1;
            t += 1;
        }
        else if let Some((at, from)) = star {
            p = at + 1;
            t = from + 1;
            star = Some((at, from + 1));
        }
        else {
            return false;
        }
    }
    pattern[p..].iter().all(|&byte| byte == b'*')
}

/// Whether `name` is a glob rather than a name of its own.
pub fn is_glob(name: &str) -> bool {
    name.contains('*')
}

/// A pattern over dial UIDs: hex digits and at least one `*`, which stands
/// for any run of hex digits; kept in lowercase, as UIDs are written.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UidGlob(String);
impl UidGlob {
    pub fn as_str(&self) -> &str {
        &self.0
    }
    pub fn matches(
        &self,
        uid: DialUid,
    ) -> bool {
        glob_matches(&self.0, &uid.to_string())
    }
}
impl FromStr for UidGlob {
    type Err = String;
    fn from_str(text: &str) -> Result<Self, String> {
        let digits = text.bytes().filter(|&byte| byte != b'*').count();
        if !is_glob(text)
            || !text
                .bytes()
                .all(|byte| byte == b'*' || byte.is_ascii_hexdigit())
            || digits > 24
        {
            return Err(format!(
                "{text:?} is not a UID pattern: hex digits and `*`, at most 24 digits"
            ));
        }
        Ok(Self(text.to_ascii_lowercase()))
    }
}

/// A dial entry's name: a lowercase letter or `_`, then lowercase letters,
/// digits and `_`, at most 32 characters; never 24 hex digits, which name a
/// dial by its UID.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EntryName(String);
impl EntryName {
    const MAX: usize = 32;
    /// The name an entry created for dial `uid` takes: `dial_` and the UID.
    pub fn of_uid(uid: DialUid) -> Self {
        Self(format!("dial_{uid}"))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl FromStr for EntryName {
    type Err = String;
    fn from_str(text: &str) -> Result<Self, String> {
        let mut bytes = text.bytes();
        let valid = text.len() <= Self::MAX
            && bytes.next().is_some_and(|first| {
                first.is_ascii_lowercase() || first == b'_'
            })
            && bytes.all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || byte == b'_'
            });
        if !valid {
            return Err(format!(
                "{text:?} is not a dial name: a lowercase letter or `_`, then lowercase letters, digits and `_`, at most {} characters",
                Self::MAX
            ));
        }
        if text.parse::<DialUid>().is_ok() {
            return Err(format!(
                "{text:?} is not a dial name: it reads as a dial UID"
            ));
        }
        Ok(Self(text.to_owned()))
    }
}
impl fmt::Display for EntryName {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl Serialize for EntryName {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}
impl<'de> Deserialize<'de> for EntryName {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D
    ) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// What a `[[dial]]` entry's `uid` names: one dial by its UID, or a UID
/// pattern the one online dial it matches takes.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DialMatch {
    Uid(DialUid),
    Glob(UidGlob),
}
impl DialMatch {
    /// The UID, when this names one dial by it.
    pub fn uid(&self) -> Option<DialUid> {
        match self {
            Self::Uid(uid) => Some(*uid),
            Self::Glob(_) => None,
        }
    }
    /// Whether this names `uid`, a pattern among them when it matches.
    pub fn matches(
        &self,
        uid: DialUid,
    ) -> bool {
        match self {
            Self::Uid(own) => *own == uid,
            Self::Glob(glob) => glob.matches(uid),
        }
    }
}
impl From<DialUid> for DialMatch {
    fn from(uid: DialUid) -> Self {
        Self::Uid(uid)
    }
}
impl FromStr for DialMatch {
    type Err = String;
    fn from_str(text: &str) -> Result<Self, String> {
        if is_glob(text) {
            return text.parse().map(Self::Glob);
        }
        text.parse().map(Self::Uid).map_err(|_| {
            format!(
                "{text:?} is not a dial: 24 hex digits or a pattern with `*`"
            )
        })
    }
}
impl fmt::Display for DialMatch {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        match self {
            Self::Uid(uid) => uid.fmt(f),
            Self::Glob(glob) => f.write_str(glob.as_str()),
        }
    }
}
impl Serialize for DialMatch {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}
impl<'de> Deserialize<'de> for DialMatch {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D
    ) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// How the command line names a dial entry: by its name, or by the UID or
/// UID pattern its `uid` holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialRef {
    Name(EntryName),
    Match(DialMatch),
}
impl FromStr for DialRef {
    type Err = String;
    fn from_str(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if let Ok(target) = text.parse() {
            return Ok(Self::Match(target));
        }
        text.parse().map(Self::Name).map_err(|_| {
            format!(
                "`{text}` is not a dial: give its name, its 24 hexadecimal characters as `vu1ctl dial list` shows them, or a pattern of them with `*`"
            )
        })
    }
}
impl fmt::Display for DialRef {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        match self {
            Self::Name(name) => name.fmt(f),
            Self::Match(target) => target.fmt(f),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DialMatch,
        DialRef,
        EntryName,
        glob_matches,
    };

    #[test]
    fn stars_match_any_run() {
        for (pattern, text, matches) in [
            ("*", "", true),
            ("*", "eth0", true),
            ("eth*", "eth0", true),
            ("eth*", "wlan0", false),
            ("*0", "eth0", true),
            ("e*h*0", "eth0", true),
            ("e*h*1", "eth0", false),
            ("a*b*c", "aXbYbZc", true),
            ("eth0", "eth0", true),
            ("eth0", "eth01", false),
            ("**", "x", true),
        ] {
            assert_eq!(
                glob_matches(pattern, text),
                matches,
                "{pattern} {text}"
            );
        }
    }

    #[test]
    fn a_dial_is_a_uid_or_a_pattern() {
        let uid = "000102030405060708090a0b";
        let parsed: DialMatch = uid.parse().unwrap();
        assert_eq!(parsed.uid(), Some(uid.parse().unwrap()));
        let glob: DialMatch = "0001*0A0B".parse().unwrap();
        assert_eq!(glob.to_string(), "0001*0a0b");
        assert!(glob.matches(uid.parse().unwrap()));
        assert!(!glob.matches("ff0102030405060708090a0b".parse().unwrap()));
        for bad in [
            "cpu",
            "00*g",
            "0123",
            "*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0",
        ] {
            assert!(bad.parse::<DialMatch>().is_err(), "{bad}");
        }
    }

    #[test]
    fn entry_names_are_lowercase_identifiers_that_are_not_uids() {
        for good in [
            "cpu",
            "_x",
            "gpu_temp_2",
            &"a".repeat(32),
        ] {
            assert_eq!(good.parse::<EntryName>().unwrap().as_str(), good);
        }
        for bad in [
            "",
            "1cpu",
            "Cpu",
            "cpu-1",
            "cpu temp",
            &"a".repeat(33),
            "abcdef0102030405060708ab",
        ] {
            assert!(bad.parse::<EntryName>().is_err(), "{bad}");
        }
    }

    #[test]
    fn the_command_line_names_a_dial_by_uid_pattern_or_name() {
        assert!(matches!(
            "000102030405060708090a0b".parse(),
            Ok(DialRef::Match(DialMatch::Uid(_)))
        ));
        assert!(matches!(
            "00*".parse(),
            Ok(DialRef::Match(DialMatch::Glob(_)))
        ));
        assert!(
            matches!(" cpu ".parse(), Ok(DialRef::Name(name)) if name.as_str() == "cpu")
        );
        assert!("Cpu".parse::<DialRef>().is_err());
    }
}
