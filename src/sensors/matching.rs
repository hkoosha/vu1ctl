//! Names that stand for one or more things: `*` globs over dial UIDs and
//! network interfaces, aliases of dial UIDs, and the `uid` of a `[[dial]]`
//! entry, which may be any of a UID, a glob and an alias.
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

/// An alias of a dial UID or UID pattern: a letter or `_`, then letters,
/// digits and `_`; written `a:NAME` where a dial is named.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AliasName(String);
impl AliasName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl FromStr for AliasName {
    type Err = String;
    fn from_str(text: &str) -> Result<Self, String> {
        let mut chars = text.chars();
        let valid = chars
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid {
            return Err(format!(
                "{text:?} is not an alias name: a letter or `_`, then letters, digits and `_`"
            ));
        }
        Ok(Self(text.to_owned()))
    }
}
impl fmt::Display for AliasName {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl Serialize for AliasName {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}
impl<'de> Deserialize<'de> for AliasName {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D
    ) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// What names the dial of a `[[dial]]` entry: its UID, a UID pattern the one
/// online dial it matches takes, or an alias (`a:NAME`) of either.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DialMatch {
    Uid(DialUid),
    Glob(UidGlob),
    Alias(AliasName),
}
impl DialMatch {
    /// The prefix of an alias.
    pub const ALIAS: &str = "a:";
    /// The UID, when this names one dial by it.
    pub fn uid(&self) -> Option<DialUid> {
        match self {
            Self::Uid(uid) => Some(*uid),
            Self::Glob(_) | Self::Alias(_) => None,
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
            Self::Alias(_) => false,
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
        if let Some(name) = text.strip_prefix(Self::ALIAS) {
            return name.parse().map(Self::Alias);
        }
        if is_glob(text) {
            return text.parse().map(Self::Glob);
        }
        text.parse().map(Self::Uid).map_err(|_| {
            format!(
                "{text:?} is not a dial: 24 hex digits, a pattern with `*`, or a:ALIAS"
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
            Self::Alias(name) => write!(f, "{}{name}", Self::ALIAS),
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

#[cfg(test)]
mod tests {
    use super::{
        DialMatch,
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
    fn a_dial_is_a_uid_a_pattern_or_an_alias() {
        let uid = "000102030405060708090a0b";
        let parsed: DialMatch = uid.parse().unwrap();
        assert_eq!(parsed.uid(), Some(uid.parse().unwrap()));
        let glob: DialMatch = "0001*0A0B".parse().unwrap();
        assert_eq!(glob.to_string(), "0001*0a0b");
        assert!(glob.matches(uid.parse().unwrap()));
        assert!(!glob.matches("ff0102030405060708090a0b".parse().unwrap()));
        assert_eq!(
            "a:cpu_1".parse::<DialMatch>().unwrap().to_string(),
            "a:cpu_1"
        );
        for bad in [
            "a:1cpu",
            "a:",
            "a:cpu-1",
            "00*g",
            "0123",
            "*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0*0",
        ] {
            assert!(bad.parse::<DialMatch>().is_err(), "{bad}");
        }
    }
}
