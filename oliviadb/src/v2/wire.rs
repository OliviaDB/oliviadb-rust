// SPDX-License-Identifier: Apache-2.0
//! The wire forms generated v2 code reads and writes (design `sdk-0.6`, 4.1, 6.1, 12): the
//! [`Wire`] trait of the scalar types, [`Masked`] (a value shown only as display text, never
//! a value of the plain type), [`Change`] (a patch cell) and [`Ref`] (a typed reference).
//! Network API forms: `spec/api.md` (64-bit integers beyond 2^53 and decimals are strings).

use super::Decimal;
use crate::dsl::{Date, Timestamp};
use serde_json::{json, Value};
use std::fmt;
use std::marker::PhantomData;

/// A value did not decode, or may not be encoded; the text names the field and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireError(pub String);

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for WireError {}

/// A type with a JSON form on the wire.
pub trait Wire: Sized {
    /// Decode a value from its JSON wire representation.
    fn from_wire(v: &Value) -> Result<Self, WireError>;
    /// Encode this value into its JSON wire representation.
    fn to_wire(&self) -> Value;
}

fn bad<T>(what: &str, v: &Value) -> Result<T, WireError> {
    Err(WireError(format!("{what}: cannot read {v}")))
}

macro_rules! ints {
    ($($t:ty),*) => {$(
        impl Wire for $t {
            fn from_wire(v: &Value) -> Result<$t, WireError> {
                let r = match v {
                    Value::Number(n) => n.as_i64().and_then(|x| <$t>::try_from(x).ok()).or_else(|| n.as_u64().and_then(|x| <$t>::try_from(x).ok())),
                    Value::String(s) => s.parse().ok(),
                    _ => None,
                };
                match r { Some(x) => Ok(x), None => bad(stringify!($t), v) }
            }
            fn to_wire(&self) -> Value {
                if (*self as i128).unsigned_abs() < (1u128 << 53) { json!(*self) } else { json!(self.to_string()) }
            }
        }
    )*};
}
ints!(i8, i16, i32, i64, u8, u16, u32, u64);

impl Wire for String {
    fn from_wire(v: &Value) -> Result<String, WireError> {
        v.as_str().map(String::from).map_or_else(|| bad("string", v), Ok)
    }
    fn to_wire(&self) -> Value {
        json!(self)
    }
}
impl Wire for bool {
    fn from_wire(v: &Value) -> Result<bool, WireError> {
        v.as_bool().map_or_else(|| bad("bool", v), Ok)
    }
    fn to_wire(&self) -> Value {
        json!(self)
    }
}
impl Wire for f64 {
    fn from_wire(v: &Value) -> Result<f64, WireError> {
        v.as_f64().map_or_else(|| bad("f64", v), Ok)
    }
    fn to_wire(&self) -> Value {
        json!(self)
    }
}
impl Wire for Decimal {
    fn from_wire(v: &Value) -> Result<Decimal, WireError> {
        // Exact text only: a JSON number may already have been rounded by a reader.
        match v.as_str() {
            Some(s) => Decimal::parse(s).map_err(|e| WireError(format!("decimal {s}: {e}"))),
            None => bad("decimal (a string)", v),
        }
    }
    fn to_wire(&self) -> Value {
        json!(self.to_string())
    }
}
impl Wire for Date {
    fn from_wire(v: &Value) -> Result<Date, WireError> {
        v.as_str().and_then(|s| s.parse().ok()).map_or_else(|| bad("date", v), Ok)
    }
    fn to_wire(&self) -> Value {
        json!(self.to_string())
    }
}
impl Wire for Timestamp {
    fn from_wire(v: &Value) -> Result<Timestamp, WireError> {
        v.as_str().and_then(|s| s.parse().ok()).map_or_else(|| bad("timestamp", v), Ok)
    }
    fn to_wire(&self) -> Value {
        json!(self.to_string())
    }
}
impl Wire for Vec<u8> {
    fn from_wire(v: &Value) -> Result<Vec<u8>, WireError> {
        let s = v.as_str().ok_or_else(|| WireError(format!("bytes: cannot read {v}")))?;
        if s.len() % 2 != 0 {
            return bad("bytes (hex)", v);
        }
        (0..s.len())
            .step_by(2)
            .map(|i| s.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok()).ok_or_else(|| WireError(format!("bytes: cannot read {v}"))))
            .collect()
    }
    fn to_wire(&self) -> Value {
        json!(self.iter().map(|b| format!("{b:02x}")).collect::<String>())
    }
}

/// A value the profile shows masked (`pii masked`, `mask`): display text the server made. It is
/// never a value of the plain type and cannot be written back (12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Masked(String);

