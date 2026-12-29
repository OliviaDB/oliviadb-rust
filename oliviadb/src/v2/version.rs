// SPDX-License-Identifier: Apache-2.0
//! `Version` (design `sdk-0.6`, 6.1): a read snapshot, an unsigned 64-bit value that is
//! opaque, has no default, and is read from the wire **losslessly**.

use std::fmt;

/// A commit's read snapshot. Canonical decimal text, strict equality, unsigned order. It is
/// not a record's modification time (`observedAt` and `unchangedSince` say what is meant).
///
/// ```
/// use oliviadb::v2::Version;
/// use serde_json::json;
///
/// let v1 = Version::parse("1").unwrap();
/// let v2 = Version::member(&json!({"version": "2"}), "version").unwrap();
/// assert!(v2 > v1);
/// assert_eq!(v2.to_string(), "2");
/// ```
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version(u64);

/// Why a text or JSON value is not a version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionError {
    /// Not canonical unsigned decimal text (empty, a sign, a leading zero, a non-digit).
    NotCanonical(String),
    /// More than 2^64 - 1.
    Overflow(String),
    /// A JSON number that is not an exact unsigned integer (a float, a negative, a fraction):
    /// it may have been rounded, so it is refused.
    Unsafe(String),
    /// A JSON value that is neither a string nor a number.
    WrongType,
    /// The member is absent.
    Missing(String),
}

impl fmt::Display for VersionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VersionError::NotCanonical(t) => write!(f, "version {t:?} is not canonical unsigned decimal text"),
            VersionError::Overflow(t) => write!(f, "version {t} does not fit in 64 bits"),
            VersionError::Unsafe(t) => write!(f, "version {t} arrived as a JSON number that may have been rounded; the server must send it as a string"),
            VersionError::WrongType => f.write_str("version is neither a string nor a number"),
            VersionError::Missing(n) => write!(f, "version member {n:?} is missing"),
        }
    }
}

impl std::error::Error for VersionError {}

/// The version of the version 1 client (`as_of`, `if_version`): the same commit (OliviaDB/oliviadb#262).
impl From<Version> for crate::Version {
    fn from(v: Version) -> crate::Version {
        crate::Version(v.0)
    }
}

impl Version {
    /// Canonical unsigned decimal text: digits only, no leading zero (except `0`), at most 2^64 - 1.
    pub fn parse(text: &str) -> Result<Version, VersionError> {
        let b = text.as_bytes();
        if b.is_empty() || !b.iter().all(u8::is_ascii_digit) || (b.len() > 1 && b[0] == b'0') {
            return Err(VersionError::NotCanonical(text.chars().take(32).collect()));
        }
        if b.len() > 20 {
            return Err(VersionError::Overflow(text.chars().take(32).collect()));
        }
        text.parse::<u64>().map(Version).map_err(|_| VersionError::Overflow(text.to_string()))
    }

    /// A version member of a parsed JSON answer: a string is parsed as above; a number is
    /// accepted only when `serde_json` holds it as an exact unsigned integer (it keeps integers
    /// up to 2^64 - 1 exactly and never goes through a double for them), so a float or a
    /// negative number, which may have been rounded, is refused. The TypeScript and Python
    /// SDKs, whose JSON readers go through doubles, read the token text instead (design 6.1).
    pub fn from_json(v: &serde_json::Value) -> Result<Version, VersionError> {
        match v {
            serde_json::Value::String(s) => Version::parse(s),
            serde_json::Value::Number(n) => n.as_u64().map(Version).ok_or_else(|| VersionError::Unsafe(n.to_string())),
            _ => Err(VersionError::WrongType),
        }
    }

    /// The version member `name` of a JSON object. A missing member is an error, never a default
    /// version (design 6.1: no `0`).
    pub fn member(obj: &serde_json::Value, name: &str) -> Result<Version, VersionError> {
        match obj.get(name) {
            Some(v) => Version::from_json(v),
            None => Err(VersionError::Missing(name.to_string())),
        }
    }

    /// The version as an unsigned integer, for the wire codecs of this crate.
    #[cfg_attr(not(test), allow(dead_code))] // the wire codecs of the next steps use it
    pub(crate) fn bits(self) -> u64 {
        self.0
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl fmt::Debug for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Version({})", self.0)
    }
}

impl std::str::FromStr for Version {
    type Err = VersionError;
    fn from_str(s: &str) -> Result<Version, VersionError> {
        Version::parse(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Vectors: 2^53 - 1, 2^53, 2^53 + 1, 2^63, u64 max and one more, written out by hand.
    #[test]
    fn canonical_text() {
        for (t, v) in [
            ("0", 0u64),
            ("9007199254740991", (1 << 53) - 1),
            ("9007199254740992", 1 << 53),
            ("9007199254740993", (1 << 53) + 1),
            ("9223372036854775808", 1 << 63),
            ("18446744073709551615", u64::MAX),
        ] {
            let x = Version::parse(t).unwrap();
            assert_eq!(x.bits(), v);
            assert_eq!(x.to_string(), t);
        }
        assert!(matches!(Version::parse("18446744073709551616"), Err(VersionError::Overflow(_))));
        assert!(matches!(Version::parse("99999999999999999999999"), Err(VersionError::Overflow(_))));
        for bad in ["", "+1", "-1", "01", "1.0", "1e3", " 1", "0x10", "١"] {
            assert!(matches!(Version::parse(bad), Err(VersionError::NotCanonical(_))), "{bad}");
        }
    }

    #[test]
    fn order_is_unsigned() {
        assert!(Version::parse("9223372036854775808").unwrap() > Version::parse("9223372036854775807").unwrap());
        assert!(Version::parse("18446744073709551615").unwrap() > Version::parse("1").unwrap());
    }

    #[test]
    fn json_members_are_read_without_rounding() {
        let j = |t: &str| serde_json::from_str::<serde_json::Value>(t).unwrap();
        assert_eq!(Version::from_json(&j("9007199254740993")).unwrap().to_string(), "9007199254740993");
        assert_eq!(Version::from_json(&j("\"9007199254740993\"")).unwrap().to_string(), "9007199254740993");
        assert_eq!(Version::from_json(&j("18446744073709551615")).unwrap().to_string(), "18446744073709551615");
        // A float (a number that went through a double on the server's side or ours) is refused.
        assert!(matches!(Version::from_json(&j("1.2e17")), Err(VersionError::Unsafe(_))));
        assert!(matches!(Version::from_json(&j("-1")), Err(VersionError::Unsafe(_))));
        assert!(matches!(Version::from_json(&j("18446744073709551616")), Err(VersionError::Unsafe(_))));
        assert!(matches!(Version::from_json(&j("null")), Err(VersionError::WrongType)));
        assert_eq!(Version::member(&j(r#"{"version":"7"}"#), "version").unwrap().to_string(), "7");
        assert!(matches!(Version::member(&j("{}"), "version"), Err(VersionError::Missing(_))));
        assert!(matches!(Version::from_json(&j("\"007\"")), Err(VersionError::NotCanonical(_))));
    }
}

#[cfg(test)]
mod v1_tests {
    /// OliviaDB/oliviadb#262: a version read with the version 2 types goes to the version 1 client
    /// (`as_of`, `if_version`) as it is.
    #[test]
    fn a_version_goes_to_the_version_1_client() {
        for text in ["0", "117000000000000001", "18446744073709551615"] {
            let v2 = super::Version::parse(text).unwrap();
            let v1: crate::Version = v2.into();
            assert_eq!(v1.0.to_string(), text);
        }
    }
}
