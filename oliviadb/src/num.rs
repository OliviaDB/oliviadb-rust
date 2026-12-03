// SPDX-License-Identifier: Apache-2.0
//! 64-bit integers as the network API sends them: a JSON number up to 2^53 - 1, a decimal
//! string beyond (clients whose numbers are doubles would round them). Both forms are
//! read; a value is written as a number when it fits, else as a string.

use serde::{Deserialize, Serialize};
use std::fmt;

macro_rules! wide {
    ($(#[$m:meta])* $t:ident, $i:ty) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
        pub struct $t(pub $i);

        impl fmt::Display for $t {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }

        impl From<$i> for $t {
            fn from(v: $i) -> $t {
                $t(v)
            }
        }

        impl std::str::FromStr for $t {
            type Err = std::num::ParseIntError;
            fn from_str(s: &str) -> Result<$t, Self::Err> {
                s.parse::<$i>().map($t)
            }
        }

        impl Serialize for $t {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                if (self.0 as i128).unsigned_abs() < (1u128 << 53) {
                    s.serialize_i64(self.0 as i64)
                } else {
                    s.serialize_str(&self.0.to_string())
                }
            }
        }

        impl<'de> Deserialize<'de> for $t {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<$t, D::Error> {
                struct V;
                impl serde::de::Visitor<'_> for V {
                    type Value = $t;
                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str("an integer, or one as a decimal string")
                    }
                    fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<$t, E> {
                        <$i>::try_from(v).map($t).map_err(E::custom)
                    }
                    fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<$t, E> {
                        <$i>::try_from(v).map($t).map_err(E::custom)
                    }
                    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<$t, E> {
                        v.parse::<$i>().map($t).map_err(E::custom)
                    }
                }
                d.deserialize_any(V)
            }
        }
    };
}

wide!(
    /// A version of the data (a commit) or a transaction time: a JSON number, or a decimal
    /// string beyond 2^53 - 1.
    Version,
    u64
);
wide!(
    /// A signed 64-bit value: a JSON number, or a decimal string beyond 2^53 - 1.
    Int64,
    i64
);
wide!(
    /// An unsigned 64-bit value: a JSON number, or a decimal string beyond 2^53 - 1.
    Uint64,
    u64
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_forms_read_and_the_exact_form_written() {
        // 2^53 - 1 is the largest integer a double holds exactly (ECMA-262, Number.MAX_SAFE_INTEGER).
        let v: Version = serde_json::from_str("9007199254740991").unwrap();
        assert_eq!(v, Version(9_007_199_254_740_991));
        assert_eq!(serde_json::to_string(&v).unwrap(), "9007199254740991");
        let big: Version = serde_json::from_str("\"18446744073709551615\"").unwrap();
        assert_eq!(big, Version(u64::MAX));
        assert_eq!(serde_json::to_string(&Version(9_007_199_254_740_992)).unwrap(), "\"9007199254740992\"");
        assert_eq!(serde_json::to_string(&Int64(-9_007_199_254_740_992)).unwrap(), "\"-9007199254740992\"");
        assert!(serde_json::from_str::<Uint64>("-1").is_err());
        assert!(serde_json::from_str::<Version>("\"x\"").is_err());
    }
}