impl Masked {
    /// The text to show.
    pub fn display(&self) -> &str {
        &self.0
    }
}
impl fmt::Display for Masked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl serde::Serialize for Masked {
    /// The text the server sent.
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}
impl Wire for Masked {
    fn from_wire(v: &Value) -> Result<Masked, WireError> {
        v.as_str().map(|s| Masked(s.into())).map_or_else(|| bad("masked text", v), Ok)
    }
    fn to_wire(&self) -> Value {
        // Not reachable from generated write types; kept total.
        json!(self.0)
    }
}

/// A cell of a patch: leave the field, set it, or clear it (an optional field only).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Change<T> {
    /// Leave the field unchanged.
    #[default]
    Keep,
    /// Replace the field with the given value.
    Set(T),
    /// Clear an optional field (remove its value).
    Clear,
}

/// A reference to a node of type `T`, as the server wrote it (design 7.1).
pub struct Ref<T> {
    text: String,
    to: PhantomData<fn() -> T>,
}

impl<T> Ref<T> {
    /// The reference as text.
    pub fn text(&self) -> &str {
        &self.text
    }
    /// The key parts of the target, decoded, one per level (the text holds them percent-encoded;
    /// OliviaDB/oliviadb#344).
    pub fn key(&self) -> Vec<String> {
        crate::dsl::ref_parts(&self.text).unwrap_or_default()
    }
}
impl<T> Clone for Ref<T> {
    fn clone(&self) -> Self {
        Ref { text: self.text.clone(), to: PhantomData }
    }
}
impl<T> fmt::Debug for Ref<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Ref({})", self.text)
    }
}
impl<T> PartialEq for Ref<T> {
    fn eq(&self, o: &Self) -> bool {
        self.text == o.text
    }
}
impl<T> Eq for Ref<T> {}
impl<T> Wire for Ref<T> {
    fn from_wire(v: &Value) -> Result<Ref<T>, WireError> {
        let text = v.as_str().filter(|s| crate::dsl::ref_parts(s).is_some());
        text.map(|s| Ref { text: s.into(), to: PhantomData }).map_or_else(|| bad("reference", v), Ok)
    }
    fn to_wire(&self) -> Value {
        json!(self.text)
    }
}

/// The value of `name` in the `fields` object of a node, decoded; `Ok(None)` when absent or null.
pub fn field<T: Wire>(fields: &Value, name: &str) -> Result<Option<T>, WireError> {
    match fields.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => T::from_wire(v).map(Some).map_err(|e| WireError(format!("{name}: {e}"))),
    }
}

/// As [`field`], for a field the read must show.
pub fn required<T: Wire>(fields: &Value, name: &str) -> Result<T, WireError> {
    field(fields, name)?.ok_or_else(|| WireError(format!("{name}: missing from the answer")))
}

#[cfg(test)]
mod tests {
    use super::*;

    // OliviaDB/oliviadb#344: the key parts of a reference, decoded.
    #[test]
    fn a_reference_gives_its_decoded_key_parts() {
        let r = <Ref<()> as Wire>::from_wire(&json!("C1/N%2F2")).unwrap();
        assert_eq!(r.key(), vec!["C1".to_string(), "N/2".to_string()]);
        assert!(<Ref<()> as Wire>::from_wire(&json!("")).unwrap().key().is_empty());
    }

    #[test]
    fn big_integers_are_strings_both_ways() {
        let big = (1u64 << 53) + 1;
        assert_eq!(big.to_wire(), json!("9007199254740993"));
        assert_eq!(u64::from_wire(&json!("9007199254740993")).unwrap(), big);
        assert_eq!(7i32.to_wire(), json!(7));
        assert!(u8::from_wire(&json!(300)).is_err());
    }

    #[test]
    fn a_decimal_is_read_from_text_only() {
        let d = Decimal::from_wire(&json!("12345678901234567890123456789012345678901.50")).unwrap();
        assert_eq!(d.to_wire(), json!("12345678901234567890123456789012345678901.50"));
        assert!(Decimal::from_wire(&json!(1.5)).is_err());
    }

    #[test]
    fn absent_and_null_are_no_value_and_required_refuses_them() {
        let f = json!({"a": null, "b": "x"});
        assert_eq!(field::<String>(&f, "a").unwrap(), None);
        assert_eq!(field::<String>(&f, "c").unwrap(), None);
        assert_eq!(required::<String>(&f, "b").unwrap(), "x");
        assert!(required::<String>(&f, "a").unwrap_err().0.contains("missing"));
    }

    #[test]
    fn masked_text_is_display_only() {
        let m = Masked::from_wire(&json!("***-**-1234")).unwrap();
        assert_eq!(m.display(), "***-**-1234");
        // OliviaDB/oliviadb#357: printing and JSON give the text the server sent.
        assert_eq!(m.to_string(), "***-**-1234");
        assert_eq!(serde_json::to_string(&m).unwrap(), "\"***-**-1234\"");
        assert!(Masked::from_wire(&json!(5)).is_err());
    }
}
