// SPDX-License-Identifier: Apache-2.0
//! Key text (design `sdk-0.6`, 4.2): each key part is the UTF-8 text of the part
//! percent-encoded once, parts of one level joined by `,`, levels by `/`. The encoding is the
//! one the server writes in its paths and references: every byte but ALPHA, DIGIT, `-`, `.`,
//! `_` and `:` is written `%XX` with upper-case hex digits (RFC 3986 section 2.1). `~` is
//! reserved for ordered addressing (design 4.2), so it is encoded too.
//! Parsing is the exact inverse and refuses text that does not round-trip.

use std::fmt;

/// Why a text is not canonical key text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyTextError {
    /// A `%` not followed by two hex digits.
    BadEscape(String),
    /// A `%xx` with lower-case hex digits, or one that encodes an unreserved character.
    NotCanonical(String),
    /// A raw character that must be encoded (`*`, `~`, space, a non-ASCII character ...).
    RawCharacter(char),
    /// The decoded bytes of a part are not UTF-8.
    NotUtf8,
    /// No text at all (a key has at least one level and part).
    Empty,
}

impl fmt::Display for KeyTextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeyTextError::BadEscape(t) => write!(f, "key text has a bad percent escape near {t:?}"),
            KeyTextError::NotCanonical(t) => {
                write!(f, "key text escape {t} is not canonical (upper-case hex, only for bytes that need it)")
            }
            KeyTextError::RawCharacter(c) => {
                write!(f, "key text has the raw character {c:?}, which must be percent-encoded")
            }
            KeyTextError::NotUtf8 => f.write_str("a key part is not UTF-8 after decoding"),
            KeyTextError::Empty => f.write_str("a key has at least one level"),
        }
    }
}

impl std::error::Error for KeyTextError {}

fn unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b':')
}

/// One part, encoded.
pub fn encode_part(part: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(part.len());
    for &b in part.as_bytes() {
        if unreserved(b) {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 15) as usize] as char);
        }
    }
    out
}

/// One encoded part, decoded; refuses everything `encode_part` would not have written.
pub fn decode_part(text: &str) -> Result<String, KeyTextError> {
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let esc: String = text.chars().skip(i).take(3).collect();
                let hex = |c: u8| (c as char).to_digit(16);
                let (Some(h), Some(l)) = (b.get(i + 1).and_then(|&c| hex(c)), b.get(i + 2).and_then(|&c| hex(c))) else {
                    return Err(KeyTextError::BadEscape(esc));
                };
                let v = (h * 16 + l) as u8;
                // "%3A": what clients before 0.7.1 wrote for a colon.
                if b[i + 1].is_ascii_lowercase() || b[i + 2].is_ascii_lowercase() || (unreserved(v) && v != b':') {
                    return Err(KeyTextError::NotCanonical(esc));
                }
                out.push(v);
                i += 3;
            }
            c if unreserved(c) => {
                out.push(c);
                i += 1;
            }
            _ => return Err(KeyTextError::RawCharacter(text[i..].chars().next().unwrap_or('?'))),
        }
    }
    String::from_utf8(out).map_err(|_| KeyTextError::NotUtf8)
}

/// Levels of parts to text: parts joined by `,`, levels by `/`.
pub fn encode<L, P>(levels: L) -> String
where
    L: IntoIterator,
    L::Item: IntoIterator<Item = P>,
    P: AsRef<str>,
{
    let levels: Vec<String> = levels.into_iter().map(|l| l.into_iter().map(|p| encode_part(p.as_ref())).collect::<Vec<_>>().join(",")).collect();
    levels.join("/")
}

/// Text to levels of parts; the inverse of [`encode`].
pub fn parse(text: &str) -> Result<Vec<Vec<String>>, KeyTextError> {
    if text.is_empty() {
        return Err(KeyTextError::Empty);
    }
    text.split('/').map(|level| level.split(',').map(decode_part).collect()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Vectors written from RFC 3986 section 2.1 and 2.3 (percent-encoding, the unreserved
    // set) and the design's rules; not taken from the encoder's own output.
    #[test]
    fn encodes_by_the_rfc_unreserved_set() {
        let v = [
            ("C1", "C1"),
            ("a/b", "a%2Fb"),
            ("%2F", "%252F"),
            ("a,b", "a%2Cb"),
            ("a b", "a%20b"),
            ("*", "%2A"),
            ("~x", "%7Ex"),
            ("$s", "%24s"),
            ("\u{e9}", "%C3%A9"),
            ("\u{1f600}", "%F0%9F%98%80"),
            ("a-b.c_d", "a-b.c_d"),
            ("a:b", "a:b"),
            ("", ""),
        ];
        for (raw, enc) in v {
            assert_eq!(encode_part(raw), enc, "{raw:?}");
            assert_eq!(decode_part(enc).unwrap(), raw);
        }
    }

    #[test]
    fn levels_and_parts_join() {
        let t = encode(vec![vec!["C1"], vec!["2024", "a/b"]]);
        assert_eq!(t, "C1/2024,a%2Fb");
        assert_eq!(parse(&t).unwrap(), vec![vec!["C1".to_string()], vec!["2024".into(), "a/b".into()]]);
        assert_ne!(encode(vec![vec!["P1"], vec!["1"]]), encode(vec![vec!["P2"], vec!["1"]]));
    }

    #[test]
    fn refuses_text_that_does_not_round_trip() {
        assert!(matches!(decode_part("a%2fb"), Err(KeyTextError::NotCanonical(_))));
        assert!(matches!(decode_part("%41"), Err(KeyTextError::NotCanonical(_))));
        assert!(matches!(decode_part("100%"), Err(KeyTextError::BadEscape(_))));
        assert!(matches!(decode_part("%G0"), Err(KeyTextError::BadEscape(_))));
        assert!(matches!(decode_part("*"), Err(KeyTextError::RawCharacter('*'))));
        assert!(matches!(decode_part("~"), Err(KeyTextError::RawCharacter('~'))));
        assert!(matches!(decode_part("a b"), Err(KeyTextError::RawCharacter(' '))));
        assert!(matches!(decode_part("\u{e9}"), Err(KeyTextError::RawCharacter(_))));
        assert_eq!(decode_part("%FF"), Err(KeyTextError::NotUtf8));
        assert_eq!(parse(""), Err(KeyTextError::Empty));
        assert!(parse("a//b").is_ok(), "an empty part is a part");
        assert!(parse("a/*").is_err());
    }
}
