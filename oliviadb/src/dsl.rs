// SPDX-License-Identifier: Apache-2.0
//! Typed models and queries: the runtime of the code `oliviadb codegen --lang rust` generates
//! (`sdk-dsl.md` of the specification). Generated code holds the schema's models, keys, paths,
//! patches and new-node types; every request is made here, over HTTP ([`crate::Client`] or any
//! [`Transport`]) or the native protocol ([`crate::native::Native`]).
//!
//! A read's answer is decoded into the model from the node form the network API documents
//! (`docs/network-api.md`, "Native aggregates"): over HTTP its JSON, over the native protocol the
//! rows given in that form by the row reader. A node written with another layout of its type
//! than the one the generated code was made for (an older version of the schema) is read by field
//! number from that layout's fields (the connection's descriptors, or `GET /v1/layouts/{id}` over
//! HTTP), fields it lacks with their declared defaults ([`Raw::adapt`]); a field whose type
//! conflicts is [`Error::SchemaMismatch`] naming it, never decoded by guess. A field masked where
//! it is not text (a number, decimal or date shows as `****`) is an error naming it; a masked text
//! field is text like any other (`********lace`: the answer has no marker for it), so the client
//! cannot tell it: generate the code with the profile of the key that reads. A node read has
//! empty child lists (`Raw::children`) and [`Raw::is_tree`] false; a tree read fills them.

// `Page::next` is deprecated for callers (OliviaDB/oliviadb#346); the library itself still reads it.
#![allow(deprecated)]

use crate::error::{Error, ErrorKind, Problem, Result};
use crate::native::Native;
use crate::num::Version;
use crate::typed::{enc, Transport};
use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::fmt;
use std::marker::PhantomData;
use std::time::Duration;

// ---- values ----

/// A page of an index range: the hits (path, record, root), the `next` and the version.
pub(crate) type IndexPage = (Vec<(String, String, Option<Value>)>, Option<String>, u64);

/// An exact decimal: `unscaled × 10^-scale` (`decimal(p,s)` of the schema).
#[derive(Debug, Clone, Copy, Default)]
pub struct Decimal {
    /// Signed unscaled integer digits.
    pub unscaled: i128,
    /// Number of fractional decimal digits (0 to 63).
    pub scale: u32,
}

impl Decimal {
    /// `unscaled × 10^-scale`, an [`Error::Config`] for a scale above 63: a `decimal(p,s)` has at most 63 digits,
    /// so no field holds such a value (OliviaDB/oliviadb#341). `checked_new(5, 2)` is 0.05.
    pub fn checked_new(unscaled: i128, scale: u32) -> Result<Decimal> {
        if scale > 63 {
            return Err(Error::Config(format!("a decimal of scale {scale}: a decimal(p,s) has at most 63 fraction digits")));
        }
        Ok(Decimal { unscaled, scale })
    }

    /// Creates a decimal from `unscaled` and `scale` without bounds checking; prefer [`Decimal::checked_new`] or [`str::parse`].
    #[deprecated(since = "0.7.0", note = "use `Decimal::checked_new`, which refuses a scale no `decimal(p,s)` has, or `parse`")]
    pub fn new(unscaled: i128, scale: u32) -> Decimal {
        Decimal { unscaled, scale }
    }

    fn at(&self, scale: u32) -> Option<i128> {
        self.unscaled.checked_mul(10i128.checked_pow(scale.checked_sub(self.scale)?)?)
    }
}

impl Decimal {
    /// The same value with no trailing zero of the fraction: `1.50` and `1.5` have one, so has every zero.
    fn normalized(self) -> (i128, u32) {
        let (mut u, mut s) = (self.unscaled, self.scale);
        if u == 0 {
            return (0, 0);
        }
        while s > 0 && u % 10 == 0 {
            u /= 10;
            s -= 1;
        }
        (u, s)
    }
}

// Equality, order and hash are those of the value (`1.5 == 1.50`), whatever the scales: no scale is
// brought to another's, so no value is too large to compare (OliviaDB/oliviadb#341). `Eq`, `Ord`
// and `Hash` agree with each other, so a `Decimal` can be a key of a map or a set.
impl PartialEq for Decimal {
    fn eq(&self, o: &Decimal) -> bool {
        self.normalized() == o.normalized()
    }
}

impl Eq for Decimal {}

impl std::hash::Hash for Decimal {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.normalized().hash(h)
    }
}

impl Ord for Decimal {
    fn cmp(&self, o: &Decimal) -> std::cmp::Ordering {
        use std::cmp::Ordering::*;
        let ((a, sa), (b, sb)) = (self.normalized(), o.normalized());
        match (a.signum(), b.signum()) {
            (x, y) if x != y => return x.cmp(&y),
            (0, _) => return Equal,
            _ => {}
        }
        // Same sign, neither zero: by magnitude, which is the position of the leading digit and then
        // the digits (the shorter one padded with zeros), turned over for negative numbers.
        let (da, db) = (a.unsigned_abs().to_string(), b.unsigned_abs().to_string());
        let (ea, eb) = (da.len() as i64 - i64::from(sa), db.len() as i64 - i64::from(sb));
        let width = da.len().max(db.len());
        let mag = ea.cmp(&eb).then_with(|| format!("{da:0<width$}").cmp(&format!("{db:0<width$}")));
        if a < 0 {
            mag.reverse()
        } else {
            mag
        }
    }
}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, o: &Decimal) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}

impl std::ops::Neg for Decimal {
    type Output = Decimal;
    fn neg(self) -> Decimal {
        Decimal { unscaled: -self.unscaled, scale: self.scale }
    }
}

impl std::str::FromStr for Decimal {
    type Err = Error;
    fn from_str(s: &str) -> Result<Decimal> {
        let bad = || Error::Decode(format!("decimal {s:?}"));
        let (neg, t) = match s.strip_prefix('-') {
            Some(t) => (true, t),
            None => (false, s.strip_prefix('+').unwrap_or(s)),
        };
        let (i, f) = match t.split_once('.') {
            Some((_, "")) => return Err(bad()),
            Some((i, f)) => (i, f),
            None => (t, ""),
        };
        if (i.is_empty() && f.is_empty()) || !i.bytes().chain(f.bytes()).all(|c| c.is_ascii_digit()) {
            return Err(bad());
        }
        // `spec/schema.md`: `decimal(p,s)` holds at most 63 fraction digits (OliviaDB/oliviadb#341).
        if f.len() > 63 {
            return Err(bad());
        }
        let u: i128 = format!("{i}{f}").parse().map_err(|_| bad())?;
        Ok(Decimal { unscaled: if neg { -u } else { u }, scale: f.len() as u32 })
    }
}

impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&crate::native::decimal_text(self.unscaled, self.scale))
    }
}

/// A calendar date (`date`): days since 1970-01-01.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Date {
    /// Whole calendar days since 1970-01-01 (negative before 1970).
    pub days: i64,
}

/// An instant in UTC (`timestamp`): microseconds since 1970-01-01T00:00:00Z.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Timestamp {
    /// Signed microseconds since 1970-01-01T00:00:00Z.
    pub micros: i64,
}

// Days from a civil date and back (proleptic Gregorian; H. Hinnant, "chrono-Compatible
// Low-Level Date Algorithms", days_from_civil / civil_from_days).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

impl Date {
    /// A checked calendar date (proleptic Gregorian, years 0 to 9999): `2026-02-31` and month 13 are
    /// an [`Error::Config`], never rolled over to another date (OliviaDB/oliviadb#341).
    pub fn try_ymd(y: i64, m: u32, d: u32) -> Result<Date> {
        let (m, d) = (m as i64, d as i64);
        if !(0..=9999).contains(&y) || !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
            return Err(Error::Config(format!("{y:04}-{m:02}-{d:02} is not a date of the calendar")));
        }
        Ok(Date { days: days_from_civil(y, m, d) })
    }

    /// [`Date::try_ymd`] for a date known to be valid (a literal): **panics** on an impossible date
    /// instead of rolling it over. Use `try_ymd` or `parse` for input.
    pub fn ymd(y: i64, m: u32, d: u32) -> Date {
        match Date::try_ymd(y, m, d) {
            Ok(date) => date,
            Err(e) => panic!("Date::ymd: {e}"),
        }
    }
}

impl std::str::FromStr for Date {
    type Err = Error;
    fn from_str(s: &str) -> Result<Date> {
        let bad = || Error::Decode(format!("date {s:?}"));
        let p: Vec<&str> = s.split('-').collect();
        if p.len() != 3 || p[0].len() != 4 || p[1].len() != 2 || p[2].len() != 2 {
            return Err(bad());
        }
        let n = |x: &str| x.parse::<i64>().map_err(|_| bad());
        let (y, m, d) = (n(p[0])?, n(p[1])?, n(p[2])?);
        // `2026-02-31` is no date: it used to be read as 2026-03-03 (OliviaDB/oliviadb#341).
        if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) || p.iter().any(|x| !x.bytes().all(|c| c.is_ascii_digit())) {
            return Err(bad());
        }
        Ok(Date { days: days_from_civil(y, m, d) })
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&crate::native::date_text(self.days))
    }
}

impl Timestamp {
    /// The current time (the system clock), at microsecond precision (OliviaDB/oliviadb#341).
    pub fn now() -> Timestamp {
        Timestamp::from(std::time::SystemTime::now())
    }
}

impl From<std::time::SystemTime> for Timestamp {
    /// Microseconds since the epoch, sub-microsecond digits cut off (a time before the epoch is
    /// negative, and rounds towards the earlier microsecond).
    fn from(t: std::time::SystemTime) -> Timestamp {
        let micros = match t.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => d.as_micros() as i64,
            Err(e) => -(e.duration().as_nanos().div_ceil(1000) as i64),
        };
        Timestamp { micros }
    }
}

impl From<Timestamp> for std::time::SystemTime {
    fn from(t: Timestamp) -> std::time::SystemTime {
        let d = std::time::Duration::from_micros(t.micros.unsigned_abs());
        if t.micros >= 0 {
            std::time::UNIX_EPOCH + d
        } else {
            std::time::UNIX_EPOCH - d
        }
    }
}

impl std::str::FromStr for Timestamp {
    type Err = Error;
    /// `YYYY-MM-DDTHH:MM:SS[.f+]Z` (the form the network API shows; it writes six digits; `t` and `z`
    /// in lower case are accepted, RFC 3339 5.6; digits past the sixth are truncated), or
    /// an RFC 3339 offset in place of `Z` (`2026-12-16T10:00:00+02:00`), which is normalised to
    /// UTC (OliviaDB/oliviadb#341). Offsets run from `-23:59` to `+23:59`.
    fn from_str(s: &str) -> Result<Timestamp> {
        let bad = || Error::Decode(format!("timestamp {s:?}"));
        let (t, offset_secs) = match s.strip_suffix(['Z', 'z']) {
            Some(t) => (t, 0),
            None => {
                // `+HH:MM` or `-HH:MM`: six ASCII bytes at the end (the date also has `-`).
                let b = s.as_bytes();
                let n = b.len();
                if n < 6 || !s.is_char_boundary(n - 6) || !matches!(b[n - 6], b'+' | b'-') || b[n - 3] != b':' {
                    return Err(bad());
                }
                let (hh, mm) = (&s[n - 5..n - 3], &s[n - 2..]);
                if !hh.bytes().chain(mm.bytes()).all(|c| c.is_ascii_digit()) {
                    return Err(bad());
                }
                let (hh, mm): (i64, i64) = (hh.parse().map_err(|_| bad())?, mm.parse().map_err(|_| bad())?);
                if hh > 23 || mm > 59 {
                    return Err(bad());
                }
                let secs = hh * 3600 + mm * 60;
                (&s[..n - 6], if b[n - 6] == b'-' { -secs } else { secs })
            }
        };
        let (d, tm) = t.split_once(['T', 't']).ok_or_else(bad)?;
        let date: Date = d.parse().map_err(|_| bad())?;
        let (hms, frac) = match tm.split_once('.') {
            // RFC 3339 section 5.6: `time-secfrac = "." 1*DIGIT` requires at least one digit.
            Some((_, "")) => return Err(bad()),
            Some((h, f)) => (h, f),
            None => (tm, ""),
        };
        if hms.split(':').any(|x| x.len() != 2 || !x.bytes().all(|c| c.is_ascii_digit())) {
            return Err(bad());
        }
        let p: Vec<i64> = hms.split(':').map(|x| x.parse::<i64>()).collect::<std::result::Result<_, _>>().map_err(|_| bad())?;
        if p.len() != 3 || !frac.bytes().all(|c| c.is_ascii_digit()) {
            return Err(bad());
        }
        if !(0..24).contains(&p[0]) || !(0..60).contains(&p[1]) || !(0..60).contains(&p[2]) {
            return Err(bad());
        }
        // RFC 3339 5.6 allows any number of fraction digits; the finest unit stored is the
        // microsecond, so digits beyond the sixth are cut off (truncated, not rounded).
        let frac = &frac[..frac.len().min(6)];
        let us = if frac.is_empty() { 0 } else { format!("{frac:0<6}").parse::<i64>().map_err(|_| bad())? };
        Ok(Timestamp { micros: ((date.days * 86400 + p[0] * 3600 + p[1] * 60 + p[2] - offset_secs) * 1_000_000) + us })
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&crate::native::timestamp_text(self.micros))
    }
}

/// A reference field (`ref T`): the target's levels below where the reference starts, as the
/// network API shows them (`""`: none).
pub struct Ref<T> {
    /// Encoded slash-separated key levels of the referenced target (`""` when empty).
    pub text: String,
    _t: PhantomData<T>,
}

// Not derived: a derive would require `T: Debug + Clone + PartialEq + Default`, and a reference
// holds only text (OliviaDB/oliviadb#344).
impl<T> fmt::Debug for Ref<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ref").field("text", &self.text).finish()
    }
}
impl<T> Clone for Ref<T> {
    fn clone(&self) -> Ref<T> {
        Ref::new(self.text.clone())
    }
}
impl<T> PartialEq for Ref<T> {
    fn eq(&self, other: &Ref<T>) -> bool {
        self.text == other.text
    }
}
impl<T> Eq for Ref<T> {}
// No `Default`: a reference always names a node, so a model that held a default one would hold a
// reference to nothing (an optional reference is `Option<Ref<T>>`, whose default is `None`;
// OliviaDB/oliviadb#344).

impl<T> Ref<T> {
    /// Wraps raw reference text in a typed [`Ref`].
    pub fn new(text: impl Into<String>) -> Ref<T> {
        Ref { text: text.into(), _t: PhantomData }
    }
    /// The reference to the node a typed path names: the key part of each of its levels, as the
    /// server writes them. The path percent-encodes the key parts, so a key with a space or a
    /// `,` needs no encoding by the caller, and the reference equals the one read back
    /// (OliviaDB/oliviadb#344).
    pub fn to<P: NodePath<Model = T>>(target: &P) -> Ref<T>
    where
        T: Model,
    {
        let path = target.path();
        if path.usable().is_err() {
            // Refused where it would be written ([`refuse_ref`]): the reference keeps the mark.
            return Ref::new(REFUSED);
        }
        let keys: Vec<&str> = path.as_str().split('/').skip(1).step_by(2).collect();
        Ref::new(keys.join("/"))
    }
    /// The key parts of the target in order across the levels below where the reference starts,
    /// decoded (the text holds them percent-encoded, a level's parts joined by `,`): `Ref::to(&Customer::key("S 1"))` gives `["S 1"]`, so a
    /// key is compared with `customer.id` without the caller decoding anything. An empty
    /// reference (the old "none") has no parts (OliviaDB/oliviadb#344). A text that is not valid
    /// percent-encoded UTF-8 has none either; such a text from the server is refused when it is read.
    pub fn key_parts(&self) -> Vec<String> {
        ref_parts(&self.text).unwrap_or_default()
    }
    /// The typed key of the target, where the generated code knows it (a model of a type with no
    /// parent and no twins has a `<Type>Key`): `db.get(txn.merchant.key()?)`. A text that does not
    /// hold the type's key parts (an empty one, too many parts, a part of the wrong type) is an
    /// [`Error::Decode`] naming the text (OliviaDB/oliviadb#344).
    pub fn key(&self) -> Result<T::Key>
    where
        T: Keyed,
    {
        T::key_from_parts(&self.key_parts())
    }
    /// Whether this is the empty text, the old spelling of "no reference".
    #[deprecated(
        since = "0.6.0",
        note = "no reference is `None` of an optional field (the server writes null); a required reference is never empty. An empty text is still read, and still reports true here"
    )]
    /// Returns `true` when this reference is empty (`""`).
    pub fn is_none(&self) -> bool {
        self.text.is_empty()
    }
}

/// A model addressed by a key of its own, which generated code gives a `<Type>Key` (a type
/// with no parent and no twins): the key a [`Ref`] to it holds, and a path `get` takes.
pub trait Keyed: Model {
    /// Generated typed node path (`<Type>Key`) addressing this model.
    type Key: NodePath<Model = Self>;
    /// The key from the decoded parts of one level, in the order of the schema's key.
    fn key_from_parts(parts: &[String]) -> Result<Self::Key>;
}

/// One decoded key part of the type `V`, for generated `key_from_parts`.
#[doc(hidden)]
pub fn key_part_of<V: Val>(parts: &[String], i: usize, of: &str) -> Result<V> {
    let s = parts.get(i).ok_or_else(|| Error::Decode(format!("a reference to {of}: key part {} is missing", i + 1)))?;
    V::from_json(&Value::String(s.clone())).ok_or_else(|| Error::Decode(format!("a reference to {of}: {s:?} is not a key part of the type")))
}

/// The decoded key parts of a reference text; `None` when an escape is bad or its bytes are not UTF-8:
/// replaced, they would be another key (OliviaDB/oliviadb#572).
pub(crate) fn ref_parts(text: &str) -> Option<Vec<String>> {
    if text.is_empty() {
        return Some(Vec::new());
    }
    text.split(['/', ','])
        .map(|part| {
            let b = part.as_bytes();
            let mut out = Vec::with_capacity(b.len());
            let mut i = 0;
            while i < b.len() {
                if b[i] == b'%' {
                    let hex = |at: usize| b.get(at).and_then(|&c| (c as char).to_digit(16));
                    out.push((hex(i + 1)? * 16 + hex(i + 2)?) as u8);
                    i += 3;
                } else {
                    out.push(b[i]);
                    i += 1;
                }
            }
            String::from_utf8(out).ok()
        })
        .collect()
}

/// One key part or ordinal of a path, decoded; `None` as in [`ref_parts`].
fn decoded_part(text: &str) -> Option<String> {
    if text.is_empty() {
        return Some(String::new());
    }
    ref_parts(text)?.pop()
}

/// A value of a field or key part, to and from the network API's JSON form.
pub trait Val: Sized {
    /// Decodes a value from its network API JSON form, returning `None` on mismatch.
    fn from_json(v: &Value) -> Option<Self>;
    /// Encodes this value into its network API JSON form.
    fn to_json(&self) -> Value;
    /// As a key part's text in a path (before percent-encoding).
    fn key_text(&self) -> String {
        match self.to_json() {
            Value::String(s) => s,
            v => v.to_string(),
        }
    }
}

macro_rules! ints {
    ($($t:ty),*) => {$(
        impl Val for $t {
            fn from_json(v: &Value) -> Option<$t> {
                match v {
                    Value::Number(n) => n.as_i64().and_then(|x| <$t>::try_from(x).ok()).or_else(|| n.as_u64().and_then(|x| <$t>::try_from(x).ok())),
                    Value::String(s) => s.parse().ok(),
                    _ => None,
                }
            }
            fn to_json(&self) -> Value {
                if (*self as i128).unsigned_abs() < (1u128 << 53) { json!(*self) } else { json!(self.to_string()) }
            }
        }
    )*};
}
ints!(i8, i16, i32, i64, u8, u16, u32, u64);

impl Val for String {
    fn from_json(v: &Value) -> Option<String> {
        v.as_str().map(String::from)
    }
    fn to_json(&self) -> Value {
        json!(self)
    }
}
impl Val for bool {
    fn from_json(v: &Value) -> Option<bool> {
        v.as_bool()
    }
    fn to_json(&self) -> Value {
        json!(self)
    }
}
impl Val for f64 {
    fn from_json(v: &Value) -> Option<f64> {
        v.as_f64()
    }
    fn to_json(&self) -> Value {
        json!(self)
    }
}
impl Val for f32 {
    fn from_json(v: &Value) -> Option<f32> {
        v.as_f64().map(|x| x as f32)
    }
    fn to_json(&self) -> Value {
        json!(*self as f64)
    }
}
impl Val for Decimal {
    fn from_json(v: &Value) -> Option<Decimal> {
        match v {
            Value::String(s) => s.parse().ok(),
            Value::Number(n) => n.to_string().parse().ok(),
            _ => None,
        }
    }
    fn to_json(&self) -> Value {
        json!(self.to_string())
    }
}
impl Val for Date {
    fn from_json(v: &Value) -> Option<Date> {
        v.as_str()?.parse().ok()
    }
    fn to_json(&self) -> Value {
        json!(self.to_string())
    }
}
impl Val for Timestamp {
    fn from_json(v: &Value) -> Option<Timestamp> {
        v.as_str()?.parse().ok()
    }
    fn to_json(&self) -> Value {
        json!(self.to_string())
    }
}
impl Val for Vec<u8> {
    fn from_json(v: &Value) -> Option<Vec<u8>> {
        let s = v.as_str()?;
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
    }
    fn to_json(&self) -> Value {
        json!(self.iter().map(|b| format!("{b:02x}")).collect::<String>())
    }
}
impl<T> Val for Ref<T> {
    fn from_json(v: &Value) -> Option<Ref<T>> {
        v.as_str().filter(|s| ref_parts(s).is_some()).map(Ref::new)
    }
    fn to_json(&self) -> Value {
        json!(self.text)
    }
}

// ---- decoding ----

/// A node of an answer in the network API's node form (`path`, `type`, `key`, `fields`,
/// `layout`, and `children` in a tree), which generated models decode.
#[doc(hidden)]
pub struct Raw<'a> {
    pub v: &'a Value,
    /// Where the fields of a writer layout the generated code does not know come from (the
    /// connection's descriptors, or `GET /v1/layouts/{id}` over HTTP); none: such a node is a
    /// [`Error::SchemaMismatch`].
    pub layouts: Option<&'a dyn LayoutSource>,
}

/// The fields of writer layouts by id: (number, name, type text) each.
#[doc(hidden)]
pub trait LayoutSource {
    fn layout_fields(&self, id: &str) -> Result<Option<crate::native::LayoutFields>>;
}

impl LayoutSource for Native {
    fn layout_fields(&self, id: &str) -> Result<Option<crate::native::LayoutFields>> {
        self.known_layout(id)
    }
}

/// The fields of a `GET /v1/layouts/{id}` answer: (number, name, type text).
pub(crate) fn layout_fields_json(v: &Value) -> Vec<(u32, String, String)> {
    let text = |x: &Value| x.as_str().unwrap_or("").to_string();
    v["fields"]
        .as_array()
        .map(|a| a.iter().map(|x| (x["number"].as_u64().unwrap_or(0) as u32, text(&x["name"]), text(&x["type"]))).collect())
        .unwrap_or_default()
}

/// The value a field has in a version written before the field existed (`spec/schema.md` 4.5),
/// by its type as descriptors write it: an empty string, zero, false, the first member of an
/// enum, 1970-01-01 for a date and 1970-01-01T00:00:00Z for a timestamp, bytes of zeros, an
/// empty reference; the network API's JSON form of each.
#[doc(hidden)]
pub fn default_of(ty: &str) -> Value {
    let inner = |p: &str| ty.strip_prefix(p).and_then(|x| x.strip_suffix(')')).map(String::from);
    if ty.starts_with("string(") || ty == "text" {
        json!("")
    } else if let Some(n) = inner("bytes(") {
        json!("00".repeat(n.trim().parse::<usize>().unwrap_or(0)))
    } else if let Some(ps) = inner("decimal(") {
        let scale = ps.split(',').nth(1).and_then(|x| x.trim().parse::<usize>().ok()).unwrap_or(0);
        json!(if scale == 0 { "0".to_string() } else { format!("0.{}", "0".repeat(scale)) })
    } else if ty.starts_with("int") || ty.starts_with("uint") {
        json!(0)
    } else {
        match ty {
            "date" => json!("1970-01-01"),
            "timestamp" => json!("1970-01-01T00:00:00.000000Z"),
            "bool" => json!(false),
            "float64" => json!(0.0),
            _ => match serde_json::from_str::<Value>(ty) {
                Ok(v) if v.get("enum").is_some() => v["enum"][0]["name"].clone(),
                _ => json!(""),
            },
        }
    }
}

/// Whether a value written as type `written` reads as type `model` under the same field number:
/// the same type, an enum one of the two widens (every member of the narrower, name and stored
/// value, is in the wider: the model's widens the written one when new code reads an older node,
/// the written one widens the model's when code a version behind reads a newer node), or a
/// reference (its value is the target's path either way). A node of the second kind is read only
/// if it holds none of the members the model lacks (`Raw::adapt`).
#[doc(hidden)]
pub fn compatible(written: &str, model: &str) -> bool {
    if written == model || widens_to_chars(written, model) || widens_to_chars(model, written) {
        return true;
    }
    let (Ok(w), Ok(m)) = (serde_json::from_str::<Value>(written), serde_json::from_str::<Value>(model)) else { return false };
    if let (Some(we), Some(me)) = (w.get("enum").and_then(|x| x.as_array()), m.get("enum").and_then(|x| x.as_array())) {
        let within = |a: &[Value], b: &[Value]| a.iter().all(|x| b.iter().any(|y| x["name"] == y["name"] && x["value"] == y["value"]));
        return within(we, me) || within(me, we);
    }
    w.get("ref").is_some() && m.get("ref").is_some()
}

impl<'a> Raw<'a> {
    /// A node without a layout source (a node of another layout is then a mismatch).
    pub fn new(v: &'a Value) -> Raw<'a> {
        Raw { v, layouts: None }
    }

    fn sub(&self, v: &'a Value) -> Raw<'a> {
        Raw { v, layouts: self.layouts }
    }

    /// The node is of `type_path`'s type and was written with `layout`, the one the generated
    /// code knows; else [`Error::SchemaMismatch`] naming the type and both layouts.
    pub fn check(&self, type_path: &str, layout: &str) -> Result<()> {
        self.check_type(type_path)?;
        let got = self.v["layout"].as_str().unwrap_or("");
        if got != layout {
            return Err(Error::SchemaMismatch(format!("{type_path}: the node was written with layout {got}, the generated code knows {layout}")));
        }
        Ok(())
    }

    fn check_type(&self, type_path: &str) -> Result<()> {
        let ty = type_path.rsplit('/').next().unwrap_or(type_path);
        let got_ty = self.v["type"].as_str().unwrap_or("");
        if got_ty != ty {
            return Err(Error::Decode(format!("a {got_ty} node where the generated code reads {type_path}")));
        }
        Ok(())
    }

    /// The node as the generated model's layout shows it (`spec/sdk-dsl.md` 1): `None` when it
    /// was written with that layout; else its fields read by field number from the writer
    /// layout's fields: a field the writer's layout lacks gets the value the server showed for
    /// it or its declared default, a field the model lacks is left out, a field under another
    /// name is renamed. A field whose written type conflicts with the model's is a
    /// [`Error::SchemaMismatch`] naming it and both types.
    ///
    /// A mismatch names the node (`Customer/C1/Account/A2: ...`) when the node carries its path,
    /// not only the type's (OliviaDB/oliviadb#85: a listing that fails says which node).
    pub fn adapt(&self, type_path: &str, layout: &str, fields: &[(u32, &str, &str)]) -> Result<Option<Value>> {
        self.adapt_optional(type_path, layout, fields, &[])
    }

    /// [`Raw::adapt`] knowing which of the model's fields are optional: one the written layout
    /// lacks is left out of the node (it reads as `None`), not filled with its type's default.
    pub fn adapt_optional(&self, type_path: &str, layout: &str, fields: &[(u32, &str, &str)], optional: &[&str]) -> Result<Option<Value>> {
        match self.adapt_node(type_path, layout, fields, optional) {
            Err(Error::SchemaMismatch(m)) => match self.v["path"].as_str() {
                Some(p) => Err(Error::SchemaMismatch(format!("node {p}: {m}"))),
                None => Err(Error::SchemaMismatch(m)),
            },
            r => r,
        }
    }

    fn adapt_node(&self, type_path: &str, layout: &str, fields: &[(u32, &str, &str)], optional: &[&str]) -> Result<Option<Value>> {
        self.check_type(type_path)?;
        let got = self.v["layout"].as_str().unwrap_or("");
        if got == layout {
            return Ok(None);
        }
        let written = match self.layouts {
            Some(src) => src.layout_fields(got)?,
            None => None,
        };
        let Some(written) = written else {
            return Err(Error::SchemaMismatch(format!(
                "{type_path}: the node was written with layout {got}, whose fields the connection does not know (the generated code has {layout})"
            )));
        };
        // A schema may be numbered in two places (spec/sdk-dsl.md 1): a name of the model under another
        // number is read by number only when the server has had the model's layout.
        let moved = fields.iter().find_map(|f| written.iter().find(|w| w.1 == f.1 && w.0 != f.0).map(|w| (f, w.0)));
        if let Some((&(no, name, _), there)) = moved {
            if self.layouts.map_or(Ok(None), |src| src.layout_fields(layout))?.is_none() {
                return Err(Error::SchemaMismatch(format!(
                    "{type_path}.{name}: field {no} in the generated code and field {there} in layout {got} of the server, which does not have the generated code's layout {layout}: the numbers were given in two places; generate the code from the schema and its lock file"
                )));
            }
        }
        let had = self.v["fields"].as_object();
        let mut out = Map::new();
        for &(no, name, ty) in fields {
            match written.iter().find(|w| w.0 == no) {
                Some((_, wname, wty)) => {
                    if !compatible(wty, ty) {
                        return Err(Error::SchemaMismatch(format!(
                            "{type_path}.{name} (field {no}): the node was written with layout {got}, where the field is {wty}; the generated code has {ty}"
                        )));
                    }
                    if let Some(x) = had.and_then(|h| h.get(wname)) {
                        // The written enum widens the model's (the code is a version behind): a
                        // member the code lacks is refused, not guessed (spec/sdk-dsl.md 1).
                        let model_enum = serde_json::from_str::<Value>(ty).ok().and_then(|me| me.get("enum").and_then(|e| e.as_array().cloned()));
                        let unknown = match (x.as_str(), model_enum) {
                            (Some(v), Some(ms)) if !ms.iter().any(|y| y["name"] == v) => Some(v),
                            _ => None,
                        };
                        if let Some(v) = unknown {
                            return Err(Error::SchemaMismatch(format!(
                                "{type_path}.{name} (field {no}): the node, written with layout {got}, holds the enum member {v}, which the generated code (layout {layout}) does not have; regenerate it"
                            )));
                        }
                        out.insert(name.to_string(), x.clone());
                    }
                }
                None => match had.and_then(|h| h.get(name)).cloned() {
                    Some(x) => {
                        out.insert(name.to_string(), x);
                    }
                    // An optional field the written layout does not have has no value yet: absent.
                    None if optional.contains(&name) => {
                        out.insert(name.to_string(), Value::Null);
                    }
                    None => {
                        out.insert(name.to_string(), default_of(ty));
                    }
                },
            }
        }
        let mut v = self.v.clone();
        v["fields"] = Value::Object(out);
        v["layout"] = json!(layout);
        Ok(Some(v))
    }

    fn missing(&self, what: &str, name: &str) -> Error {
        Error::Decode(format!(
            "{}.{name}: the answer has no {what} {name} (a profile that does not show it: generate the code with that profile)",
            self.v["type"].as_str().unwrap_or("?")
        ))
    }

    /// A field the model requires.
    pub fn field<T: Val>(&self, name: &str) -> Result<T> {
        self.opt(name)?.ok_or_else(|| self.missing("field", name))
    }

    /// A field the answer may leave out (a variant case's field, a field some grant hides).
    pub fn opt<T: Val>(&self, name: &str) -> Result<Option<T>> {
        match self.v["fields"].get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => T::from_json(v).map(Some).ok_or_else(|| {
                Error::Decode(format!(
                    "{}.{name}: {v} is not of the field's type (a masked value: generate the code with the caller's profile)",
                    self.v["type"].as_str().unwrap_or("?")
                ))
            }),
        }
    }

    /// A key part.
    pub fn key<T: Val>(&self, name: &str) -> Result<T> {
        let v = self.v["key"].get(name).ok_or_else(|| self.missing("key part", name))?;
        T::from_json(v).ok_or_else(|| Error::Decode(format!("key part {name}: {v}")))
    }

    /// The ordinal of a twin (`~` in paths), when the node has one.
    pub fn ordinal(&self) -> Option<String> {
        self.v["key"].get("~").and_then(|o| o.as_str()).map(String::from)
    }

    /// The path the server named for the node (a node read or listed; not one a program built).
    pub fn path(&self) -> Option<Path> {
        self.v["path"].as_str().map(Path::from_text)
    }

    /// What a generated model keeps beside its path (OliviaDB/oliviadb#557).
    #[doc(hidden)]
    pub fn origin(&self) -> Origin {
        Origin(self.v["path"].as_str().map(Into::into))
    }

    /// A text field's raw value (a variant's discriminator).
    pub fn text(&self, name: &str) -> Result<String> {
        self.field(name)
    }

    /// Whether the node came from a tree read that was complete: its children are filled and no
    /// listing was cut. A tree read that cut a listing (by `each`, or by the 1000 nodes of a tree)
    /// is not complete (OliviaDB/oliviadb#266): its lists hold only what was read, so an empty one
    /// is not "no children"; [`Raw::cuts`] names the cut listings and where each goes on.
    pub fn is_tree(&self) -> bool {
        self.v.get("children").is_some() && self.cuts().is_empty()
    }

    /// The listings a tree read cut (by `each`, or by the 1000 nodes of a tree) and where each
    /// goes on: the listing's path with the `next` to give to `after` (docs/network-api.md,
    /// Reads). An empty `next` is a listing the limit stopped before its first child: list it
    /// from its start. Empty when nothing was cut and in a node read.
    pub fn cuts(&self) -> Vec<Cut> {
        self.v["next"]
            .as_object()
            .map(|m| m.iter().filter_map(|(k, v)| v.as_str().map(|n| Cut { listing: k.clone(), next: n.to_string() })).collect())
            .unwrap_or_default()
    }

    /// The children of one type as a page of their listing: `next` is set when the tree read cut
    /// the listing (give it to `after` of the listing, as [`Cursor::next`]), `None` when the
    /// listing was read to its end.
    pub fn children_page<M: Model>(&self, type_name: &str) -> Result<Page<M>> {
        let at = format!("{}/{type_name}", self.v["path"].as_str().unwrap_or(""));
        let next = self.cuts().into_iter().find(|c| c.listing == at).map(|c| c.next);
        Ok(Page { nodes: self.children(type_name)?, next, version: version_of(self.v)?, one_state: true })
    }

    /// The children of one type, decoded: empty in a node read.
    pub fn children<M: Model>(&self, type_name: &str) -> Result<Vec<M>> {
        match self.v.get("children").and_then(|c| c.get(type_name)).and_then(|c| c.as_array()) {
            None => Ok(vec![]),
            Some(a) => a.iter().map(|v| M::from_raw(&self.sub(v))).collect(),
        }
    }
}

/// A listing that a tree read cut and where it goes on.
#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub struct Cut {
    /// The listing's path (`Customer/C9/Note`).
    pub listing: String,
    /// What a plain listing gives after the same last child; pass it as [`Cursor::next`] to
    /// `after`. Empty: the listing was not started, read it from its start.
    pub next: String,
}

/// A generated model of a node type.
pub trait Model: Sized {
    #[doc(hidden)]
    /// The type path (`Customer/Account`).
    const TYPE: &'static str;
    #[doc(hidden)]
    /// The layout id (`sha256:...`) of the type in the schema the code was generated from.
    const LAYOUT: &'static str;
    #[doc(hidden)]
    /// The model's fields as (number, name, type text): how a node written with another layout
    /// of the type is read ([`Raw::adapt`]).
    const FIELDS: &'static [(u32, &'static str, &'static str)];
    #[doc(hidden)]
    /// The wire names of the key parts, in order (generated code of 0.7 and later lists them; a typed
    /// [`Returning`] needs them to rebuild the node's key from its path).
    const KEY: &'static [&'static str] = &[];
    #[doc(hidden)]
    /// The names of the optional fields among them (generated code of 0.5.5 and later lists
    /// them): a node written by a layout that lacks one reads it as absent (`None`), where a
    /// required field reads as its type's default (OliviaDB/oliviadb#316). Code generated by an
    /// older release says nothing, and then every missing field reads as its default.
    const OPTIONAL: &'static [&'static str] = &[];
    #[doc(hidden)]
    /// The model of a node (checked with [`Raw::check`] first).
    fn decode(r: &Raw) -> Result<Self>;
    #[doc(hidden)]
    /// The node's fields, as a write would give them (for `update_checked`).
    fn to_fields(&self) -> Map<String, Value>;
    #[doc(hidden)]
    /// What an update cannot write: the key, the path, the child listings and the fields the
    /// profile masks, as text, for `update_checked` to refuse a change of them instead of
    /// dropping it (OliviaDB/oliviadb#339). `None`: this model does not say (hand-written ones;
    /// generated code written by an older generator), and nothing is checked.
    fn fixed(&self) -> Option<String> {
        None
    }
    #[doc(hidden)]
    fn from_raw(r: &Raw) -> Result<Self> {
        match r.adapt_optional(Self::TYPE, Self::LAYOUT, Self::FIELDS, Self::OPTIONAL)? {
            None => Self::decode(r),
            Some(v) => Self::decode(&r.sub(&v)),
        }
    }
}

/// A value of one of several node types, told apart by `type` (search hits).
#[doc(hidden)]
pub trait AnyModel: Sized {
    fn from_any(r: &Raw) -> Result<Self>;
}

// ---- paths ----

/// A path of the network API, built level by level; key parts are percent-encoded and joined
/// by `,`, a twin's ordinal follows `~` (`spec/path-keys.md`).
///
/// A path can carry a refusal ([`Path::usable`]): a generated `node()` of a model whose `path` is not
/// the one it was read with gives one. Its text is not the path of any node, every request made with
/// it returns the error before anything is sent, and the paths built from it carry the refusal too.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Path(String, Option<std::sync::Arc<str>>);

impl fmt::Debug for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Path").field(&self.0).finish()
    }
}

/// The text of a refused path: no node has it.
const REFUSED: &str = "!refused";

/// The path a generated model was read with (OliviaDB/oliviadb#557). Only the SDK fills it (the
/// generated `decode`); a model the program builds has the empty default, which `node()` refuses.
/// It takes no part in `==` and `Debug` of a model.
#[doc(hidden)]
#[derive(Clone, Default)]
pub struct Origin(Option<std::sync::Arc<str>>);

impl PartialEq for Origin {
    fn eq(&self, _: &Origin) -> bool {
        true
    }
}

impl Eq for Origin {}

impl fmt::Debug for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Origin")
    }
}

impl Origin {
    /// What a generated `node()` gives its handle: `path` when the model was read with it and its
    /// last level holds the model's key (`level`, `None` for a type without one); otherwise a path
    /// that refuses every request and names `handle` as what to use instead.
    #[doc(hidden)]
    pub fn path(&self, path: &Path, level: Option<&str>, type_name: &str, handle: &str) -> Path {
        let read = self.0.as_deref() == Some(path.0.as_str());
        let last = path.0.rsplit('/').next().unwrap_or("");
        let key = level.is_none_or(|k| last.strip_prefix(k).is_some_and(|rest| rest.is_empty() || rest.starts_with('~')));
        if read && key && path.1.is_none() {
            return path.clone();
        }
        let why = if read {
            format!(
                "the key of this {type_name} model was changed: its path {} names the node it was read from, and its key is {}",
                path.0,
                level.unwrap_or_default()
            )
        } else {
            format!("not the path this {type_name} model was read with (the program built the model, or set its path)")
        };
        Path(REFUSED.to_string(), Some(format!("{why}; nothing was sent: read the node again, or name it by {handle}").into()))
    }
}

impl Path {
    /// A path that refuses every request with `why`.
    pub(crate) fn refusal(why: String) -> Path {
        Path(REFUSED.to_string(), Some(why.into()))
    }

    /// Creates a root [`Path`] for aggregate type `aggregate`.
    pub fn root(aggregate: &str) -> Path {
        Path(enc(aggregate), None)
    }
    /// [`Error::Config`] with the reason when this path carries a refusal (see [`Path`]).
    pub fn usable(&self) -> Result<()> {
        // Code generated by 0.6.8 gives a path that starts with `!` and says why.
        match self.1.as_deref().or_else(|| self.0.strip_prefix('!')) {
            None => Ok(()),
            Some(why) => Err(Error::Config(why.to_string())),
        }
    }
    /// The error of a generated `try_node()` for a model with no path.
    #[doc(hidden)]
    pub fn never_read(type_name: &str, handle: &str) -> Error {
        Error::Config(format!("this {type_name} model was not read from the server (no path): name the node by {handle}"))
    }
    /// A node's level: its key parts.
    pub fn key<I, S>(mut self, parts: I) -> Path
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let p: Vec<String> = parts.into_iter().map(|s| enc(s.as_ref())).collect();
        if p.iter().any(String::is_empty) {
            // `Product/` is the listing of all products: the request is not sent.
            self.1 = Some(crate::error::EMPTY_KEY.into());
        }
        self.0.push('/');
        self.0.push_str(&p.join(","));
        self
    }
    /// A twin by its ordinal (after its key parts, or alone for an unkeyed type).
    pub fn ordinal(mut self, ord: &str) -> Path {
        if !self.0.ends_with('/') && self.0.rsplit('/').next().is_some_and(|l| l.is_empty() || !l.contains('~')) {
            self.0.push('~');
        }
        self.0.push_str(&enc(ord));
        self
    }
    /// A child type's level.
    pub fn child(mut self, ty: &str) -> Path {
        self.0.push('/');
        self.0.push_str(&enc(ty));
        self
    }
    /// A level given as its encoded text (a page's `next`, an ordinal level from a read).
    pub fn level(mut self, encoded: &str) -> Path {
        self.0.push('/');
        self.0.push_str(encoded);
        self
    }
    /// A path as the server names it (the `path` of a node or a write's answer).
    pub fn from_text(text: &str) -> Path {
        Path(text.to_string(), None)
    }
    /// Returns the encoded slash-separated path string.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Refuses a path that does not name `type_path` (`Customer/Account`): its levels alternate
    /// the type names and a key (a node: one key for each type name; a listing: the last type name
    /// has none). A typed path promises it addresses that type, so a path read from a request body
    /// or any other text (`Path::from_text`) must not name another one
    /// (OliviaDB/oliviadb#343). [`Error::Config`] otherwise.
    pub fn require_type(&self, type_path: &str, node: bool) -> Result<()> {
        self.usable()?;
        let types: Vec<&str> = type_path.split('/').collect();
        let levels: Vec<&str> = self.0.split('/').collect();
        let want = types.len() * 2 - usize::from(!node);
        let names_match = levels.iter().step_by(2).map(|n| dec(n)).eq(types.iter().map(|t| (*t).to_string()));
        if levels.len() != want || !names_match {
            return Err(Error::Config(format!("{}: not the path of a {} of {type_path}", self.0, if node { "node" } else { "listing" })));
        }
        Ok(())
    }
}

/// The path of the node a typed call names, checked to name the model's type.
fn typed_path<P: NodePath>(p: &P) -> Result<Path> {
    let path = p.path();
    path.require_type(<P::Model as Model>::TYPE, true)?;
    Ok(path)
}

/// The path of a node a write names: [`typed_path`], and not by position. A twin addressed
/// `Twin::At(n)` (`@n` in the path) is whichever is the n-th when the write arrives, so two
/// concurrent "delete the first note" delete two notes; a write names the twin by its ordinal
/// (`Twin::Ord`, stable), which a read gives (OliviaDB/oliviadb#352).
fn stable_path<P: NodePath>(p: &P) -> Result<Path> {
    let path = typed_path(p)?;
    if path.as_str().split('/').any(|l| l.contains('@')) {
        return Err(Error::Config(format!(
            "{path}: a write cannot address a twin by position (@n): it is whichever is n-th when the write arrives, and a concurrent insert or delete makes it another one; read the twin and use its ordinal (Twin::Ord)"
        )));
    }
    Ok(path)
}

fn dec(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && b.len() >= i + 3 {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A key part's text for a path: `key_part(&x)` for any [`Val`].
#[doc(hidden)]
pub fn key_part<T: Val>(v: &T) -> String {
    v.key_text()
}

/// A generated path to one node.
pub trait NodePath {
    /// Model type decoded from reads at this path.
    type Model: Model;
    /// Returns the canonical [`Path`] for this node.
    fn path(&self) -> Path;
}

/// A generated path to the nodes of one type under one parent (or the roots).
pub trait CollPath {
    /// Model type of nodes stored in this collection.
    type Model: Model;
    /// What an insert takes.
    type New: NewNode;
    /// Returns the canonical [`Path`] for this collection.
    fn path(&self) -> Path;
}

/// What an update of a node may change (generated per node type and profile).
pub trait Patch {
    #[doc(hidden)]
    /// `fields` (values set) and `add` (numbers added).
    fn body(&self) -> (Map<String, Value>, Map<String, Value>);
    #[doc(hidden)]
    /// The constraints of the fields it can set, as type descriptors (`("name", "string(20)")`);
    /// generated code lists them, and an update is refused before it is sent when a value
    /// breaks one ([`check_limits`]).
    fn limits(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }
    #[doc(hidden)]
    /// The fields (schema names) this patch type can set or add to, which `update_checked` consults:
    /// a changed field outside the list is refused before sending, as the server would refuse it
    /// with a 403 at commit (OliviaDB/oliviadb#339). `None`: not listed (nothing is checked).
    fn granted() -> Option<&'static [&'static str]>
    where
        Self: Sized,
    {
        None
    }
    #[doc(hidden)]
    /// [`Patch::limits`] without a value, for `update_checked`.
    fn field_limits() -> &'static [(&'static str, &'static str)]
    where
        Self: Sized,
    {
        &[]
    }
}

/// A new node: its level (key parts) and its fields.
pub trait NewNode {
    /// The new node's level, encoded; `None` for an unkeyed type (the server adds a twin).
    fn level(&self) -> Option<String>;
    /// Returns the non-key field map to send in the insert request body.
    fn fields(&self) -> Map<String, Value>;
    /// The constraints of its fields, as type descriptors (`("name", "string(20)")`).
    fn limits(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }
    /// Checks the fields against their constraints, as the server does on a write: the UTF-8
    /// bytes of a `string(n)`, the digits and fraction digits of a `decimal(p,s)`, the range of an
    /// integer, the length of `bytes(n)`. Every write calls it before anything is sent; call it
    /// yourself to validate input early. A required field cannot be missing: its Rust type is
    /// not an `Option`. The failure is the 422 the server would answer
    /// ([`ErrorKind::InvalidRequest`], whose
    /// [`Error::field`] names the field).
    fn validate(&self) -> Result<()> {
        check_limits(self.limits(), &self.fields())
    }
}

/// Refuses a value that breaks its field's constraint (OliviaDB/oliviadb#120): `fields` are the
/// values as the network API writes them, `limits` the descriptors of the generated code.
/// The server enforces the same on every write; this fails first, with the same 422.
#[doc(hidden)]
pub fn check_limits(limits: &[(&str, &str)], fields: &Map<String, Value>) -> Result<()> {
    for (name, limit) in limits {
        let Some(v) = fields.get(*name) else { continue };
        if let Some(why) = limit_violation(limit, v) {
            return Err(Error::Api(crate::error::Problem {
                kind: "https://olivia-db.com/problems/invalid-request".into(),
                title: "invalid request".into(),
                status: 422,
                detail: format!("{name}: {why}"),
                retryable: false,
                version: None,
                members: Some(Box::new(crate::error::Members {
                    field: Some((*name).to_string()),
                    limit: string_type(limit).map(|t| t.0 as u64),
                    ..Default::default()
                })),
            }));
        }
    }
    Ok(())
}

/// `string(n)`, `string(n chars)` and either with `,collation`: n, whether it counts characters, and the collation.
fn string_type(t: &str) -> Option<(usize, bool, &str)> {
    let args = t.strip_prefix("string(")?.strip_suffix(')')?;
    let (n, collation) = args.split_once(',').unwrap_or((args, ""));
    let (n, chars) = match n.strip_suffix(" chars") {
        Some(n) => (n, true),
        None => (n, false),
    };
    Some((n.trim().parse().ok()?, chars, collation.trim()))
}

/// `string(n)` or `string(n chars)` to `string(m chars)` of the same collation, m at least n: the widening of
/// `spec/schema.md` 4.17, which reads either way (`spec/sdk-dsl.md` 1).
fn widens_to_chars(from: &str, to: &str) -> bool {
    matches!((string_type(from), string_type(to)), (Some((n, _, a)), Some((m, true, b))) if m >= n && a == b)
}

/// Why `v` breaks `limit` (a type descriptor), or `None`.
fn limit_violation(limit: &str, v: &Value) -> Option<String> {
    let args = |s: &str| -> Option<Vec<u32>> { s.split(',').map(|x| x.trim().parse().ok()).collect() };
    if let Some((n, chars, _)) = string_type(limit) {
        let text = v.as_str()?;
        // a `chars` limit counts Unicode scalar values (`spec/schema.md` 4.17)
        let (size, unit) = if chars { (text.chars().count(), "characters") } else { (text.len(), "bytes of UTF-8") };
        return (size > n).then(|| format!("{size} {unit}, at most {n}"));
    }
    if let Some(n) = limit.strip_prefix("bytes(").and_then(|r| r.strip_suffix(')')) {
        let n: usize = n.trim().parse().ok()?;
        let s = v.as_str()?;
        return (s.len() != 2 * n).then(|| format!("{} bytes, bytes({n}) wants {n}", s.len() / 2));
    }
    if let Some(a) = limit.strip_prefix("decimal(").and_then(|r| r.strip_suffix(')')) {
        let a = args(a)?;
        let (prec, scale) = (*a.first()? as usize, *a.get(1)? as usize);
        let text = match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => return None,
        };
        let body = text.trim_start_matches(['+', '-']);
        let (ip, fp) = body.split_once('.').unwrap_or((body, ""));
        if fp.len() > scale {
            return Some(format!("\"{text}\" has more than {scale} fraction digits"));
        }
        let digits = format!("{ip}{fp:0<scale$}");
        if digits.trim_start_matches('0').len() > prec {
            return Some(format!("\"{text}\" has more than {prec} digits"));
        }
        return None;
    }
    let (unsigned, bits) = match limit.strip_prefix("uint") {
        Some(b) => (true, b),
        None => (false, limit.strip_prefix("int")?),
    };
    let bits: u32 = bits.parse().ok()?;
    let x: i128 = match v {
        Value::Number(n) => n.as_i64().map(i128::from).or_else(|| n.as_u64().map(i128::from))?,
        Value::String(s) => s.parse().ok()?,
        _ => return None,
    };
    let (lo, hi) = if unsigned { (0, (1i128 << bits) - 1) } else { (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1) };
    (x < lo || x > hi).then(|| format!("{x} is outside {lo}..={hi}"))
}

/// Grants: the generated code implements these on a path only when the profile it was
/// generated for grants the operation (all of them without `--profile`), so that an operation
/// the profile does not grant does not compile.
pub trait CanGet: NodePath {}
/// Marker trait for a node path whose access profile grants subtree reads (`tree = true`).
pub trait CanTree: NodePath {}
/// Marker trait for a node path whose access profile grants updates.
pub trait CanUpdate: NodePath {
    /// Patch type accepted by updates on this node.
    type Patch: Patch;
}
/// Marker trait for a node path whose access profile grants deletes.
pub trait CanDelete: NodePath {}
/// A comparison of a transaction's `check` (`spec`: network API, "Writes").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmp {
    /// Equal (`eq`).
    Eq,
    /// Not equal (`ne`).
    Ne,
    /// Strictly greater than (`gt`).
    Gt,
    /// Greater than or equal (`ge`).
    Ge,
    /// Strictly less than (`lt`).
    Lt,
    /// Less than or equal (`le`).
    Le,
}

impl Cmp {
    fn wire(self) -> &'static str {
        match self {
            Cmp::Eq => "eq",
            Cmp::Ne => "ne",
            Cmp::Gt => "gt",
            Cmp::Ge => "ge",
            Cmp::Lt => "lt",
            Cmp::Le => "le",
        }
    }
}

/// The conditions of a `check`: the field values a node must hold (generated per node type:
/// one builder method per field the profile shows and does not mask).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Where(Vec<(String, Cmp, Value)>);

impl Where {
    /// `field cmp value`; `Cmp::Eq` alone on a field is written as the plain value. Several
    /// comparisons on one field are all kept (`{"posted": {"ge": a, "le": b}}`: a range);
    /// the same comparison given twice on a field keeps the later value (OliviaDB/oliviadb#316).
    pub fn with<T: Val>(mut self, field: &str, cmp: Cmp, v: &T) -> Where {
        let j = v.to_json();
        match self.0.iter_mut().find(|(f, c, _)| f == field && *c == cmp) {
            Some(slot) => slot.2 = j,
            None => self.0.push((field.to_string(), cmp, j)),
        }
        self
    }

    /// `field` compared with no value (`Cmp::Eq`: it is absent; `Cmp::Ne`: it has one), which
    /// generated code offers for an optional field as `x_is_none()` and `x_is_some()`.
    #[doc(hidden)]
    pub fn null(mut self, field: &str, cmp: Cmp) -> Where {
        match self.0.iter_mut().find(|(f, c, _)| f == field && *c == cmp) {
            Some(slot) => slot.2 = Value::Null,
            None => self.0.push((field.to_string(), cmp, Value::Null)),
        }
        self
    }

    /// The conditions as the JSON object the server takes.
    fn json(&self) -> Value {
        let mut m = Map::new();
        for (field, cmp, j) in &self.0 {
            let n = self.0.iter().filter(|(f, ..)| f == field).count();
            if n == 1 && *cmp == Cmp::Eq && !j.is_object() {
                m.insert(field.clone(), j.clone());
            } else {
                let e = m.entry(field.clone()).or_insert_with(|| Value::Object(Map::new()));
                if let Value::Object(o) = e {
                    o.insert(cmp.wire().to_string(), j.clone());
                }
            }
        }
        Value::Object(m)
    }

    /// The `where` parameter's text.
    pub fn text(&self) -> String {
        self.json().to_string()
    }
}

/// An operand of a comparison in a condition of a write, computed from the node (OliviaDB/oliviadb#321):
/// a literal, one of the node's own fields (by the name the schema gives it), the negation, sum or
/// difference of operands, or the first of several that has a value. It is a [`Val`], so
/// `Where::default().with("balance", Cmp::Ge, &Operand::field("overdraft").negated())` compares a field
/// with another. A field with no value makes a comparison unknown, which is not true: use
/// [`Operand::coalesce`] where a missing value should mean something (`docs/write-conditions.md`).
#[derive(Debug, Clone, PartialEq)]
pub enum Operand {
    /// Constant literal JSON value.
    Lit(Value),
    /// Value of the named field on the node being written.
    Field(String),
    /// The field of another node, read in the same transaction: its path and the field.
    FieldOf(String, String),
    /// Arithmetic negation of an operand.
    Neg(Box<Operand>),
    /// Sum of a list of operands.
    Plus(Vec<Operand>),
    /// Difference between two operands (`left - right`).
    Minus(Box<Operand>, Box<Operand>),
    /// First operand in the list that evaluates to a non-null value.
    Coalesce(Vec<Operand>),
}

impl Operand {
    /// A literal: any value the generated code writes (a decimal, a string, ...).
    pub fn lit<T: Val>(v: &T) -> Operand {
        Operand::Lit(v.to_json())
    }
    /// The node's own field `name`.
    pub fn field(name: &str) -> Operand {
        Operand::Field(name.to_string())
    }
    /// The field `name` of another node, read in the same transaction (`spec/native-protocol.md`
    /// 4.11, capability `txn.condition-of`): `Where::default().with("currency", Cmp::Eq,
    /// &Operand::field_of(&other, "currency"))`.
    pub fn field_of(node: &impl NodePath, name: &str) -> Operand {
        Operand::FieldOf(node.path().to_string(), name.to_string())
    }
    /// Minus this operand.
    pub fn negated(self) -> Operand {
        Operand::Neg(Box::new(self))
    }
    /// The sum of 2 to 8 operands (`Error::Config` for another count).
    pub fn plus(xs: impl IntoIterator<Item = Operand>) -> Result<Operand> {
        let xs: Vec<Operand> = xs.into_iter().collect();
        if !(2..=8).contains(&xs.len()) {
            return Err(Error::Config("plus takes 2 to 8 operands".into()));
        }
        Ok(Operand::Plus(xs))
    }
    /// This operand minus `other`.
    pub fn minus(self, other: Operand) -> Operand {
        Operand::Minus(Box::new(self), Box::new(other))
    }
    /// The first operand that has a value (`Error::Config` for none).
    pub fn coalesce(xs: impl IntoIterator<Item = Operand>) -> Result<Operand> {
        let xs: Vec<Operand> = xs.into_iter().collect();
        if xs.is_empty() {
            return Err(Error::Config("coalesce takes operands".into()));
        }
        Ok(Operand::Coalesce(xs))
    }
    fn wire(&self) -> Value {
        match self {
            Operand::Lit(v) => v.clone(),
            Operand::Field(f) => json!({"field": f}),
            Operand::FieldOf(node, f) => json!({"field": f, "of": node}),
            Operand::Neg(x) => json!({"neg": x.wire()}),
            Operand::Plus(xs) => json!({"plus": xs.iter().map(Operand::wire).collect::<Vec<_>>()}),
            Operand::Minus(a, b) => json!({"minus": [a.wire(), b.wire()]}),
            Operand::Coalesce(xs) => json!({"coalesce": xs.iter().map(Operand::wire).collect::<Vec<_>>()}),
        }
    }
}

impl Val for Operand {
    fn from_json(_: &Value) -> Option<Self> {
        None
    }
    fn to_json(&self) -> Value {
        self.wire()
    }
}

/// A condition the schema declares on a node type (`condition NAME`, `spec/schema.md` 4.21). The
/// generated code has one enum per type (`AccountCondition`): ask for its values with
/// [`Guards::require`], and match a refusal back with [`DeclaredCondition::of`].
pub trait DeclaredCondition: Copy + Send + Sync + 'static {
    /// The type path of the node type that declares them.
    const TPATH: &'static str;
    /// The condition's name in the schema.
    fn name(self) -> &'static str;
    /// The condition of a name; `None` for one this code does not know.
    fn from_name(name: &str) -> Option<Self>;
    /// The condition of this type that `e` refused (412 `condition-failed`, `declared`): `None` for
    /// another error, a condition of another node type, or a name this code does not know.
    fn of(e: &Error) -> Option<Self> {
        let p = e.problem()?;
        if p.short_kind() != "condition-failed" || !p.declared() || type_of(p.path()?) != Self::TPATH {
            return None;
        }
        Self::from_name(p.condition_name()?)
    }
}

/// The type path of a node path: every other segment (`Customer/C1/Account/A1` is `Customer/Account`).
pub(crate) fn type_of(path: &str) -> String {
    path.split('/').step_by(2).collect::<Vec<_>>().join("/")
}

/// The conditions an `update` or `delete` states in the operation itself (OliviaDB/oliviadb#321;
/// `docs/write-conditions.md`): `where` holds of the node as it is, `after` of the node as the
/// operation leaves it, `if_version` refuses a lost update (with [`Guards::aggregate`] a change below
/// the node too), `returning` answers the values after the update in [`Written::values`]. A refusal is a
/// 412 that names the operation and the condition (`Refusal::Condition`, `Refusal::Stale`). No read comes
/// before the write. Use it with [`Db::update_guarded`], [`Txn::update_guarded`], [`Delete::guards`].
#[derive(Debug, Clone, Default)]
pub struct Guards {
    where_: Vec<Value>,
    after: Vec<Value>,
    /// Declared conditions: the type that declares each, and its name.
    require: Vec<(&'static str, &'static str)>,
    if_version: Option<Version>,
    aggregate: bool,
    returning: Option<Value>,
}

impl Guards {
    /// Creates an empty [`Guards`] set.
    pub fn new() -> Guards {
        Guards::default()
    }
    /// The node as it is must satisfy `w`.
    pub fn where_(mut self, w: Where) -> Guards {
        self.where_.push(w.json());
        self
    }
    /// As [`Guards::where_`], with a name that is echoed in the refusal
    /// (`Problem::condition_name`).
    pub fn where_named(mut self, name: &str, w: Where) -> Guards {
        self.where_.push(json!({"name": name, "cond": w.json()}));
        self
    }
    /// The node as the operation leaves it must satisfy `w`.
    pub fn after(mut self, w: Where) -> Guards {
        self.after.push(w.json());
        self
    }
    /// As [`Guards::after`], with a name.
    pub fn after_named(mut self, name: &str, w: Where) -> Guards {
        self.after.push(json!({"name": name, "cond": w.json()}));
        self
    }
    /// A condition the schema declares on the node's type must hold (`spec/native-protocol.md` 4.11,
    /// capability `txn.require`); the client refuses one of another type before sending anything.
    pub fn require<C: DeclaredCondition>(mut self, c: C) -> Guards {
        self.require.push((C::TPATH, c.name()));
        self
    }
    /// Refuse the operation when the node changed since `v`.
    pub fn if_version(mut self, v: Version) -> Guards {
        self.if_version = Some(v);
        self
    }
    /// The `if_version` guard covers the node and everything below it (an aggregate-sized subtree).
    pub fn aggregate(mut self) -> Guards {
        self.aggregate = true;
        self
    }
    /// Answer all the node's shown fields after the update (`update` only).
    pub fn returning_all(mut self) -> Guards {
        self.returning = Some(json!(true));
        self
    }
    /// Answer these fields after the update (`update` only; by the names the schema gives them).
    pub fn returning<S: AsRef<str>>(mut self, fields: impl IntoIterator<Item = S>) -> Guards {
        self.returning = Some(Value::Array(fields.into_iter().map(|f| json!(f.as_ref())).collect()));
        self
    }
    /// Whether it states anything.
    pub fn is_empty(&self) -> bool {
        self.where_.is_empty() && self.after.is_empty() && self.require.is_empty() && self.if_version.is_none() && self.returning.is_none() && !self.aggregate
    }

    fn list(items: &[Value], what: &str) -> Result<Value> {
        if items.len() > 16 {
            return Err(Error::Config(format!("{what}: at most 16 conditions")));
        }
        match items {
            [one] if one.get("cond").is_none() => Ok(one.clone()),
            _ => Ok(Value::Array(items.to_vec())),
        }
    }

    fn apply(&self, op: &mut Value, update: bool) -> Result<()> {
        if self.aggregate && self.if_version.is_none() {
            return Err(Error::Config("Guards::aggregate goes with if_version".into()));
        }
        if self.returning.is_some() && !update {
            return Err(Error::Config("returning is for an update".into()));
        }
        if !self.require.is_empty() {
            let node = type_of(op["path"].as_str().unwrap_or(""));
            if let Some((tpath, name)) = self.require.iter().find(|(t, _)| *t != node) {
                return Err(Error::Config(format!("require: {name} is a condition of {tpath}, not of {node}")));
            }
            op["require"] = Value::Array(self.require.iter().map(|(_, n)| json!(n)).collect());
        }
        if !self.where_.is_empty() {
            op["where"] = Guards::list(&self.where_, "where")?;
        }
        if !self.after.is_empty() {
            if !update {
                return Err(Error::Config("after is for an update".into()));
            }
            op["after"] = Guards::list(&self.after, "after")?;
        }
        if let Some(v) = self.if_version {
            op["if_version"] = json!(v.0.to_string());
            if self.aggregate {
                op["scope"] = json!("aggregate");
            }
        }
        if let Some(r) = &self.returning {
            op["returning"] = r.clone();
        }
        Ok(())
    }
}

/// A listing a filter may be put on (generated where the profile grants `list` and shows at
/// least one field): the builder of its conditions, as a `check`'s.
pub trait CanFilter: CanList {
    /// Generated filter condition builder for this collection's node type.
    type Where: From<Where> + Into<Where>;
}

/// A node on which a transaction may `check` field values (generated where the profile grants
/// `get` and shows at least one field).
pub trait CanCheck: NodePath {
    /// The generated builder of this type's conditions.
    type Where: From<Where> + Into<Where>;
}

/// A value an update of a transaction bound with `as` (`t.update_as`): a number the server
/// computed (`add`), usable as a key part of a later operation of the same transaction
/// (`t.insert_bound`) and read from the answer ([`Written::value`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bound {
    name: String,
    op: usize,
    field: String,
}

/// Marker trait for a collection path whose access profile grants listing.
pub trait CanList: CollPath {
    /// The profile's limit for a listing (`list <type> limit N`): what a listing without
    /// `.limit(n)` asks for, and the most `.limit(n)` may ask for. `None`: the server's default.
    const LIMIT: Option<u32> = None;
}
/// Marker trait for a collection path whose access profile grants inserts.
pub trait CanInsert: CollPath {}
/// Generated where the profile grants both `insert` and `update` of every field a new node sets
/// and the type has a unique key: `put` updates the node when it exists and inserts it when it
/// does not.
pub trait CanPut: CollPath {}

/// Types for the doctests that show the compiler warning on a request that is never sent.
#[doc(hidden)]
pub mod doc_fixture {
    use super::*;
    pub struct Note;
    impl Model for Note {
        const TYPE: &'static str = "Note";
        const LAYOUT: &'static str = "sha256:00";
        const FIELDS: &'static [(u32, &'static str, &'static str)] = &[];
        fn decode(_: &Raw) -> Result<Self> {
            Ok(Note)
        }
        fn to_fields(&self) -> Map<String, Value> {
            Map::new()
        }
    }
    pub struct NewNote;
    impl NewNode for NewNote {
        fn level(&self) -> Option<String> {
            None
        }
        fn fields(&self) -> Map<String, Value> {
            Map::new()
        }
    }
    pub struct Notes;
    impl CollPath for Notes {
        type Model = Note;
        type New = NewNote;
        fn path(&self) -> Path {
            Path::root("Note")
        }
    }
    impl CanInsert for Notes {}
    impl CanList for Notes {}
    pub struct NotePath;
    impl NodePath for NotePath {
        type Model = Note;
        fn path(&self) -> Path {
            Path::root("Note").key(["1"])
        }
    }
    impl CanDelete for NotePath {}
    impl CanGet for NotePath {}
    /// The key of a `Note`, as generated code writes it.
    #[derive(Debug, PartialEq)]
    pub struct NoteKey {
        pub id: String,
        pub n: i64,
    }
    impl NodePath for NoteKey {
        type Model = Note;
        fn path(&self) -> Path {
            Path::root("Note").key([format!("{},{}", self.id, self.n)])
        }
    }
    impl CanGet for NoteKey {}
    impl Keyed for Note {
        type Key = NoteKey;
        fn key_from_parts(parts: &[String]) -> Result<NoteKey> {
            if parts.len() != 2 {
                return Err(Error::Decode(format!("a reference to Note: {} key parts, not 2", parts.len())));
            }
            Ok(NoteKey { id: key_part_of(parts, 0, "Note")?, n: key_part_of(parts, 1, "Note")? })
        }
    }
    pub struct Refuse;
    impl crate::Transport for Refuse {
        fn send(&self, _: &str, _: &str, _: Option<&str>) -> Result<(u16, String)> {
            Err(Error::connect("fixture"))
        }
    }
    pub fn db() -> Db {
        Db::new(Conn::Http(Box::new(Refuse)))
    }
}

// ---- the connection ----

/// What requests go through: an HTTP transport (with its failover and retries) or a native
/// protocol connection.
pub enum Conn {
    /// HTTP/HTTPS transport (for example [`crate::Client`]).
    Http(Box<dyn Transport + Send + Sync>),
    /// Blocking binary native-protocol connection or reconnecting pool.
    Native(Native),
    /// A native connection on tokio ([`crate::native::AsyncNative`]); see [`AsyncConn`].
    #[cfg(feature = "async")]
    Async(AsyncConn),
}

/// A [`crate::native::AsyncNative`] as the connection of a typed [`Db`] (feature `async`,
/// OliviaDB/oliviadb#105). The typed builders are blocking calls, so a request is made from a
/// thread that is not a runtime worker (the blocking pool, as [`crate::aio::AsyncDb`] does) and
/// its transport work is done on the runtime the connection was made on: no thread per
/// connection, and when [`crate::aio::AsyncDb::run`]'s future is dropped the request in flight is
/// cancelled on the server (CANCEL), not just abandoned. Calling a builder's `send()` from a
/// runtime worker thread panics, as tokio's `block_on` does.
#[cfg(feature = "async")]
#[derive(Clone)]
pub struct AsyncConn {
    n: crate::native::AsyncNative,
    rt: tokio::runtime::Handle,
}

#[cfg(feature = "async")]
impl AsyncConn {
    /// `n`, with the current tokio runtime for its transport work (call it inside the runtime).
    pub fn new(n: crate::native::AsyncNative) -> AsyncConn {
        AsyncConn { n, rt: tokio::runtime::Handle::current() }
    }

    /// The connection.
    pub fn native(&self) -> &crate::native::AsyncNative {
        &self.n
    }

    /// `f` on the runtime, for a stream's next item (`None` at its end); not cancellable by [`Cancel`].
    fn block_opt<T>(&self, f: impl std::future::Future<Output = Option<T>>) -> Option<T> {
        self.rt.block_on(f)
    }

    /// Waits for `f` on the runtime, unless the current request was cancelled ([`Cancel`]).
    fn block<T>(&self, f: impl std::future::Future<Output = Result<T>>) -> Result<T> {
        let cancel = CANCEL.with(|c| c.borrow().clone());
        self.rt.block_on(async move {
            match cancel {
                None => f.await,
                Some(c) => tokio::select! {
                    r = f => r,
                    () = c.cancelled() => Err(Error::io("the request was cancelled (its future was dropped)")),
                },
            }
        })
    }
}

#[cfg(feature = "async")]
impl From<AsyncConn> for Conn {
    fn from(a: AsyncConn) -> Conn {
        Conn::Async(a)
    }
}

/// A flag a request's owner sets when it no longer waits for the answer; the requests a thread
/// makes while it is installed ([`Cancel::install`]) stop at once with an error and cancel on the
/// server.
#[cfg(feature = "async")]
#[derive(Default)]
pub struct Cancel {
    flag: std::sync::atomic::AtomicBool,
    notify: tokio::sync::Notify,
}

#[cfg(feature = "async")]
std::thread_local! {
    static CANCEL: std::cell::RefCell<Option<std::sync::Arc<Cancel>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(feature = "async")]
impl Cancel {
    /// The flag installed on this thread.
    pub(crate) fn current() -> Option<std::sync::Arc<Cancel>> {
        CANCEL.with(|c| c.borrow().clone())
    }
    /// An error when this thread's caller no longer waits: nothing further is sent for it.
    pub(crate) fn check() -> Result<()> {
        if Cancel::current().is_some_and(|c| c.flag.load(std::sync::atomic::Ordering::SeqCst)) {
            return Err(Error::io("the request was cancelled (its future was dropped): not sent"));
        }
        Ok(())
    }
    /// Cancels the in-flight request or stream associated with this token.
    pub fn cancel(&self) {
        self.flag.store(true, std::sync::atomic::Ordering::SeqCst);
        self.notify.notify_waiters();
    }
    async fn cancelled(&self) {
        loop {
            let n = self.notify.notified();
            if self.flag.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            n.await;
        }
    }
    /// Makes this thread's requests cancellable by `c` until the guard is dropped.
    pub fn install(c: &std::sync::Arc<Cancel>) -> CancelGuard {
        CANCEL.with(|x| *x.borrow_mut() = Some(c.clone()));
        CancelGuard
    }
}

/// See [`Cancel::install`].
#[cfg(feature = "async")]
pub struct CancelGuard;

#[cfg(feature = "async")]
impl Drop for CancelGuard {
    fn drop(&mut self) {
        CANCEL.with(|x| *x.borrow_mut() = None);
    }
}

#[cfg(feature = "http")]
impl From<crate::Client> for Conn {
    fn from(c: crate::Client) -> Conn {
        Conn::Http(Box::new(c))
    }
}

impl From<Native> for Conn {
    fn from(n: Native) -> Conn {
        Conn::Native(n)
    }
}

/// Polls a future that never waits (the `async` primitives over a blocking connection) to its
/// end. A future that is not ready after one poll is a bug of this crate, reported as an error.
fn poll_ready<T>(f: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    let mut f = std::pin::pin!(f);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    match f.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(r) => r,
        std::task::Poll::Pending => Err(Error::Config("internal error: a blocking connection's request did not finish at once".into())),
    }
}

pub(crate) fn api(status: u16, body: &Value) -> Error {
    Error::Api(Problem::from_response(status, &body.to_string()))
}

fn query(params: &[(&str, String)]) -> String {
    let mut q = crate::typed::Query::default();
    for (k, v) in params {
        q.add(k, v);
    }
    q.as_str().to_string()
}

impl Conn {
    pub(crate) fn http(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let Conn::Http(t) = self else { unreachable!() };
        let b = body.map(|v| v.to_string());
        let (st, text) = t.send(method, path, b.as_deref())?;
        crate::typed::decode(method, path, st, &text)
    }

    /// Runs a request made of this connection's `async` primitives to its end on the calling
    /// thread: over HTTP and the blocking native client the primitives never wait, so one poll
    /// finishes them; over [`AsyncConn`] the runtime drives the future (and a [`Cancel`] stops it).
    pub(crate) fn drive<T>(&self, f: impl std::future::Future<Output = Result<T>>) -> Result<T> {
        match self {
            #[cfg(feature = "async")]
            Conn::Async(a) => a.block(f),
            _ => poll_ready(f),
        }
    }

    /// Whether `send_async` and the other `*_async` methods can run: only over a native
    /// connection on tokio, where a request is socket work on the runtime and holds no thread.
    #[cfg(feature = "async")]
    pub(crate) fn require_async(&self) -> Result<()> {
        match self {
            Conn::Async(_) => Ok(()),
            _ => Err(Error::Config(
                "an async request needs a Db over a native connection on tokio (AsyncDb::native); over HTTP or the blocking native client use AsyncDb::run, which runs the blocking request on tokio's blocking pool".into(),
            )),
        }
    }

    /// A node, tree or listing as the network API's JSON (rows given in that form).
    pub(crate) async fn read(&self, path: &Path, params: &[(&str, String)], listing: bool) -> Result<Value> {
        path.usable()?;
        match self {
            Conn::Http(_) => self.http("GET", &format!("/v1/aggregates/{path}{}", query(params)), None),
            Conn::Native(n) => {
                let p: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
                n.get(path.as_str(), &p)?.to_json(listing)
            }
            #[cfg(feature = "async")]
            Conn::Async(a) => {
                let p: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
                a.n.get(path.as_str(), &p).await?.to_json(listing)
            }
        }
    }

    /// A node as the network API's JSON (the version 2 handle, OliviaDB/oliviadb#565).
    pub(crate) fn v2_read(&self, path: &str, as_of: Option<String>) -> Result<Value> {
        let q: Vec<(&'static str, String)> = as_of.into_iter().map(|v| ("as_of", v)).collect();
        self.drive(self.read(&Path::from_text(path), &q, false))
    }

    /// A node with its subtree (`?tree=true`) as the network API's JSON.
    pub(crate) fn v2_tree(&self, path: &str, q: &[(&'static str, String)]) -> Result<Value> {
        self.drive(self.read(&Path::from_text(path), q, false))
    }

    /// A page of a listing as the network API's JSON.
    pub(crate) fn v2_list(&self, path: &str, q: &[(&'static str, String)]) -> Result<Value> {
        self.drive(self.read(&Path::from_text(path), q, true))
    }

    /// A count or aggregate of a listing (a JSON answer on both transports).
    pub(crate) fn v2_total(&self, path: &str, q: &[(&'static str, String)]) -> Result<Value> {
        self.drive(self.count_read(false, path, q))
    }

    pub(crate) fn v2_lookup_page(&self, index: &str, q: &[(&'static str, String)]) -> Result<IndexPage> {
        self.drive(self.lookup_page(index, q))
    }

    /// The reads of the version 2 handle beyond a node and a find.
    pub(crate) fn v2_batch_get(&self, body: &Value) -> Result<Value> {
        self.drive(self.batch_get(body))
    }

    pub(crate) fn v2_lookup(&self, index: &str, key: &str) -> Result<Vec<(String, String, Option<Value>)>> {
        self.drive(self.lookup(index, key))
    }

    pub(crate) fn v2_search(&self, aggregate: &str, body: &Value) -> Result<Vec<(Value, f64)>> {
        self.drive(self.search(aggregate, body))
    }

    pub(crate) fn v2_vector_search(&self, index: &str, body: &Value) -> Result<Value> {
        let (status, v) = match self {
            Conn::Http(_) => return self.drive(async { self.http("POST", &format!("/v1/vector-search/{}", enc(index)), Some(body)) }),
            Conn::Native(n) => n.vector_search(index, body)?,
            #[cfg(feature = "async")]
            Conn::Async(a) => self.drive(a.n.vector_search(index, body))?,
        };
        if (200..300).contains(&status) {
            Ok(v)
        } else {
            Err(api(status, &v))
        }
    }

    /// `POST /v1/txn` for the version 2 handle.
    pub(crate) fn v2_txn(&self, body: &Value) -> Result<Value> {
        #[cfg(feature = "async")]
        Cancel::check()?;
        self.drive(self.txn(body))
    }

    /// `GET /v1/find/{type}` as JSON for the version 2 handle: over HTTP the key values are percent-encoded
    /// to join them and every query value again; the native protocol sends the first form.
    pub(crate) fn v2_find(&self, type_path: &str, by: &[&str], key: &[&str], params: &[(&str, String)]) -> Result<Value> {
        match self {
            Conn::Native(n) => {
                let p: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
                match n.find(type_path, by, key, &p)? {
                    (st, v) if (200..300).contains(&st) => Ok(v),
                    (st, v) => Err(api(st, &v)),
                }
            }
            #[cfg(feature = "async")]
            Conn::Async(a) => {
                let p: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
                match self.drive(async { a.n.find(type_path, by, key, &p).await })? {
                    (st, v) if (200..300).contains(&st) => Ok(v),
                    (st, v) => Err(api(st, &v)),
                }
            }
            Conn::Http(_) => {
                if by.is_empty() || by.len() != key.len() {
                    return Err(Error::Config("find: one value in key for each field in by".into()));
                }
                let mut q: Vec<(&str, String)> = params.to_vec();
                q.push(("by", by.join(",")));
                q.push(("key", key.iter().map(|k| enc(k)).collect::<Vec<_>>().join(",")));
                let path = type_path.split('/').map(enc).collect::<Vec<_>>().join("/");
                self.http("GET", &format!("/v1/find/{path}{}", query(&q)), None)
            }
        }
    }

    /// `POST /v1/aggregates:batchGet`.
    pub(crate) async fn batch_get(&self, body: &Value) -> Result<Value> {
        match self {
            Conn::Http(_) => self.http("POST", "/v1/aggregates:batchGet", Some(body)),
            Conn::Native(n) => match n.batch_get(body)? {
                (st, v) if (200..300).contains(&st) => Ok(v),
                (st, v) => Err(api(st, &v)),
            },
            #[cfg(feature = "async")]
            Conn::Async(a) => match a.n.batch_get(body).await? {
                (st, v) if (200..300).contains(&st) => Ok(v),
                (st, v) => Err(api(st, &v)),
            },
        }
    }

    /// A write of one node. Under an idempotency key (header `Idempotency-Key`, native parameter
    /// `idempotency-key`) it is sent again after an unknown outcome, as a keyed transaction is.
    /// A write of one node under a transaction handle the caller made: sent once.
    async fn write_handled(&self, method: &str, path: &Path, body: &Value, txn_id: &str) -> Result<Value> {
        let route = format!("/v1/aggregates/{path}");
        let (st, v) = match self {
            Conn::Http(t) => {
                let (st, text) = t.send_handled(method, &route, Some(&body.to_string()), txn_id)?;
                return crate::typed::decode(method, &route, st, &text);
            }
            Conn::Native(n) => n.write_handled(method, path.as_str(), body, txn_id)?,
            #[cfg(feature = "async")]
            Conn::Async(a) => a.n.write_handled(method, path.as_str(), body, txn_id).await?,
        };
        if (200..300).contains(&st) {
            Ok(v)
        } else {
            Err(api(st, &v))
        }
    }

    pub(crate) async fn write(&self, method: &str, path: &Path, body: &Value, key: Option<&str>, txn_id: Option<&str>) -> Result<Value> {
        path.usable()?;
        if let Some(h) = txn_id {
            one_of(key)?;
            return self.write_handled(method, path, body, h).await;
        }
        match key {
            None => self.write_once(method, path, body, None).await,
            Some(k) => {
                let k = check_idempotency_key(k)?;
                self.resending(|| self.write_once(method, path, body, Some(k))).await
            }
        }
    }

    async fn write_once(&self, method: &str, path: &Path, body: &Value, key: Option<&str>) -> Result<Value> {
        if let Some(k) = key {
            let route = format!("/v1/aggregates/{path}");
            let (st, v) = match self {
                Conn::Http(t) => {
                    let (st, text) = t.send_keyed(method, &route, Some(&body.to_string()), k)?;
                    return crate::typed::decode(method, &route, st, &text);
                }
                Conn::Native(n) => n.write_keyed(method, path.as_str(), body, k)?,
                #[cfg(feature = "async")]
                Conn::Async(a) => a.n.write_keyed(method, path.as_str(), body, k).await?,
            };
            return if (200..300).contains(&st) { Ok(v) } else { Err(api(st, &v)) };
        }
        match self {
            Conn::Http(_) => self.http(method, &format!("/v1/aggregates/{path}"), Some(body)),
            Conn::Native(n) => match n.write(method, path.as_str(), body)? {
                (st, v) if (200..300).contains(&st) => Ok(v),
                (st, v) => Err(api(st, &v)),
            },
            #[cfg(feature = "async")]
            Conn::Async(a) => match a.n.write(method, path.as_str(), body).await? {
                (st, v) if (200..300).contains(&st) => Ok(v),
                (st, v) => Err(api(st, &v)),
            },
        }
    }

    /// `POST /v1/txn`. A transaction under an idempotency key whose outcome is unknown (504, or the
    /// connection lost after sending) is sent again under the key, at most [`KEYED_RESENDS`] times:
    /// the server answers the stored result or applies it once. A later copy that could not be sent
    /// or was not done leaves the outcome of the first unknown (OliviaDB/oliviadb#322, #659).
    pub(crate) async fn txn(&self, body: &Value) -> Result<Value> {
        if !body["idempotency_key"].is_string() {
            return self.txn_once(body).await;
        }
        self.resending(|| self.txn_once(body)).await
    }

    /// A `lookup` request: the key's stored result, `None` when the key has committed nothing. A
    /// server before 0.7 refuses `lookup` in its own words, so a 422 is not read: such a server also
    /// lacks the capability (spec `sdk-dsl.md` 3). When the capabilities cannot be read, the refusal
    /// stands.
    pub(crate) async fn stored(&self, body: &Value) -> Result<Option<Value>> {
        match self.txn(body).await {
            Ok(v) => Ok(Some(v)),
            Err(Error::Api(p)) if p.status == 404 && p.short_kind() == "not-found" => Ok(None),
            Err(Error::Api(p)) if p.status == 422 && self.answers_lookup().await == Some(false) => {
                Err(Error::NotSupported(format!("txn_result needs a server of 0.7 or later (capability {LOOKUP_CAPABILITY})")))
            }
            Err(e) => Err(e),
        }
    }

    /// Whether the server lists [`LOOKUP_CAPABILITY`]; `None` when that could not be asked.
    async fn answers_lookup(&self) -> Option<bool> {
        match self {
            Conn::Http(_) => {
                let caps = self.http("GET", "/v1/capabilities", None).ok()?;
                Some(caps["features"].as_array()?.iter().any(|f| f == LOOKUP_CAPABILITY))
            }
            Conn::Native(n) => n.ready().ok().map(|r| r.txn_lookup),
            #[cfg(feature = "async")]
            Conn::Async(a) => a.native().ready().await.ok().map(|r| r.txn_lookup),
        }
    }

    /// [`Conn::stored`] for the handles of API 2, which a cancelled call does not send.
    pub(crate) fn v2_stored(&self, body: &Value) -> Result<Option<Value>> {
        #[cfg(feature = "async")]
        Cancel::check()?;
        self.drive(self.stored(body))
    }

    /// A request under an idempotency key, sent again while its outcome is unknown.
    async fn resending<F>(&self, mut once: impl FnMut() -> F) -> Result<Value>
    where
        F: std::future::Future<Output = Result<Value>>,
    {
        let mut unknown: Option<Error> = None;
        let mut last_refusal: Option<Error> = None;
        let mut pause = std::time::Duration::from_millis(100);
        for sent in 0..=KEYED_RESENDS {
            match once().await {
                Err(e) if e.outcome_unknown() => {
                    unknown = Some(e);
                    last_refusal = None;
                }
                // Refused for its credential now: that says nothing about the first copy.
                Err(e) if unknown.is_some() && e.status() == Some(401) => {
                    last_refusal = Some(e);
                    break;
                }
                // Nor does another refusal of this copy, retryable or not.
                Err(e) if unknown.is_some() && (e.retryable() || matches!(e.status(), Some(429 | 503))) => {
                    last_refusal = Some(e);
                }
                r => return r,
            }
            if sent < KEYED_RESENDS {
                self.pause(pause).await;
                pause *= 2;
            }
        }
        let first = unknown.expect("the loop ends only after an unknown outcome");
        match last_refusal {
            Some(refused) => {
                let txn_id = first.txn_id().map(str::to_owned);
                let head = match &first {
                    Error::Io(c) => c.to_string(),
                    o => o.to_string(),
                };
                let tail = match &refused {
                    Error::Connect(c) => c.to_string(),
                    Error::Closed => "the client was closed".to_string(),
                    Error::Token(e) => format!("the token function failed: {e}"),
                    o => o.to_string(),
                };
                Err(Error::io(format!("{head}; then {tail}")).carrying(txn_id.as_deref()))
            }
            None => Err(first),
        }
    }

    pub(crate) async fn pause(&self, d: std::time::Duration) {
        match self {
            #[cfg(feature = "async")]
            Conn::Async(_) => tokio::time::sleep(d).await,
            _ => std::thread::sleep(d),
        }
    }

    async fn txn_once(&self, body: &Value) -> Result<Value> {
        match self {
            Conn::Http(t) => {
                let b = body.to_string();
                // Under a key, or only asking what became of a write (`lookup`): safe to send again.
                let again = body["idempotency_key"].is_string() || body["lookup"] == true;
                let (st, text) = if again { t.send_idempotent("POST", "/v1/txn", Some(&b))? } else { t.send("POST", "/v1/txn", Some(&b))? };
                crate::typed::decode("POST", "/v1/txn", st, &text)
            }
            Conn::Native(n) => match n.txn(body)? {
                (st, v) if (200..300).contains(&st) => Ok(v),
                (st, v) => Err(api(st, &v)),
            },
            #[cfg(feature = "async")]
            Conn::Async(a) => match a.n.txn(body).await? {
                (st, v) if (200..300).contains(&st) => Ok(v),
                (st, v) => Err(api(st, &v)),
            },
        }
    }

    /// The JSON answer of a `count=true` read of a listing (`lookup`: false) or an index.
    async fn count_read(&self, lookup: bool, path: &str, params: &[(&str, String)]) -> Result<Value> {
        let mut params = params.to_vec();
        params.push(("count", "true".to_string()));
        match self {
            Conn::Http(_) => {
                let head = if lookup { format!("/v1/lookup/{}", enc(path)) } else { format!("/v1/aggregates/{path}") };
                self.http("GET", &format!("{head}{}", query(&params)), None)
            }
            Conn::Native(n) => {
                let p: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
                n.count(lookup, path, &p)
            }
            #[cfg(feature = "async")]
            Conn::Async(a) => {
                let p: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
                a.n.count(lookup, path, &p).await
            }
        }
    }

    /// A lookup's results as (indexed path, record path, root node in JSON form).
    ///
    /// Every hit: the server answers a page (100 hits by default) and a `next` cursor, which is
    /// followed until there is none, so a key with more hits than a page is not cut short
    /// (OliviaDB/oliviadb#306).
    async fn lookup(&self, index: &str, key: &str) -> Result<Vec<(String, String, Option<Value>)>> {
        let mut p = if key.is_empty() { vec![] } else { vec![("key", key.to_string())] };
        let mut all = vec![];
        loop {
            let (hits, next, _) = self.lookup_page(index, &p).await?;
            all.extend(hits);
            let Some(next) = next else { return Ok(all) };
            if p.iter().any(|(k, v)| *k == "after" && *v == next) {
                return Err(Error::Decode(format!("lookup {index}: the server gave the same next cursor twice")));
            }
            p.retain(|(k, _)| *k != "after");
            p.push(("after", next));
        }
    }

    /// A page of an index: the hits, the `next` cursor and the version.
    #[allow(clippy::type_complexity)]
    pub(crate) async fn lookup_page(&self, index: &str, params: &[(&str, String)]) -> Result<(Vec<(String, String, Option<Value>)>, Option<String>, u64)> {
        match self {
            Conn::Http(_) => {
                let v = self.http("GET", &format!("/v1/lookup/{}{}", enc(index), query(params)), None)?;
                let hits: Vec<(String, String, Option<Value>)> = v["results"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|h| {
                                (
                                    h["path"].as_str().unwrap_or("").to_string(),
                                    h["record"].as_str().unwrap_or("").to_string(),
                                    h.get("root").cloned().filter(|r| !r.is_null()),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Ok((hits, v["next"].as_str().map(String::from), version_of(&v)?.0))
            }
            Conn::Native(n) => {
                let p: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
                let rows = n.lookup(index, &p)?;
                Conn::lookup_rows(&rows)
            }
            #[cfg(feature = "async")]
            Conn::Async(a) => {
                let p: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
                let rows = a.n.lookup(index, &p).await?;
                Conn::lookup_rows(&rows)
            }
        }
    }

    #[allow(clippy::type_complexity)]
    fn lookup_rows(rows: &crate::native::Rows) -> Result<(Vec<(String, String, Option<Value>)>, Option<String>, u64)> {
        let mut out = vec![];
        for e in rows.entries() {
            match e? {
                crate::native::Entry::Node(node) => {
                    let root = Value::Object(node.to_json("", true)?);
                    let record = root["path"].as_str().unwrap_or("").to_string();
                    out.push((node.hit.map(String::from).unwrap_or_else(|| record.clone()), record, Some(root)));
                }
                crate::native::Entry::Paths(record, hit) => out.push((hit.to_string(), record.to_string(), None)),
            }
        }
        Ok((out, rows.next.clone(), rows.version.ok_or_else(|| Error::Decode("lookup: no version in the answer".into()))?))
    }

    async fn search(&self, aggregate: &str, body: &Value) -> Result<Vec<(Value, f64)>> {
        match self {
            Conn::Http(_) => {
                let v = self.http("POST", &format!("/v1/search/{}", enc(aggregate)), Some(body))?;
                Ok(v["results"].as_array().map(|a| a.iter().map(|h| (h.clone(), h["score"].as_f64().unwrap_or(0.0))).collect()).unwrap_or_default())
            }
            Conn::Native(n) => Conn::search_rows(&n.search(aggregate, body)?),
            #[cfg(feature = "async")]
            Conn::Async(a) => Conn::search_rows(&a.n.search(aggregate, body).await?),
        }
    }

    fn search_rows(rows: &crate::native::Rows) -> Result<Vec<(Value, f64)>> {
        let mut out = vec![];
        for node in rows.nodes() {
            let node = node?;
            let parent = node.parent.unwrap_or("").to_string();
            out.push((Value::Object(node.to_json(&parent, true)?), node.score.unwrap_or(0.0) as f64));
        }
        Ok(out)
    }
}

/// A typed database: the generated `Db` is this.
///
/// **Concurrency.** `Db` is `Send + Sync` over either connection ([`Conn::Http`]: a
/// [`crate::Client`], [`Conn::Native`]: a [`Native`] connection): make one per process and
/// share it (`Arc<Db>`, or a reference in scoped threads); threads use it at the same time.
/// The request builders it returns (`get`, `list`, ...) and the [`Txn`] a transaction's
/// closure receives belong to the calling thread: a transaction is collected by one closure
/// and sent as one request. Its lifecycle is its connection's: see [`crate::Client`] and
/// [`Native`].
#[deprecated(
    since = "0.7.1",
    note = "API 1 is deprecated (keeps working through 0.7): use your structs as the model (`oliviadb::model::EntityDb`) or `oliviadb codegen --api 2` (`oliviadb::v2::Db`)"
)]
pub struct Db {
    conn: Conn,
    /// Writer layouts read over HTTP (`GET /v1/layouts/{id}`), by id.
    layouts: std::sync::RwLock<std::collections::HashMap<String, crate::native::LayoutFields>>,
}

impl LayoutSource for Db {
    fn layout_fields(&self, id: &str) -> Result<Option<crate::native::LayoutFields>> {
        match &self.conn {
            Conn::Native(n) => n.known_layout(id),
            #[cfg(feature = "async")]
            Conn::Async(a) => Ok(a.n.layout_fields(id)),
            Conn::Http(_) => {
                if let Some(f) = self.layouts.read().unwrap().get(id) {
                    return Ok(Some(f.clone()));
                }
                let v = match self.conn.http("GET", &format!("/v1/layouts/{}", enc(id)), None) {
                    Ok(v) => v,
                    Err(e) if e.status() == Some(404) => return Ok(None),
                    Err(e) => return Err(e),
                };
                let f = layout_fields_json(&v);
                let f = std::sync::Arc::new(f);
                self.layouts.write().unwrap().insert(id.to_string(), f.clone());
                Ok(Some(f))
            }
        }
    }
}

impl Db {
    /// Creates a typed database facade over HTTP or native connection `c`.
    pub fn new(c: impl Into<Conn>) -> Db {
        Db { conn: c.into(), layouts: Default::default() }
    }

    /// Returns a reference to the underlying [`Conn`].
    pub fn conn(&self) -> &Conn {
        &self.conn
    }

    /// Read a node (`.tree()`: with its subtree, `.as_of(v)`: at a version).
    pub fn get<P: CanGet>(&self, p: P) -> Get<'_, P> {
        Get { db: self, p, tree: false, each: None, as_of: None }
    }

    /// Several nodes in one request and one snapshot (`POST /v1/aggregates:batchGet`): the
    /// answer has an outcome per path, in the order given, so a node the profile does not grant
    /// or that is not there fails alone ([`BatchItem::node`]). At most 100 paths (10 with
    /// `.tree()`).
    ///
    /// ```no_run
    /// # use oliviadb::dsl::doc_fixture::*;
    /// # let db = db();
    /// let batch = db.get_many([NotePath, NotePath]).send()?;
    /// for item in &batch.items {
    ///     match &item.node {
    ///         Ok(note) => { let _ = note; }
    ///         Err(e) => eprintln!("{}: {e}", item.path),
    ///     }
    /// }
    /// # Ok::<(), oliviadb::Error>(())
    /// ```
    pub fn get_many<P: CanGet>(&self, paths: impl IntoIterator<Item = P>) -> GetMany<'_, P> {
        GetMany { db: self, paths: paths.into_iter().collect(), tree: false, each: None, as_of: None }
    }

    /// A page of a listing.
    pub fn list<C: CanList>(&self, c: C) -> List<'_, C> {
        List { db: self, c, params: vec![], soft_as_of: false, required: false, lost: false }
    }

    /// The records an index finds.
    pub fn lookup<K: LookupKey>(&self, k: K) -> Lookup<'_, K> {
        Lookup { db: self, k, params: vec![] }
    }

    /// Ranked text search over an aggregate.
    pub fn search<S: Searchable>(&self, s: S, text: &str) -> Search<'_, S> {
        Search { db: self, s, text: text.to_string(), budget: None, limit: None }
    }

    /// Insert a node. Nothing is written until `.send()`: the builder is `#[must_use]`, so a
    /// call without it is a compiler warning.
    ///
    /// ```
    /// # #![deny(unused_must_use)]
    /// # use oliviadb::dsl::doc_fixture::*;
    /// # use oliviadb::dsl::*;
    /// # let db = db();
    /// let _ = db.insert(Notes, NewNote).send();
    /// ```
    ///
    /// ```compile_fail
    /// # #![deny(unused_must_use)]
    /// # use oliviadb::dsl::doc_fixture::*;
    /// # let db = db();
    /// db.insert(Notes, NewNote); // warning: unused `Insert` that must be used
    /// ```
    pub fn insert<C: CanInsert>(&self, c: C, new: C::New) -> Insert<'_, C> {
        Insert { db: self, c, new, position: None, key: None, handle: None }
    }

    /// [`Db::insert_many`] with chunks of [`TXN_DEFAULT_RECORDS`] (16) nodes, so a load fits the
    /// transactions of a profile whose `txn scope` names no `max` on every server, without a refusal and
    /// a resend in halves (OliviaDB/oliviadb#360). A server from 0.7.1 allows 100 records there and a
    /// profile may name a larger `max`: `.chunk(n)` takes it.
    pub fn insert_all<C: CanInsert, I: IntoIterator<Item = C::New>>(&self, c: C, items: I) -> InsertMany<'_, C> {
        self.insert_many(c, items).chunk(TXN_DEFAULT_RECORDS)
    }

    /// Insert many nodes: they are cut into chunks (default 100) and each chunk is one transaction
    /// (`POST /v1/txn`), all or none, so a failed chunk fails its nodes together. A chunk must
    /// fit the profile's bound on a transaction (`txn scope ... max N records`): a larger one is
    /// refused (413, `txn-too-large`, nothing applied) and is sent again in halves, down to one node
    /// (a node that is too large alone is failed); `.chunk(n)` set to the bound avoids the refusals. `.send()` gives
    /// the outcome of every node. By default the chunks go one after another and the first failed
    /// chunk stops the rest ([`ItemOutcome::NotSent`]); `.concurrency(n)` (`n` > 1) sends up to `n`
    /// chunks at once, every chunk is attempted, and the nodes are inserted in no fixed order.
    /// A write that was sent and got no answer is not sent again: its chunk is failed with
    /// [`Error::outcome_unknown`], read before you write again. A server that is busy (429, 503)
    /// is waited for by the client's own retry rules; nothing else is retried here, so a bulk
    /// load slows itself by lowering `concurrency`.
    pub fn insert_many<C: CanInsert, I: IntoIterator<Item = C::New>>(&self, c: C, items: I) -> InsertMany<'_, C> {
        InsertMany { db: self, c, items: items.into_iter().collect(), chunk: 100, concurrency: 1 }
    }

    /// An update of the node when it exists and an insert when it does not, in one transaction
    /// (`POST /v1/txn`, op `put`): [`Written::op`] says which. The node is named by the key in
    /// `new`. Nothing is written until `.send()` (`#[must_use]`). A write that was sent and got
    /// no answer is not sent again ([`Error::outcome_unknown`]): read the node before writing it
    /// again.
    pub fn put<C: CanPut>(&self, c: C, new: C::New) -> Put<'_, C> {
        Put { db: self, c, new, key: None, handle: None }
    }

    /// Update a node. Nothing is written until `.send()` (`#[must_use]`), as for `insert`, `put` and
    /// `delete`; before it, [`Update::guards`] states what must hold in the same transaction
    /// ([`Guards`]: `where`, `after`, `if_version`, `returning`). Without a guard it is a `PATCH`, with one
    /// a single operation of `POST /v1/txn` (OliviaDB/oliviadb#360, #321).
    ///
    /// ```compile_fail
    /// # #![deny(unused_must_use)]
    /// # use oliviadb::dsl::doc_fixture::*;
    /// # let db = db();
    /// db.update(NotePath, NotePatch::default()); // unused `Update` that must be used
    /// ```
    pub fn update<P: CanUpdate>(&self, p: P, patch: P::Patch) -> Update<'_, P> {
        Update { db: self, p, patch, guards: Guards::default(), key: None, handle: None }
    }

    /// [`Db::update`] with the conditions of `guards` stated in the operation (`POST /v1/txn`, one
    /// operation; OliviaDB/oliviadb#321). Without any condition it is a plain update. Shorthand for
    /// `db.update(p, patch).guards(guards).send()`.
    pub fn update_guarded<P: CanUpdate>(&self, p: P, patch: P::Patch, guards: Guards) -> Result<Written> {
        self.update(p, patch).guards(guards).send()
    }

    /// [`Db::update_guarded`] as a future (needs a `Db` over `AsyncNative`).
    #[cfg(feature = "async")]
    pub async fn update_guarded_async<P: CanUpdate>(&self, p: P, patch: P::Patch, guards: Guards) -> Result<Written> {
        self.update(p, patch).guards(guards).send_async().await
    }

    async fn update_guarded_a<P: CanUpdate>(&self, p: P, patch: P::Patch, guards: Guards, key: Option<&str>, txn_id: Option<&str>) -> Result<Written> {
        if guards.is_empty() {
            return self.update_a(p, patch, key, txn_id).await;
        }
        let (f, a) = patch_parts(&patch)?;
        check_limits(patch.limits(), &f)?;
        let mut op = write_body(f, a);
        op["op"] = json!("update");
        op["path"] = json!(stable_path(&p)?.as_str());
        guards.apply(&mut op, true)?;
        Written::of(&self.conn.txn(&handled(one_op(op, key)?, txn_id)?).await?)
    }

    async fn update_a<P: CanUpdate>(&self, p: P, patch: P::Patch, key: Option<&str>, txn_id: Option<&str>) -> Result<Written> {
        let (f, a) = patch_parts(&patch)?;
        check_limits(patch.limits(), &f)?;
        let v = self.conn.write("PATCH", &stable_path(&p)?, &write_body(f, a), key, txn_id).await?;
        Written::of_sent(&v, "update")
    }

    /// Delete a node. Nothing is deleted until `.send()` (`#[must_use]`).
    ///
    /// ```compile_fail
    /// # #![deny(unused_must_use)]
    /// # use oliviadb::dsl::doc_fixture::*;
    /// # let db = db();
    /// db.delete(NotePath); // unused `Delete` that must be used
    /// ```
    pub fn delete<P: CanDelete>(&self, p: P) -> Delete<'_, P> {
        Delete { db: self, p, if_exists: false, guards: Guards::default(), key: None, handle: None }
    }

    /// The change stream under a path (`.and(..)` for more), from `start`, `now` or a position.
    pub fn watch<W: CanWatch>(&self, w: W) -> Watch<'_, W::Change> {
        let first = w.watch_path();
        Watch {
            db: self,
            refused: first.usable().err().map(|e| e.to_string()),
            paths: vec![first.as_str().to_string()],
            from: "now".into(),
            limit: None,
            buffer: crate::native::DEFAULT_CHANGE_CREDIT,
            poll: DEFAULT_POLL,
            _c: PhantomData,
        }
    }
    /// A node of any type, by an untyped path.
    pub fn get_untyped(&self, p: Path) -> UntypedGet<'_> {
        UntypedGet { db: self, p, tree: false, as_of: None }
    }

    /// A page of a listing, by an untyped path.
    pub fn list_untyped(&self, p: Path) -> UntypedList<'_> {
        UntypedList { db: self, p, params: vec![] }
    }

    /// Operations as one transaction, all or none: `f` collects them (reads in it are sent at
    /// once), then they are sent as one `POST /v1/txn`. A 412 for a version this run read itself
    /// ([`Txn::read`], [`Txn::update_checked`], or [`Txn::get`] with the version given to
    /// `unchanged_since`) runs `f` again, after a random pause of 1 ms to min(20 * 2^(k-1), 200) ms before the k-th further
    /// run, at most [`TXN_RETRIES`] times ([`Db::txn_with`] sets the
    /// count). A stale version that the caller gave, or that `f` read outside the [`Txn`], is
    /// returned at once and `f` is not run again: it would be as stale the next time
    /// (OliviaDB/oliviadb#351).
    ///
    /// **`f` may run more than once**, each time with a new [`Txn`] ([`Txn::attempt`] is the
    /// number of the run, from 1): it must not do anything that cannot be repeated (send mail,
    /// write a file, count a metric); do those after `txn` returns. [`Txn::get`] is a plain read of
    /// the newest version, not part of the transaction: only [`Txn::unchanged_since`] or
    /// [`Txn::update_checked`] make the commit depend on what `f` read.
    pub fn txn<F>(&self, f: F) -> Result<Written>
    where
        F: FnMut(&mut Txn) -> Result<()>,
    {
        self.txn_with(TXN_RETRIES, f)
    }

    /// [`Db::txn`] with `retries` runs of `f` after a 412 (0: one run, never again).
    pub fn txn_with<F>(&self, retries: usize, f: F) -> Result<Written>
    where
        F: FnMut(&mut Txn) -> Result<()>,
    {
        self.txn_run(retries, None, f)
    }

    /// What became of the write with this transaction handle: `state` `committed`, `refused` or `never`.
    /// `never` closes the handle: a first request still on its way is then refused. A retryable conflict
    /// (`in-progress`), a 503 or a 504 is no outcome: ask again.
    pub fn outcome(&self, txn_id: &str) -> Result<Value> {
        self.conn.drive(self.conn.txn(&json!({"lookup": true, "txn_id": txn_id})))
    }

    /// [`Db::txn`] under an idempotency key (1 to 255 characters; the profile must say
    /// `idempotency keep <duration>`): a repeat of the transaction within that time answers the stored
    /// result with [`Written::replayed`] `Some(true)` and writes nothing; the same key with another
    /// request is 409 `idempotency-conflict`. A request that got no answer is sent again under the
    /// key (OliviaDB/oliviadb#322). A key of another length is refused before a request is made.
    pub fn txn_keyed<F>(&self, key: &str, f: F) -> Result<Written>
    where
        F: FnMut(&mut Txn) -> Result<()>,
    {
        self.txn_run(TXN_RETRIES, Some(check_idempotency_key(key)?), f)
    }

    /// [`Db::txn`] whose function returns a value, given back with the write (the value of the run
    /// that committed).
    pub fn txn_value<T, F>(&self, mut f: F) -> Result<(T, Written)>
    where
        F: FnMut(&mut Txn) -> Result<T>,
    {
        let mut value = None;
        let written = self.txn(|t| {
            value = Some(f(t)?);
            Ok(())
        })?;
        value.map(|v| (v, written)).ok_or_else(|| Error::Config("the transaction function did not run".into()))
    }

    /// The stored result of the transaction sent under `key` ([`Db::txn_keyed`]), without writing
    /// (spec `schema.md` 6.4): `None` when no request with the key has committed, so sending it is
    /// safe; a retryable 409 `in-progress` while one is running. Ask before building a transaction
    /// from data you read. Needs a server of 0.7 or later: an older one is [`Error::NotSupported`].
    pub fn txn_result(&self, key: &str) -> Result<Option<Written>> {
        let body = lookup_body(key)?;
        looked_up(self.conn.drive(self.conn.stored(&body)))
    }

    fn txn_run<F>(&self, retries: usize, key: Option<&str>, mut f: F) -> Result<Written>
    where
        F: FnMut(&mut Txn) -> Result<()>,
    {
        let mut last = None;
        let mut refused: Vec<Value> = vec![];
        for attempt in 1..=retries + 1 {
            if attempt > 1 {
                std::thread::sleep(rerun_pause(attempt - 1));
            }
            let mut t = Txn { db: self, ops: vec![], bound: vec![], seen: vec![], attempt, refused: None, handle: None };
            f(&mut t)?;
            t.sendable()?;
            if last.is_some() && t.ops == refused {
                // The same operations as the refused run (a version the caller gave): they cannot succeed.
                break;
            }
            match self.conn.drive(self.conn.txn(&handled(txn_body(&t.ops, key), t.handle.as_deref())?)) {
                Ok(v) => return Written::of(&v),
                // A failed `check` fails again in the same way: only `unchanged` is run again.
                Err(Error::Api(p))
                    if p.status == 412 && p.field().is_none() && p.short_kind() != "condition-failed" && t.handle.is_none() && t.may_run_again(&p) =>
                {
                    last = Some(Error::Api(p));
                    refused = t.ops;
                }
                Err(e) => return Err(e),
            }
        }
        Err(last.unwrap())
    }
}

#[cfg(feature = "async")]
impl Db {
    /// [`Db::txn`] for async code: `f` collects the operations and may read (`t.get_async(..).await`,
    /// `t.update_checked_async(..).await`), then they are sent as one `POST /v1/txn`; a 412 runs
    /// `f` again, at most [`TXN_RETRIES`] times. Needs a `Db` over [`crate::native::AsyncNative`];
    /// no thread is held. The closure returns a boxed future, as sqlx's does:
    ///
    /// ```ignore
    /// db.txn_async(|t| Box::pin(async move {
    ///     let (note, v) = t.get_async(NotePath).await?;
    ///     t.unchanged_since(&NotePath, v)?;
    ///     t.update(NotePath, NotePatch::default())?; // a generated patch (`NoteChange` is the watch enum)
    ///     Ok(())
    /// })).await?;
    /// ```
    pub async fn txn_async<F>(&self, f: F) -> Result<Written>
    where
        F: for<'t> FnMut(&'t mut Txn<'_>) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 't>>,
    {
        self.txn_async_with(TXN_RETRIES, f).await
    }

    /// [`Db::txn_async`] with `retries` runs of `f` after a 412. As for [`Db::txn`], `f` may run
    /// more than once ([`Txn::attempt`]).
    pub async fn txn_async_with<F>(&self, retries: usize, f: F) -> Result<Written>
    where
        F: for<'t> FnMut(&'t mut Txn<'_>) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 't>>,
    {
        self.txn_async_run(retries, None, f).await
    }

    /// [`Db::txn_result`] for async code.
    pub async fn txn_result_async(&self, key: &str) -> Result<Option<Written>> {
        self.conn.require_async()?;
        let body = lookup_body(key)?;
        looked_up(self.conn.stored(&body).await)
    }

    /// [`Db::txn_keyed`] for async code.
    pub async fn txn_async_keyed<F>(&self, key: &str, f: F) -> Result<Written>
    where
        F: for<'t> FnMut(&'t mut Txn<'_>) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 't>>,
    {
        self.txn_async_run(TXN_RETRIES, Some(check_idempotency_key(key)?), f).await
    }

    async fn txn_async_run<F>(&self, retries: usize, key: Option<&str>, mut f: F) -> Result<Written>
    where
        F: for<'t> FnMut(&'t mut Txn<'_>) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 't>>,
    {
        self.conn.require_async()?;
        let mut last = None;
        let mut refused: Vec<Value> = vec![];
        for attempt in 1..=retries + 1 {
            if attempt > 1 {
                self.conn.pause(rerun_pause(attempt - 1)).await;
            }
            let mut t = Txn { db: self, ops: vec![], bound: vec![], seen: vec![], attempt, refused: None, handle: None };
            f(&mut t).await?;
            t.sendable()?;
            if last.is_some() && t.ops == refused {
                break; // the refused operations again (OliviaDB/oliviadb#262)
            }
            let body = handled(txn_body(&t.ops, key), t.handle.as_deref())?;
            match self.conn.txn(&body).await {
                Ok(v) => return Written::of(&v),
                Err(Error::Api(p))
                    if p.status == 412 && p.field().is_none() && p.short_kind() != "condition-failed" && t.handle.is_none() && t.may_run_again(&p) =>
                {
                    last = Some(Error::Api(p));
                    refused = t.ops;
                }
                Err(e) => return Err(e),
            }
        }
        Err(last.unwrap())
    }
}

/// The pause before the `k`-th further run of a transaction function refused with a 412: 1 ms to
/// min(20 * 2^(k-1), 200) ms, drawn evenly, so that writers of one record do not push each other out
/// (spec `sdk-dsl.md` 3, OliviaDB/oliviadb#351).
pub(crate) fn rerun_pause(k: usize) -> Duration {
    let end = (10u64 << k.min(5)).min(200);
    let mut raw = [0u8; 8];
    // Without the operating system's random source the pause is the longest one.
    let drawn = getrandom::fill(&mut raw).map_or(end - 1, |()| u64::from_le_bytes(raw) % end);
    Duration::from_millis(1 + drawn)
}

/// The body of `POST /v1/txn`.
fn txn_body(ops: &[Value], key: Option<&str>) -> Value {
    match key {
        Some(k) => json!({"ops": ops, "idempotency_key": k}),
        None => json!({"ops": ops}),
    }
}

/// The body that asks for a key's stored result (spec `schema.md` 6.4).
pub(crate) fn lookup_body(key: &str) -> Result<Value> {
    Ok(json!({"idempotency_key": check_idempotency_key(key)?, "lookup": true}))
}

fn looked_up(answer: Result<Option<Value>>) -> Result<Option<Written>> {
    answer?.map(|v| Written::of(&v)).transpose()
}

/// The capability of a server that answers `txn_result` (spec `native-protocol.md` 5).
pub(crate) const LOOKUP_CAPABILITY: &str = "txn.idempotency-lookup";

/// The body of a transaction of one operation, under an idempotency key when there is one.
fn one_op(op: Value, key: Option<&str>) -> Result<Value> {
    Ok(match key {
        Some(k) => json!({"ops": [op], "idempotency_key": check_idempotency_key(k)?}),
        None => json!({"ops": [op]}),
    })
}

/// A write takes a transaction handle or an idempotency key, never both.
fn one_of(key: Option<&str>) -> Result<()> {
    match key {
        Some(_) => Err(Error::Config("give a transaction handle or an idempotency key, not both".into())),
        None => Ok(()),
    }
}

/// `body` of a transaction, under the caller's handle when there is one.
fn handled(mut body: Value, txn_id: Option<&str>) -> Result<Value> {
    if let Some(h) = txn_id {
        one_of(body["idempotency_key"].as_str())?;
        body["txn_id"] = h.into();
    }
    Ok(body)
}

/// An idempotency key is 1 to 255 characters (`network-api.md`, `POST /v1/txn`).
fn check_idempotency_key(key: &str) -> Result<&str> {
    if key.is_empty() || key.chars().count() > 255 {
        return Err(Error::Config("idempotency_key must be 1 to 255 characters".into()));
    }
    Ok(key)
}

/// How often a transaction under an idempotency key is sent again after a 504.
pub(crate) const KEYED_RESENDS: usize = 3;

/// How often [`Db::txn`] runs its closure again after a 412.
pub const TXN_RETRIES: usize = 3;

/// A patch's `fields` and `add`; a patch that sets and adds nothing is refused instead of being sent
/// as an update that looks like it did something (OliviaDB/oliviadb#338).
/// Refuses a value that holds a reference built from a refused handle (OliviaDB/oliviadb#557).
fn refuse_ref(fields: &Map<String, Value>) -> Result<()> {
    fn holds(v: &Value) -> bool {
        match v {
            Value::String(s) => s == REFUSED,
            Value::Array(a) => a.iter().any(holds),
            Value::Object(o) => o.values().any(holds),
            _ => false,
        }
    }
    if fields.values().any(holds) {
        return Err(Error::Config("a reference was built from a handle that is refused (see node()); nothing was sent".into()));
    }
    Ok(())
}

fn patch_parts<P: Patch>(patch: &P) -> Result<(Map<String, Value>, Map<String, Value>)> {
    let (f, a) = patch.body();
    refuse_ref(&f)?;
    if f.is_empty() && a.is_empty() {
        return Err(Error::Config("the patch sets and adds no field (an empty patch is not sent)".into()));
    }
    if let Some(k) = f.keys().find(|k| a.contains_key(*k)) {
        return Err(Error::Config(format!(
            "the patch sets and adds to the field `{k}`: one update does either (nothing is sent; the server would answer 422)"
        )));
    }
    Ok((f, a))
}

fn write_body(fields: Map<String, Value>, add: Map<String, Value>) -> Value {
    let mut b = Map::new();
    if !fields.is_empty() || add.is_empty() {
        b.insert("fields".into(), Value::Object(fields));
    }
    if !add.is_empty() {
        b.insert("add".into(), Value::Object(add));
    }
    Value::Object(b)
}

fn version_of(v: &Value) -> Result<Version> {
    serde_json::from_value(v["version"].clone()).map_err(|e| Error::Decode(format!("version: {e}")))
}

/// What one operation of a write did, as `results[].op` of the answer says (spec
/// `native-protocol.md` 4, `network-api.md` "Transactions"): the typed form of the words of
/// [`Written::ops`] (OliviaDB/oliviadb#356). A word this client does not know is not an `Outcome`
/// ([`Outcome::parse`] gives `None`); [`Written::ops`] still holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Outcome {
    /// Node was newly inserted.
    Inserted,
    /// Existing node was updated.
    Updated,
    /// Node was deleted.
    Deleted,
    /// Version guard succeeded (`unchanged`).
    Unchanged,
    /// Precondition check succeeded (`check`).
    Checked,
}

impl Outcome {
    /// The outcome the server's word names.
    pub fn parse(word: &str) -> Option<Outcome> {
        Some(match word {
            "insert" => Outcome::Inserted,
            "update" => Outcome::Updated,
            "delete" => Outcome::Deleted,
            "unchanged" => Outcome::Unchanged,
            "check" => Outcome::Checked,
            _ => return None,
        })
    }
}

/// A write's answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Written {
    /// The `values` each operation answered (`add` results), by operation.
    pub values: Vec<Map<String, Value>>,
    /// Store version at which the write committed.
    pub version: Version,
    /// The written node's path, when the answer names it (an insert: a twin's path carries
    /// the ordinal the server gave it); of a write of one operation (a `put`) the path of its
    /// result; `None` for a transaction of several operations.
    pub path: Option<String>,
    /// What each operation did, as the server answered: `"insert"` or `"update"` (a `put` says
    /// which), `"delete"`, `"unchanged"`, `"check"`. A single `insert`, `update` or `delete` (their
    /// routes name no operation) holds the one the client sent.
    pub ops: Vec<String>,
    /// The write committed but its answer did not fit a frame of the native protocol, so the
    /// server left the per-operation results out (`results_omitted`; spec native-protocol.md 4):
    /// `values`, `ops` and `path` are then empty. It is applied: do not send it again, read the
    /// data back.
    pub results_omitted: bool,
    /// A transaction sent under an idempotency key ([`Db::txn_keyed`]): `Some(true)` when the server
    /// answered with the result it stored for the key (nothing was written again), `Some(false)` for
    /// the first run; `None` for a write without a key (OliviaDB/oliviadb#322). It can be
    /// `Some(true)` after one call of the application: the client sends a keyed request again when
    /// the first answer did not come, and the result is then that of this call's own write.
    pub replayed: Option<bool>,
}

impl Written {
    /// The stable identity of the twin this write inserted (a node of a child without a unique
    /// key): give it to the path (`coll.note(&id)`) or to [`Position::before_twin`]. `None` when
    /// the answer names no twin (OliviaDB/oliviadb#352).
    pub fn twin_id(&self) -> Option<crate::typed::Twin> {
        let (_, ordinal) = self.path.as_deref()?.rsplit('/').next()?.rsplit_once('~')?;
        decoded_part(ordinal).map(crate::typed::Twin::Ord)
    }

    fn of(v: &Value) -> Result<Written> {
        let values = v["results"].as_array().map(|a| a.iter().map(|r| r["values"].as_object().cloned().unwrap_or_default()).collect()).unwrap_or_default();
        let ops = v["results"].as_array().map(|a| a.iter().map(|r| r["op"].as_str().unwrap_or("").to_string()).collect()).unwrap_or_default();
        Ok(Written {
            values,
            version: version_of(v)?,
            // A write of one operation (a `put`): the path of its result.
            path: v["path"].as_str().or_else(|| v["results"].as_array().filter(|a| a.len() == 1).and_then(|a| a[0]["path"].as_str())).map(String::from),
            ops,
            results_omitted: v["results_omitted"].as_bool().unwrap_or(false),
            replayed: v["replayed"].as_bool(),
        })
    }

    /// The answer of a single-write route (`POST` of an insert, `PATCH`, `DELETE`): those answer
    /// `{"path", "version"}` or `{"deleted", ...}` without `results[].op`, so the operation is the one
    /// the client sent (OliviaDB/oliviadb#569). An answer that does name its results is kept as it is.
    fn of_sent(v: &Value, op: &str) -> Result<Written> {
        let mut w = Written::of(v)?;
        if w.ops.is_empty() && !w.results_omitted {
            w.ops = vec![op.to_string()];
            w.values = vec![Map::new()];
        }
        Ok(w)
    }

    /// What the one operation of this write did (`ops[0]`); `None` when it had several.
    pub fn op(&self) -> Option<&str> {
        match self.ops.as_slice() {
            [o] if !o.is_empty() => Some(o),
            _ => None,
        }
    }

    /// [`Written::op`] as an [`Outcome`]: `None` when the write had several operations or the
    /// server named one this client does not know.
    pub fn outcome(&self) -> Option<Outcome> {
        self.op().and_then(Outcome::parse)
    }

    /// The [`Outcome`] of every operation, in order (`None`: not a known one).
    pub fn outcomes(&self) -> Vec<Option<Outcome>> {
        self.ops.iter().map(|o| Outcome::parse(o)).collect()
    }

    /// The value a bound `update_as` answered, as the server computed it (a number, or a decimal's
    /// text). `None` when the answer holds no value for it.
    pub fn value(&self, b: &Bound) -> Option<&Value> {
        self.values.get(b.op)?.get(&b.field)
    }

    /// The node an operation answered (`returning`), as the model `M`.
    pub fn get<M: Model>(&self, h: &Returning<M>) -> Result<M> {
        if self.results_omitted {
            return Err(Error::Decode("the write is committed but the server left its results out: read the node back".into()));
        }
        let values = self
            .values
            .get(h.op)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| Error::Decode(format!("operation {} answered no values (ask for returning)", h.op)))?;
        let last = h.path.rsplit('/').next().unwrap_or("");
        let last = last.split('~').next().unwrap_or("");
        let mut key = Map::new();
        for (name, part) in M::KEY.iter().zip(last.split(',')) {
            let part = decoded_part(part).ok_or_else(|| Error::Decode(format!("{}: not a percent-encoded UTF-8 path", h.path)))?;
            key.insert((*name).to_string(), Value::String(part));
        }
        let node = json!({
            "type": M::TYPE.rsplit('/').next().unwrap_or(M::TYPE),
            "path": h.path,
            "key": key,
            "fields": values,
            "layout": M::LAYOUT,
        });
        M::from_raw(&Raw { v: &node, layouts: None })
    }
}

/// An operation of a transaction whose `returning` values are read as the model `M` after the commit
/// ([`Txn::update_returning`], [`Written::get`]; OliviaDB/oliviadb#320).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Returning<M> {
    op: usize,
    path: String,
    model: std::marker::PhantomData<M>,
}

/// `t` as RFC 3339 text in UTC with milliseconds (`2026-11-30T23:59:59.000Z`), rounded down: the
/// form the network API reads for `as_of` (`network-api.md`, "Native aggregates"). The calendar
/// is the proleptic Gregorian one (days since 1970 to a date, after H. Hinnant's public-domain
/// `civil_from_days`).
pub fn rfc3339_utc(t: std::time::SystemTime) -> String {
    use std::time::UNIX_EPOCH;
    let ms: i64 = match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_millis() as i64,
        Err(e) => -(e.duration().as_nanos().div_ceil(1_000_000) as i64),
    };
    let days = ms.div_euclid(86_400_000);
    let rest = ms.rem_euclid(86_400_000);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", rest / 3_600_000, rest / 60_000 % 60, rest / 1000 % 60, rest % 1000)
}

/// Builder for a typed node or subtree read request; execute with `.send()`.
#[must_use = "a request does nothing until .send() is called"]
pub struct Get<'a, P> {
    db: &'a Db,
    p: P,
    tree: bool,
    each: Option<u32>,
    as_of: Option<String>,
}

impl<P: CanGet> Get<'_, P> {
    /// Pins the batch read to snapshot version `v`.
    pub fn as_of(mut self, v: Version) -> Self {
        self.as_of = Some(v.0.to_string());
        self
    }
    /// Read as of a time: the newest state at that instant (also for an instant after the last
    /// commit), when the profile says `as_of allowed`. The instant is sent as RFC 3339 in UTC to
    /// the millisecond (OliviaDB/oliviadb#325).
    pub fn as_of_time(mut self, t: std::time::SystemTime) -> Self {
        self.as_of = Some(rfc3339_utc(t));
        self
    }
    fn params(&self) -> Vec<(&'static str, String)> {
        let mut q = vec![];
        if self.tree {
            q.push(("tree", "true".to_string()));
        }
        if let Some(n) = self.each {
            q.push(("each", n.to_string()));
        }
        if let Some(v) = self.as_of.clone() {
            q.push(("as_of", v));
        }
        q
    }
    /// The node as its model.
    pub fn send(self) -> Result<P::Model> {
        Ok(self.send_versioned()?.0)
    }
    /// The model and the version it was read at.
    pub fn send_versioned(self) -> Result<(P::Model, Version)> {
        self.db.conn.drive(self.versioned())
    }
    async fn versioned(self) -> Result<(P::Model, Version)> {
        let v = self.db.conn.read(&typed_path(&self.p)?, &self.params(), false).await?;
        Ok((P::Model::from_raw(&Raw { v: &v, layouts: Some(self.db) })?, version_of(&v)?))
    }
    async fn cuts(self) -> Result<(P::Model, Version, Vec<Cut>)> {
        let v = self.db.conn.read(&typed_path(&self.p)?, &self.params(), false).await?;
        let raw = Raw { v: &v, layouts: Some(self.db) };
        Ok((P::Model::from_raw(&raw)?, version_of(&v)?, raw.cuts()))
    }
    /// [`Get::send`] as a future (needs a `Db` over [`AsyncConn`]).
    #[cfg(feature = "async")]
    pub async fn send_async(self) -> Result<P::Model> {
        Ok(self.send_versioned_async().await?.0)
    }
    /// [`Get::send_versioned`] as a future.
    #[cfg(feature = "async")]
    pub async fn send_versioned_async(self) -> Result<(P::Model, Version)> {
        self.db.conn.require_async()?;
        self.versioned().await
    }
    /// [`Get::send_cuts`] as a future.
    #[cfg(feature = "async")]
    pub async fn send_cuts_async(self) -> Result<(P::Model, Version, Vec<Cut>)> {
        self.db.conn.require_async()?;
        self.cuts().await
    }
    /// The model, the version and the listings the read cut: `each` cuts a listing with more
    /// than `n` children, and a tree is cut at 1000 nodes. Continue a cut listing with `list`
    /// and `after(Cursor::next(&cut.next))`, as of the version.
    pub fn send_cuts(self) -> Result<(P::Model, Version, Vec<Cut>)> {
        self.db.conn.drive(self.cuts())
    }
    /// The answer's rows, undecoded (native protocol only).
    pub fn rows(self) -> Result<crate::native::Rows> {
        let q = self.params();
        let p: Vec<(&str, &str)> = q.iter().map(|(k, v)| (*k, v.as_str())).collect();
        self.p.path().usable()?;
        match &self.db.conn {
            Conn::Native(n) => n.get(self.p.path().as_str(), &p),
            #[cfg(feature = "async")]
            Conn::Async(a) => a.block(a.n.get(self.p.path().as_str(), &p)),
            Conn::Http(_) => Err(Error::Config("rows: the database is not connected over the native protocol".into())),
        }
    }
}

impl<P: CanTree> Get<'_, P> {
    /// With the node's subtree (each listing the profile grants).
    pub fn tree(mut self) -> Self {
        self.tree = true;
        self
    }
    /// At most `n` children of every listing in the subtree.
    /// Limits every nested child listing in a subtree read to at most `n` items.
    pub fn each(mut self, n: u32) -> Self {
        self.each = Some(n);
        self
    }
}

/// Several nodes read in one request ([`Db::get_many`]).
#[must_use = "a request does nothing until .send() is called"]
pub struct GetMany<'a, P> {
    db: &'a Db,
    paths: Vec<P>,
    tree: bool,
    each: Option<u32>,
    as_of: Option<String>,
}

/// One path of a [`Batch`]: the node, or why that path alone failed.
#[derive(Debug)]
pub struct BatchItem<M> {
    /// Canonical path that was requested in the batch.
    pub path: String,
    /// The model, or the problem of that path's own read ([`Error::Api`] with its status: 403
    /// not granted, 404 missing or hidden, ...).
    pub node: Result<M>,
}

/// The answer of [`Db::get_many`]: one item per path asked, in that order, all read at `version`.
#[derive(Debug)]
pub struct Batch<M> {
    /// Per-path results in the order requested.
    pub items: Vec<BatchItem<M>>,
    /// Store version at which the batch snapshot was read.
    pub version: Version,
}

impl<M> Batch<M> {
    /// The nodes that were read, in order; the paths that failed are left out.
    pub fn found(self) -> Vec<M> {
        self.items.into_iter().filter_map(|i| i.node.ok()).collect()
    }
}

impl<P: CanGet> GetMany<'_, P> {
    /// Pins the batch read to snapshot version `v`.
    pub fn as_of(mut self, v: Version) -> Self {
        self.as_of = Some(v.0.to_string());
        self
    }
    /// Read as of a time: the newest state at that instant (also for an instant after the last
    /// commit), when the profile says `as_of allowed`. The instant is sent as RFC 3339 in UTC to
    /// the millisecond (OliviaDB/oliviadb#325).
    pub fn as_of_time(mut self, t: std::time::SystemTime) -> Self {
        self.as_of = Some(rfc3339_utc(t));
        self
    }
    /// Executes the batch read synchronously and returns the decoded results.
    pub fn send(self) -> Result<Batch<P::Model>> {
        self.db.conn.drive(self.run())
    }
    /// [`GetMany::send`] as a future (needs a `Db` over `AsyncNative`).
    #[cfg(feature = "async")]
    pub async fn send_async(self) -> Result<Batch<P::Model>> {
        self.db.conn.require_async()?;
        self.run().await
    }
    async fn run(self) -> Result<Batch<P::Model>> {
        self.paths.iter().try_for_each(|p| p.path().usable())?;
        let mut body = serde_json::json!({"paths": self.paths.iter().map(|p| p.path().as_str().to_string()).collect::<Vec<_>>()});
        if self.tree {
            body["tree"] = true.into();
        }
        if let Some(n) = self.each {
            body["each"] = n.into();
        }
        if let Some(v) = self.as_of {
            body["as_of"] = v.into();
        }
        let v = self.db.conn.batch_get(&body).await?;
        let results = v["results"].as_array().ok_or_else(|| Error::Decode("batchGet: no results".into()))?;
        if results.len() != self.paths.len() {
            return Err(Error::Decode(format!("batchGet: {} results for {} paths", results.len(), self.paths.len())));
        }
        let items = results
            .iter()
            .map(|r| {
                let path = r["path"].as_str().unwrap_or("").to_string();
                let node = match r["status"].as_u64() {
                    Some(200) => P::Model::from_raw(&Raw { v: &r["node"], layouts: Some(self.db) }),
                    st => Err(Error::Api(Problem::from_response(st.unwrap_or(0) as u16, &r["error"].to_string()))),
                };
                BatchItem { path, node }
            })
            .collect();
        Ok(Batch { items, version: version_of(&v)? })
    }
}

impl<P: CanTree> GetMany<'_, P> {
    /// Each node with its subtree (at most 10 paths).
    pub fn tree(mut self) -> Self {
        self.tree = true;
        self
    }
    /// Limits every nested child listing in a subtree read to at most `n` items.
    pub fn each(mut self, n: u32) -> Self {
        self.each = Some(n);
        self
    }
}

/// A field of the model `M`, of the type `T`, that a listing's [`List::sum`], [`List::min`] and
/// [`List::max`] take. The generated code has one per field the profile shows as stored
/// (`NoteFields::amount()`); a masked or hidden field has none. Build one by hand only to send
/// what the generated code does not offer (the server then answers 403 for a masked field).
pub struct Field<M, T> {
    name: &'static str,
    _t: PhantomData<fn() -> (M, T)>,
}

impl<M, T> Field<M, T> {
    /// Creates a typed field handle for schema field `name`.
    pub const fn new(name: &'static str) -> Field<M, T> {
        Field { name, _t: PhantomData }
    }
    /// The field's name in the schema.
    pub fn name(&self) -> &'static str {
        self.name
    }
}

impl<M, T> Clone for Field<M, T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<M, T> Copy for Field<M, T> {}
impl<M, T> fmt::Debug for Field<M, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Field({})", self.name)
    }
}

/// What [`Txn::update_as`] binds: a field of the model `M` by its generated handle
/// ([`Field`] of an integer or a [`Decimal`]) or by its name.
pub trait Addable<M> {
    /// The field's name in the schema.
    fn field_name(&self) -> &str;
}
impl<M, T: Summable> Addable<M> for Field<M, T> {
    fn field_name(&self) -> &str {
        self.name
    }
}
impl<M> Addable<M> for &str {
    fn field_name(&self) -> &str {
        self
    }
}
impl<M> Addable<M> for &String {
    fn field_name(&self) -> &str {
        self
    }
}

/// Field types that have an order, so a listing has their `min` and `max`: integers, floats,
/// strings, [`Decimal`], [`Date`] and [`Timestamp`] (`spec/native-protocol.md` 4.7).
pub trait Ordered: Val + PartialOrd {}
macro_rules! ordered {
    ($($t:ty),*) => {$(impl Ordered for $t {})*};
}
ordered!(i8, i16, i32, i64, u8, u16, u32, u64, f32, f64, String, Decimal, Date, Timestamp);

/// Field types that have a `sum`: integers (the sum is an `i128`) and [`Decimal`] (exact). A
/// float has none: its sum would depend on the order of the additions.
pub trait Summable: Val {
    /// Exact sum accumulator type (`i128` for integers, [`Decimal`] for decimals).
    type Sum: Copy + fmt::Debug;
    #[doc(hidden)]
    fn sum_from_json(v: &Value) -> Option<Self::Sum>;
    #[doc(hidden)]
    fn sum_add(a: Self::Sum, b: Self::Sum) -> Option<Self::Sum>;
}
macro_rules! summable_ints {
    ($($t:ty),*) => {$(
        impl Summable for $t {
            type Sum = i128;
            fn sum_from_json(v: &Value) -> Option<i128> {
                match v {
                    Value::String(s) => s.parse().ok(),
                    Value::Number(n) => n.as_i64().map(i128::from).or_else(|| n.as_u64().map(i128::from)),
                    _ => None,
                }
            }
            fn sum_add(a: i128, b: i128) -> Option<i128> {
                a.checked_add(b)
            }
        }
    )*};
}
summable_ints!(i8, i16, i32, i64, u8, u16, u32, u64);
impl Summable for Decimal {
    type Sum = Decimal;
    fn sum_from_json(v: &Value) -> Option<Decimal> {
        <Decimal as Val>::from_json(v)
    }
    fn sum_add(a: Decimal, b: Decimal) -> Option<Decimal> {
        let s = a.scale.max(b.scale);
        Some(Decimal { unscaled: a.at(s)?.checked_add(b.at(s)?)?, scale: s })
    }
}

/// One page of a listing.
///
/// The fields are public: a `Page` can be built with a struct literal (a mock, a test):
///
/// ```
/// # use oliviadb::dsl::{doc_fixture::*, Page};
/// # use oliviadb::Version;
/// #[allow(deprecated)]
/// let page: Page<Note> = Page { nodes: vec![], next: None, version: Version(1), one_state: true };
/// assert!(page.cursor().is_none());
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Page<M> {
    /// Decoded nodes returned on this page.
    pub nodes: Vec<M>,
    /// The server's text for the next page; `None` after the last. Use [`Page::cursor`], which
    /// cannot be mistaken for a key.
    #[deprecated(since = "0.5.5", note = "use `page.cursor()`: a `next` given to `after` as a key was encoded twice (OliviaDB/oliviadb#346)")]
    pub next: Option<String>,
    /// Store version at which this page was read.
    pub version: Version,
    /// Whether everything the listing read up to and including this page came from one state: false
    /// once a page was read without the version of the first (OliviaDB/oliviadb#324).
    pub one_state: bool,
}

/// `.snapshot(Snapshot::Required)` of a listing: every page and total from one state, or the server's
/// refusal (the profile does not say `as_of allowed`). Without it such a profile is read over the data
/// as they change, and `one_state` says so (OliviaDB/oliviadb#324).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Snapshot {
    /// Pin every page or total to one snapshot version, failing if the profile forbids `as_of`.
    Required,
    /// Read over the data as they change where the profile cannot read one state (what a listing
    /// read does without the option; a total of API 2 asks for `Required` without it).
    Any,
}

impl<M> Page<M> {
    /// The cursor of the page after this one, as the server gave it (not encoded again); `None`
    /// after the last. `list(..).after(page.cursor().unwrap())`.
    #[allow(deprecated)]
    pub fn cursor(&self) -> Option<Cursor> {
        self.next.as_deref().map(Cursor::next)
    }
}

/// Where a listing starts or ends: a key (its parts' text, encoded here) or a page's `next`.
#[derive(Debug, Clone, PartialEq)]
pub struct Cursor(String);

impl Cursor {
    /// The first key parts.
    pub fn parts<T: Val>(parts: &[T]) -> Cursor {
        Cursor(parts.iter().map(|p| enc(&p.key_text())).collect::<Vec<_>>().join(","))
    }
    /// A page's `next`, as given.
    pub fn next(text: &str) -> Cursor {
        Cursor(text.to_string())
    }
    /// The cursor's text, as the server gave it: what to store as a checkpoint and give back to
    /// [`List::resume`] or `Cursor::next` (and, as it is a cursor text, to `after(text)`).
    /// Returns the encoded slash-separated path string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A single key part of a typed value is a bound: `.from(Date::ymd(2026, 3, 1))`,
/// `.to(100_i64)` (OliviaDB/oliviadb#262); several parts are [`Cursor::parts`].
macro_rules! cursor_from_val {
    ($($t:ty),*) => {$(
        impl From<$t> for Cursor {
            fn from(v: $t) -> Cursor {
                Cursor(enc(&v.key_text()))
            }
        }
        impl From<&$t> for Cursor {
            fn from(v: &$t) -> Cursor {
                Cursor(enc(&v.key_text()))
            }
        }
    )*};
}
cursor_from_val!(Date, Timestamp, Decimal, i8, i16, i32, i64, u8, u16, u32, u64);

impl From<&str> for Cursor {
    fn from(s: &str) -> Cursor {
        Cursor(enc(s))
    }
}
impl From<&String> for Cursor {
    fn from(s: &String) -> Cursor {
        Cursor(enc(s))
    }
}

/// What `after` takes: a [`Cursor`], or a `&str` key to encode. **Not a `&String`**: a `String`
/// is as likely a page's `next` (already encoded) as a key (to be encoded), and encoding a `next`
/// again returned an empty page or a 422 and skipped rows (OliviaDB/oliviadb#346). Say which:
/// `page.cursor()` or `Cursor::next(&text)` for a `next`, `Cursor::parts(..)` or `key.as_str()` for a key.
#[diagnostic::on_unimplemented(
    message = "`after` does not take `{Self}`: say whether it is a page's `next` or a key",
    note = "a page's `next`: `page.cursor()` or `Cursor::next(&next)`; a key: `key.as_str()` or `Cursor::parts(&[key])`"
)]
/// Conversion into a listing continuation [`Cursor`] accepted by `after(...)`.
pub trait IntoAfter {
    /// Converts `self` into a continuation [`Cursor`].
    fn into_after(self) -> Cursor;
}
impl IntoAfter for Cursor {
    fn into_after(self) -> Cursor {
        self
    }
}
impl IntoAfter for &Cursor {
    fn into_after(self) -> Cursor {
        self.clone()
    }
}
impl IntoAfter for &str {
    /// A text that is already in the cursor encoding (`C1,A%202`: unreserved characters, `,`
    /// between key parts and `%XX`) is a page's `next` (or a [`Cursor::parts`] text) and is
    /// passed as it is; any other text is a key and is encoded. `.after(next.as_str())` is
    /// therefore the same as `.after(page.cursor().unwrap())` (OliviaDB/oliviadb#346: the
    /// `next` was encoded a second time and the listing went on at another key). A key that
    /// itself contains a `,` or a `%XX` is told apart only by `Cursor::parts(&[key])`.
    fn into_after(self) -> Cursor {
        if looks_encoded(self) {
            Cursor(self.to_string())
        } else {
            Cursor::from(self)
        }
    }
}

/// Whether `s` is in the encoding [`enc`] produces for key parts joined by `,`: only unreserved
/// characters and `,~=`, and every `%` followed by two hexadecimal digits.
fn looks_encoded(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            c if c.is_ascii_alphanumeric() || b"-._:,~=".contains(&c) => i += 1,
            b'%' if b.get(i + 1).is_some_and(u8::is_ascii_hexdigit) && b.get(i + 2).is_some_and(u8::is_ascii_hexdigit) => i += 3,
            _ => return false,
        }
    }
    true
}

/// Builder for a typed collection listing request; execute with `.page()`, `.all()`, or `.send()`.
#[must_use = "a request does nothing until .send() is called"]
pub struct List<'a, C> {
    db: &'a Db,
    c: C,
    params: Vec<(&'static str, String)>,
    /// The `as_of` of `params` was pinned by [`List::continue_after`], not given by the caller: a
    /// profile that does not allow it (403) is read again without it (OliviaDB/oliviadb#252).
    soft_as_of: bool,
    /// [`List::snapshot`].
    required: bool,
    /// The page this listing continues was not of one state.
    lost: bool,
}

impl<'a, C: CanList> List<'a, C> {
    /// Every page and total from one state, or the server's refusal ([`Snapshot`]).
    pub fn snapshot(mut self, snapshot: Snapshot) -> Self {
        self.required = snapshot == Snapshot::Required;
        self
    }

    /// Starts listing strictly after cursor or key `k`.
    pub fn after(mut self, k: impl IntoAfter) -> Self {
        let k = k.into_after().0;
        // The empty `next` of a listing a cut tree never started: no `after`.
        if !k.is_empty() {
            self.params.push(("after", k));
        }
        self
    }
    /// Stops listing at upper key bound `k` (inclusive).
    pub fn to(mut self, k: impl Into<Cursor>) -> Self {
        self.params.push(("to", k.into().0));
        self
    }
    /// Restricts listing to nodes whose key starts with prefix `k`.
    pub fn prefix(mut self, k: impl Into<Cursor>) -> Self {
        self.params.push(("prefix", k.into().0));
        self
    }
    /// List in reverse key order (`order=desc`): the newest of a listing keyed by a counter or a time
    /// comes first, `.limit(20)` is "the newest 20". `after` and the pages' `next` continue in that
    /// direction. A server lists `list.desc` in `GET /v1/capabilities`; an older one refuses the
    /// parameter (OliviaDB/oliviadb#324).
    pub fn desc(mut self) -> Self {
        self.params.retain(|(k, _)| *k != "order");
        self.params.push(("order", "desc".to_string()));
        self
    }
    /// Start the listing at these first key parts (inclusive; the lower end of a descending listing,
    /// `list.from` in the capabilities; OliviaDB/oliviadb#324).
    pub fn from_key(mut self, k: impl Into<Cursor>) -> Self {
        self.params.retain(|(k, _)| *k != "from");
        self.params.push(("from", k.into().0));
        self
    }
    /// At most `n` nodes per page: with `where_`, at most `n` **matches**. A filtered page is also
    /// cut after the server examined 1000 nodes (native-protocol.md 4.6), so **a page can be short
    /// or empty and still have a `next`**: stop on `page.next == None`, never on an empty
    /// `page.nodes` ([`List::iter`] and [`List::pages`] do that for you). `count`, `sum`, `min` and
    /// `max` read the whole listing and use `n` only as the size of the pages they read
    /// (OliviaDB/oliviadb#340).
    pub fn limit(mut self, n: u32) -> Self {
        self.params.push(("limit", n.to_string()));
        self
    }
    /// Pins the listing to snapshot version `v`.
    pub fn as_of(mut self, v: Version) -> Self {
        self.params.push(("as_of", v.0.to_string()));
        self
    }
    /// Read as of a time ([`Get::as_of_time`]): every page of the listing, and the count and
    /// aggregates over it, at that instant (OliviaDB/oliviadb#325).
    pub fn as_of_time(mut self, t: std::time::SystemTime) -> Self {
        self.params.push(("as_of", rfc3339_utc(t)));
        self
    }
    /// Also read the nodes a reference field of the listed nodes names (OliviaDB/oliviadb#116):
    /// one listing and one batch read of the distinct targets at the listing's version, not a
    /// `get` per node. `target` is the generated `of` of the target type (`Customer::of`), which
    /// gives a path that implements [`CanGet`] only where the profile grants a read of it, so a
    /// profile that does not grant it does not compile. A target that cannot be read (not
    /// granted, gone) is in [`Included::failed`] and does not fail the page.
    ///
    /// ```no_run
    /// # use oliviadb::dsl::doc_fixture::*;
    /// # let db = db();
    /// // let got = db.list(Account::all()).include(|a| &a.customer, Customer::of).send()?;
    /// // got.get(&got.page.nodes[0].customer)
    /// ```
    pub fn include<P: CanGet>(self, field: fn(&C::Model) -> &Ref<P::Model>, target: fn(&Ref<P::Model>) -> P) -> Include<'a, C, P> {
        Include { list: self, field, target }
    }

    /// How many nodes of the listing the profile shows (matching a `where_`): the sum of the
    /// pages, each `limit` nodes examined (the profile's limit when there is none), read at one
    /// `as_of` version (`native-protocol.md` 4.6).
    pub fn count(self) -> Result<u64> {
        self.db.conn.drive(self.count_a())
    }
    /// [`List::count`] as a future (needs a `Db` over `AsyncNative`).
    #[cfg(feature = "async")]
    pub async fn count_async(self) -> Result<u64> {
        self.db.conn.require_async()?;
        self.count_a().await
    }
    async fn count_a(self) -> Result<u64> {
        let mut p = self.params;
        p.retain(|(k, _)| *k != "after");
        match (C::LIMIT, p.iter().any(|(k, _)| *k == "limit")) {
            (Some(max), false) => p.push(("limit", max.to_string())),
            (Some(max), true) => {
                let n = p.iter().find(|(k, _)| *k == "limit").and_then(|(_, v)| v.parse::<u32>().ok()).unwrap_or(0);
                if n > max {
                    return Err(Error::Config(format!("limit {n} is above the profile's limit {max} for this listing; nothing was sent")));
                }
            }
            _ => {}
        }
        let required = self.required;
        let path = self.c.path();
        path.usable()?;
        let mut total = 0u64;
        let mut pin = !p.iter().any(|(k, _)| *k == "as_of");
        loop {
            let v = count_page(self.db, false, path.as_str(), &mut p, &mut pin, required).await?;
            total += v["count"].as_u64().ok_or_else(|| Error::Decode("count: no count in the answer".into()))?;
            match v["next"].as_str() {
                None => return Ok(total),
                Some(n) => {
                    if pin && !p.iter().any(|(k, _)| *k == "as_of") {
                        p.push(("as_of", version_of(&v)?.0.to_string()));
                    }
                    p.retain(|(k, _)| *k != "after");
                    p.push(("after", n.to_string()));
                }
            }
        }
    }
    /// The sum of a field over the listing (`native-protocol.md` 4.7): `None` when no node has a
    /// value of it (an empty range, nothing matching), else the exact total, an `i128` for an
    /// integer field and a [`Decimal`] for a decimal one. As [`List::count`], it is the sum of the
    /// pages, each `limit` nodes examined, read at one `as_of` version. A total that does not
    /// fit is an error (the server's 422 `aggregate overflow`, or [`Error::Decode`] when the
    /// pages' sums do not fit together), never a wrapped number.
    pub fn sum<T: Summable>(self, field: Field<C::Model, T>) -> Result<Option<T::Sum>> {
        self.db.conn.drive(self.sum_a(field))
    }
    /// [`List::sum`] as a future (needs a `Db` over `AsyncNative`).
    #[cfg(feature = "async")]
    pub async fn sum_async<T: Summable>(self, field: Field<C::Model, T>) -> Result<Option<T::Sum>> {
        self.db.conn.require_async()?;
        self.sum_a(field).await
    }
    async fn sum_a<T: Summable>(self, field: Field<C::Model, T>) -> Result<Option<T::Sum>> {
        let mut total: Option<T::Sum> = None;
        self.agg_a("sum", field.name, |v| {
            let x = T::sum_from_json(v).ok_or_else(|| Error::Decode(format!("sum of {}: bad value {v}", field.name)))?;
            total = Some(match total.take() {
                None => x,
                Some(t) => T::sum_add(t, x).ok_or_else(|| Error::Decode(format!("sum of {}: aggregate overflow", field.name)))?,
            });
            Ok(())
        })
        .await?;
        Ok(total)
    }
    /// The number of nodes per distinct value of one to four fields, in one read instead of a
    /// [`List::count`] per value (OliviaDB/oliviadb#324). The pages of the listing are read at one
    /// `as_of` version and their groups merged, so a group is never cut at a page; the groups come in the
    /// order the values first appear. Fields the profile does not show are refused by the server.
    ///
    /// ```no_run
    /// # use oliviadb::dsl::doc_fixture::*;
    /// # let db = db();
    /// // for g in db.list(Posting::of(account)).group_by(&["kind"])? { println!("{} {}", g.key["kind"], g.count); }
    /// ```
    pub fn group_by(self, fields: &[&str]) -> Result<Vec<Group<()>>> {
        self.db.conn.drive(self.groups_a::<()>(fields, None))
    }
    /// [`List::group_by`] with the exact sum of a field per group (`sum` is `None` for a group in which
    /// no node has a value of it).
    pub fn group_sum<T: Summable>(self, fields: &[&str], field: Field<C::Model, T>) -> Result<Vec<Group<T::Sum>>> {
        self.db.conn.drive(self.groups_a::<T>(fields, Some(field.name)))
    }
    /// [`List::group_by`] as a future (needs a `Db` over `AsyncNative`).
    #[cfg(feature = "async")]
    pub async fn group_by_async(self, fields: &[&str]) -> Result<Vec<Group<()>>> {
        self.db.conn.require_async()?;
        self.groups_a::<()>(fields, None).await
    }
    async fn groups_a<T: GroupSum>(self, fields: &[&str], sum: Option<&str>) -> Result<Vec<Group<T::Sum>>> {
        if fields.is_empty() || fields.len() > 4 {
            return Err(Error::Config(format!("group_by takes one to four fields, not {}", fields.len())));
        }
        let mut seen = std::collections::BTreeSet::new();
        if let Some(d) = fields.iter().find(|f| !seen.insert(**f)) {
            return Err(Error::Config(format!("group_by names {d} twice")));
        }
        let mut p = self.params;
        match (C::LIMIT, p.iter().any(|(k, _)| *k == "limit")) {
            (Some(max), false) => p.push(("limit", max.to_string())),
            (Some(max), true) => {
                let n = p.iter().find(|(k, _)| *k == "limit").and_then(|(_, v)| v.parse::<u32>().ok()).unwrap_or(0);
                if n > max {
                    return Err(Error::Config(format!("limit {n} is above the profile's limit {max} for this listing; nothing was sent")));
                }
            }
            _ => {}
        }
        let required = self.required;
        p.push(("group_by", fields.join(",")));
        if let Some(f) = sum {
            p.push(("aggregate", format!("sum:{f}")));
        }
        let path = self.c.path();
        path.usable()?;
        let mut out: Vec<Group<T::Sum>> = Vec::new();
        let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let mut last: Option<String> = None;
        let mut pin = !p.iter().any(|(k, _)| *k == "as_of");
        loop {
            let v = count_page(self.db, false, path.as_str(), &mut p, &mut pin, required).await?;
            let groups = v["groups"].as_array().ok_or_else(|| Error::Decode("group_by: no groups in the answer (the server lacks group_by?)".into()))?;
            for g in groups {
                let key = g["key"].as_object().cloned().ok_or_else(|| Error::Decode("group_by: a group without a key".into()))?;
                let count = g["count"].as_u64().ok_or_else(|| Error::Decode("group_by: a group without a count".into()))?;
                let x = match (&g["aggregate"]["value"], sum) {
                    (Value::Null, _) | (_, None) => None,
                    (v, Some(f)) => Some(T::from_json(v).ok_or_else(|| Error::Decode(format!("sum of {f}: bad value {v}")))?),
                };
                let id = Value::Object(key.clone()).to_string();
                match index.get(&id) {
                    None => {
                        index.insert(id, out.len());
                        out.push(Group { key, count, sum: x });
                    }
                    Some(&i) => {
                        out[i].count += count;
                        if let Some(x) = x {
                            out[i].sum = Some(match out[i].sum {
                                None => x,
                                Some(t) => T::add(t, x).ok_or_else(|| Error::Decode("group sum: aggregate overflow".into()))?,
                            });
                        }
                    }
                }
            }
            match v["next"].as_str() {
                None => return Ok(out),
                Some(n) => {
                    if last.as_deref() == Some(n) {
                        return Err(Error::Decode("the count's next did not advance: stopped instead of reading the same page again".into()));
                    }
                    last = Some(n.to_string());
                    if pin && !p.iter().any(|(k, _)| *k == "as_of") {
                        p.push(("as_of", version_of(&v)?.0.to_string()));
                    }
                    p.retain(|(k, _)| *k != "after");
                    p.push(("after", n.to_string()));
                }
            }
        }
    }
    /// The least value of a field over the listing, `None` for no value (see [`List::sum`]).
    pub fn min<T: Ordered>(self, field: Field<C::Model, T>) -> Result<Option<T>> {
        self.db.conn.drive(self.extreme_a("min", field.name, std::cmp::Ordering::Less))
    }
    /// The greatest value of a field over the listing, `None` for no value (see [`List::sum`]).
    pub fn max<T: Ordered>(self, field: Field<C::Model, T>) -> Result<Option<T>> {
        self.db.conn.drive(self.extreme_a("max", field.name, std::cmp::Ordering::Greater))
    }
    /// [`List::min`] as a future (needs a `Db` over `AsyncNative`).
    #[cfg(feature = "async")]
    pub async fn min_async<T: Ordered>(self, field: Field<C::Model, T>) -> Result<Option<T>> {
        self.db.conn.require_async()?;
        self.extreme_a("min", field.name, std::cmp::Ordering::Less).await
    }
    /// [`List::max`] as a future (needs a `Db` over `AsyncNative`).
    #[cfg(feature = "async")]
    pub async fn max_async<T: Ordered>(self, field: Field<C::Model, T>) -> Result<Option<T>> {
        self.db.conn.require_async()?;
        self.extreme_a("max", field.name, std::cmp::Ordering::Greater).await
    }
    async fn extreme_a<T: Ordered>(self, op: &str, field: &str, keep: std::cmp::Ordering) -> Result<Option<T>> {
        let mut best: Option<T> = None;
        self.agg_a(op, field, |v| {
            let x = T::from_json(v).ok_or_else(|| Error::Decode(format!("{op} of {field}: bad value {v}")))?;
            best = match best.take() {
                Some(b) if x.partial_cmp(&b) != Some(keep) => Some(b),
                _ => Some(x),
            };
            Ok(())
        })
        .await?;
        Ok(best)
    }
    /// Hands the non-null `value` of each page's aggregate to `fold` as the page arrives (one
    /// accumulator, no per-page buffer; OliviaDB/oliviadb#233), the pages read at one `as_of`
    /// version. The first error of `fold` is returned after the last page: a failure of a later
    /// read, or a `next` that does not advance, is reported first, as before.
    async fn agg_a(self, op: &str, field: &str, mut fold: impl FnMut(&Value) -> Result<()>) -> Result<()> {
        let mut p = self.params;
        match (C::LIMIT, p.iter().any(|(k, _)| *k == "limit")) {
            (Some(max), false) => p.push(("limit", max.to_string())),
            (Some(max), true) => {
                let n = p.iter().find(|(k, _)| *k == "limit").and_then(|(_, v)| v.parse::<u32>().ok()).unwrap_or(0);
                if n > max {
                    return Err(Error::Config(format!("limit {n} is above the profile's limit {max} for this listing; nothing was sent")));
                }
            }
            _ => {}
        }
        let required = self.required;
        p.push(("aggregate", format!("{op}:{field}")));
        let path = self.c.path();
        path.usable()?;
        let mut pending: Option<Error> = None;
        let mut last: Option<String> = None;
        let mut pin = !p.iter().any(|(k, _)| *k == "as_of");
        loop {
            let v = count_page(self.db, false, path.as_str(), &mut p, &mut pin, required).await?;
            let a = &v["aggregate"];
            if !a.is_object() {
                return Err(Error::Decode(format!("{op}: no aggregate in the answer")));
            }
            if pending.is_none() && !a["value"].is_null() {
                if let Err(e) = fold(&a["value"]) {
                    pending = Some(e);
                }
            }
            match v["next"].as_str() {
                None => return pending.map_or(Ok(()), Err),
                Some(n) => {
                    if last.as_deref() == Some(n) {
                        return Err(Error::Decode("the aggregate's next did not advance: stopped instead of reading the same page again".into()));
                    }
                    last = Some(n.to_string());
                    if pin && !p.iter().any(|(k, _)| *k == "as_of") {
                        p.push(("as_of", version_of(&v)?.0.to_string()));
                    }
                    p.retain(|(k, _)| *k != "after");
                    p.push(("after", n.to_string()));
                }
            }
        }
    }
    /// The listing continued after `page` (OliviaDB/oliviadb#104): the same listing (this
    /// builder's `limit`, `where_`, `to`, `prefix`) after the page's `next`, read at the page's
    /// version unless an `as_of` was given, so the pages are one snapshot when the profile allows
    /// `as_of`; on one that does not (it answers 403) the page is read again without it, over the
    /// data as they change (OliviaDB/oliviadb#252). `None` after the last page. Give it a builder of the same listing; a page read
    /// by another listing continues that one's cursor here.
    ///
    /// **Cost on a profile without `as_of allowed`.** A [`Page`] holds no state beyond its
    /// fields, so each call is tried at the page's version and read again after the 403: two
    /// requests per page. [`List::iter`] and [`List::pages`] remember the first 403 for the whole
    /// walk and cost one request more than the number of pages; use them where that matters.
    ///
    /// ```no_run
    /// # use oliviadb::dsl::doc_fixture::*;
    /// # let db = db();
    /// let mut page = db.list(Notes).limit(50).send()?;
    /// while let Some(more) = db.list(Notes).limit(50).continue_after(&page) {
    ///     page = more.send()?;
    /// }
    /// # Ok::<(), oliviadb::Error>(())
    /// ```
    pub fn continue_after(mut self, page: &Page<C::Model>) -> Option<Self> {
        let next = page.next.clone()?;
        self.params.retain(|(k, _)| *k != "after");
        self.params.push(("after", next));
        if !self.params.iter().any(|(k, _)| *k == "as_of") {
            self.params.push(("as_of", page.version.0.to_string()));
            self.soft_as_of = true;
        }
        self.lost = !page.one_state;
        Some(self)
    }
    /// Sends the listing. Without `.limit(n)` it asks for the profile's limit, when the profile
    /// has one (a server default above the grant is refused with 403); a `.limit(n)` above that
    /// limit is refused here, before anything is sent ([`Error::Config`]).
    ///
    /// **One page.** With a `where_` filter (or a masked field) the page can be short or empty and
    /// still have a [`Page::cursor`], so an empty page is not the end. Go on while `cursor()` is
    /// `Some`, or use [`List::iter`] or [`List::pages`], which do (OliviaDB/oliviadb#340).
    pub fn send(self) -> Result<Page<C::Model>> {
        let (db, soft, lost) = (self.db, self.soft_as_of && !self.required, self.lost);
        db.conn.drive(async {
            let mut page = list_page_soft::<C>(db, self.c.path(), self.params, soft).await?.0;
            page.one_state &= !lost;
            Ok(page)
        })
    }

    /// [`List::send`] as a future (needs a `Db` over `AsyncNative`).
    #[cfg(feature = "async")]
    pub async fn send_async(self) -> Result<Page<C::Model>> {
        self.db.conn.require_async()?;
        let soft = self.soft_as_of && !self.required;
        let mut page = list_page_soft::<C>(self.db, self.c.path(), self.params, soft).await?.0;
        page.one_state &= !self.lost;
        Ok(page)
    }

    /// [`List::iter`] for async code: `next().await` gives the nodes of every page as one
    /// snapshot (needs a `Db` over `AsyncNative`; each page is one request on the runtime). It is
    /// not an `Iterator`: the blocking `for` loop over it that this used to allow blocked (or
    /// panicked on) the runtime thread (OliviaDB/oliviadb#347):
    ///
    /// ```compile_fail
    /// # use oliviadb::dsl::doc_fixture::*;
    /// # let db = db();
    /// for note in db.list(Notes).stream_async() {
    ///     let _ = note;
    /// }
    /// ```
    #[cfg(feature = "async")]
    pub fn stream_async(self) -> ListStream<'a, C> {
        ListStream(self.iter())
    }

    /// The listing as pages, for a backfill that must survive a crash (OliviaDB/oliviadb#118):
    /// each item is one [`Page`], read when the loop asks for it, and its `next` is the
    /// checkpoint: when the page's nodes have been processed, store `page.cursor()` (its text, `Cursor::as_str`);
    /// after a crash start again with [`List::resume`] of the stored value and the walk goes on
    /// after the last processed page. Ends after the page whose `next` is `None`, and after the
    /// first error (a page that fails is not skipped). Unlike [`List::iter`] the pages are not
    /// one snapshot (no `as_of`, so the profile need not allow it): a cursor is a key position,
    /// so nodes written meanwhile that sort after it are read, and the ones the loop itself
    /// updates are not read again. A `next` that repeats is an error, not an endless loop. A
    /// crash between processing a page and storing its `next` repeats that page: make the
    /// work of a page idempotent.
    ///
    /// ```no_run
    /// # use oliviadb::dsl::doc_fixture::*;
    /// # let db = db();
    /// # fn stored() -> Option<String> { None }
    /// # fn store(_: &str) {}
    /// let mut list = db.list(Notes).limit(100);
    /// if let Some(token) = stored() {
    ///     list = list.resume(&token);
    /// }
    /// for page in list.pages() {
    ///     let page = page?;
    ///     // ... write what each of page.nodes needs, then:
    ///     if let Some(next) = page.cursor() {
    ///         store(next.as_str());
    ///     }
    /// }
    /// # Ok::<(), oliviadb::Error>(())
    /// ```
    pub fn pages(self) -> ListPages<'a, C> {
        ListPages { db: self.db, c: self.c, params: self.params, last: None, done: false }
    }

    /// The listing continued from a cursor text stored from an earlier run ([`Cursor::as_str`]): the
    /// same as `.after(Cursor::next(token))`; an empty token starts at the beginning.
    pub fn resume(self, token: &str) -> Self {
        self.after(Cursor::next(token))
    }

    /// Every node of the listing, page after page, as one snapshot: the first page's version is
    /// the `as_of` of the others (a listing given an `.as_of(v)` keeps it). The iterator ends
    /// after the last page, and after the first error (a page that fails is not skipped). A
    /// `next` that repeats is an error, not an endless loop.
    ///
    /// ```no_run
    /// # use oliviadb::dsl::doc_fixture::*;
    /// # let db = db();
    /// for note in db.list(Notes).iter() {
    ///     let note = note?;
    ///     # let _ = note;
    /// }
    /// # Ok::<(), oliviadb::Error>(())
    /// ```
    pub fn iter(self) -> ListIter<'a, C> {
        ListIter {
            db: self.db,
            c: self.c,
            params: self.params,
            buf: Default::default(),
            next: None,
            started: false,
            pinned: false,
            done: false,
            required: self.required,
            one_state: !self.lost,
        }
    }
}

/// A listing with the targets of one reference field ([`List::include`]).
#[must_use = "a request does nothing until .send() is called"]
pub struct Include<'a, C: CanList, P: CanGet> {
    list: List<'a, C>,
    field: fn(&C::Model) -> &Ref<P::Model>,
    target: fn(&Ref<P::Model>) -> P,
}

/// A page with the targets of a reference field, read at the page's version.
#[derive(Debug)]
pub struct Included<M, T> {
    /// Source listing page whose reference fields were resolved.
    pub page: Page<M>,
    /// The distinct targets that were read, by the reference's text.
    pub targets: std::collections::HashMap<String, T>,
    /// The targets whose own read failed (403 not granted, 404 gone), by the reference's text.
    pub failed: std::collections::HashMap<String, Error>,
}

impl<M, T> Included<M, T> {
    /// The target a reference names; `None` for an unset reference or one that failed.
    pub fn get(&self, r: &Ref<T>) -> Option<&T> {
        self.targets.get(&r.text)
    }
}

impl<C: CanList, P: CanGet> Include<'_, C, P> {
    /// At most 100 targets go in one batch request; more are read in several, all at the page's version.
    pub fn send(self) -> Result<Included<C::Model, P::Model>> {
        self.list.db.conn.drive(self.run())
    }
    /// [`Include::send`] as a future (needs a `Db` over `AsyncNative`).
    #[cfg(feature = "async")]
    pub async fn send_async(self) -> Result<Included<C::Model, P::Model>> {
        self.list.db.conn.require_async()?;
        self.run().await
    }
    async fn run(self) -> Result<Included<C::Model, P::Model>> {
        let db = self.list.db;
        let soft = self.list.soft_as_of && !self.list.required;
        let page = list_page_soft::<C>(db, self.list.c.path(), self.list.params, soft).await?.0;
        let mut asked: Vec<(String, P)> = vec![];
        for m in &page.nodes {
            let r = (self.field)(m);
            if !r.is_none() && !asked.iter().any(|(t, _)| *t == r.text) {
                asked.push((r.text.clone(), (self.target)(r)));
            }
        }
        let mut targets = std::collections::HashMap::new();
        let mut failed = std::collections::HashMap::new();
        while !asked.is_empty() {
            let rest = asked.split_off(asked.len().min(100));
            let chunk = std::mem::replace(&mut asked, rest);
            let (texts, paths): (Vec<_>, Vec<_>) = chunk.into_iter().unzip();
            let batch = db.get_many(paths).as_of(page.version).run().await?;
            for (t, item) in texts.into_iter().zip(batch.items) {
                match item.node {
                    Ok(m) => {
                        targets.insert(t, m);
                    }
                    Err(e) => {
                        failed.insert(t, e);
                    }
                }
            }
        }
        Ok(Included { page, targets, failed })
    }
}

impl<C: CanFilter> List<'_, C> {
    /// Keep the nodes that hold these field values (`FooWhere::default().status("open")`): a
    /// page has at most `limit` matches, and may have fewer, even none, with a `next` to follow.
    /// A field the profile masks is not offered (403 when sent).
    pub fn where_(mut self, w: impl Into<<C as CanFilter>::Where>) -> Self {
        let cw: C::Where = w.into();
        let w: Where = cw.into();
        self.params.retain(|(k, _)| *k != "where");
        self.params.push(("where", w.text()));
        self
    }
}

async fn list_page<C: CanList>(db: &Db, path: Path, mut params: Vec<(&'static str, String)>) -> Result<Page<C::Model>> {
    let given = params.iter().find(|(k, _)| *k == "limit").and_then(|(_, v)| v.parse::<u32>().ok());
    match (C::LIMIT, given) {
        (Some(max), Some(n)) if n > max => {
            return Err(Error::Config(format!("limit {n} is above the profile's limit {max} for this listing; nothing was sent")));
        }
        (Some(max), None) => params.push(("limit", max.to_string())),
        _ => {}
    }
    let v = db.conn.read(&path, &params, true).await?;
    let nodes = v["nodes"]
        .as_array()
        .map(|a| a.iter().map(|n| C::Model::from_raw(&Raw { v: n, layouts: Some(db) })).collect::<Result<Vec<_>>>())
        .transpose()?
        .unwrap_or_default();
    Ok(Page { nodes, next: v["next"].as_str().map(String::from), version: version_of(&v)?, one_state: true })
}

/// [`list_page`], read again without `as_of` when `soft` (the version was pinned by the client, not
/// given by the caller) and the profile does not allow reads as of a version (403). The flag says
/// that it did (OliviaDB/oliviadb#252).
async fn list_page_soft<C: CanList>(db: &Db, path: Path, mut params: Vec<(&'static str, String)>, soft: bool) -> Result<(Page<C::Model>, bool)> {
    if !soft {
        return Ok((list_page::<C>(db, path, params).await?, false));
    }
    match list_page::<C>(db, path.clone(), params.clone()).await {
        Err(e) if e.refuses_as_of() && params.iter().any(|(k, _)| *k == "as_of") => {
            params.retain(|(k, _)| *k != "as_of");
            let mut page = list_page::<C>(db, path, params).await?;
            page.one_state = false;
            Ok((page, true))
        }
        r => Ok((r?, false)),
    }
}

/// The key `year(field)` of [`List::group_by`]: the field's value cut to the first day of its year, as a date.
pub fn year<M, T>(f: Field<M, T>) -> String {
    format!("year({})", f.name)
}

/// The key `month(field)` of [`List::group_by`].
pub fn month<M, T>(f: Field<M, T>) -> String {
    format!("month({})", f.name)
}

/// The key `day(field)` of [`List::group_by`].
pub fn day<M, T>(f: Field<M, T>) -> String {
    format!("day({})", f.name)
}

/// One group of [`List::group_by`] and [`List::group_sum`]: the values of the grouped fields (JSON, as the
/// server writes them), the number of nodes and, for `group_sum`, the exact sum.
#[derive(Debug, Clone, PartialEq)]
pub struct Group<S> {
    /// Grouped field names mapped to their wire JSON values for this group.
    pub key: serde_json::Map<String, Value>,
    /// Number of nodes belonging to this group.
    pub count: u64,
    /// Exact sum of the requested field across this group, or `None` if no node had a value.
    pub sum: Option<S>,
}

/// What `group_by` and `group_sum` fold: `()` adds nothing, a [`Summable`] adds its sums.
#[doc(hidden)]
pub trait GroupSum {
    type Sum: Copy + fmt::Debug;
    fn from_json(v: &Value) -> Option<Self::Sum>;
    fn add(a: Self::Sum, b: Self::Sum) -> Option<Self::Sum>;
}
impl GroupSum for () {
    type Sum = ();
    fn from_json(_: &Value) -> Option<()> {
        Some(())
    }
    fn add(_: (), _: ()) -> Option<()> {
        Some(())
    }
}
impl<T: Summable> GroupSum for T {
    type Sum = T::Sum;
    fn from_json(v: &Value) -> Option<T::Sum> {
        T::sum_from_json(v)
    }
    fn add(a: T::Sum, b: T::Sum) -> Option<T::Sum> {
        T::sum_add(a, b)
    }
}

async fn count_page(db: &Db, lookup: bool, path: &str, p: &mut Vec<(&'static str, String)>, pin: &mut bool, required: bool) -> Result<Value> {
    match db.conn.count_read(lookup, path, p).await {
        Err(e) if *pin && !required && e.refuses_as_of() && p.iter().any(|(k, _)| *k == "as_of") => {
            p.retain(|(k, _)| *k != "as_of");
            *pin = false;
            db.conn.count_read(lookup, path, p).await
        }
        r => r,
    }
}

/// The pages of a listing ([`List::pages`]).
pub struct ListPages<'a, C: CanList> {
    db: &'a Db,
    c: C,
    params: Vec<(&'static str, String)>,
    /// The `next` of the last page read (`None`: no page yet).
    last: Option<String>,
    done: bool,
}

impl<C: CanList> Iterator for ListPages<'_, C> {
    type Item = Result<Page<C::Model>>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let before = self.params.iter().find(|(k, _)| *k == "after").map(|(_, v)| v.clone());
        match self.db.conn.drive(list_page::<C>(self.db, self.c.path(), self.params.clone())) {
            Err(e) => {
                self.done = true;
                Some(Err(e))
            }
            Ok(p) => {
                match &p.next {
                    None => self.done = true,
                    Some(n) if Some(n) == before.as_ref() || Some(n) == self.last.as_ref() => {
                        self.done = true;
                        return Some(Err(Error::Decode("the listing's next did not advance: stopped instead of reading the same page again".into())));
                    }
                    Some(n) => {
                        self.params.retain(|(k, _)| *k != "after");
                        if !n.is_empty() {
                            self.params.push(("after", n.clone()));
                        }
                        self.last = Some(n.clone());
                    }
                }
                Some(Ok(p))
            }
        }
    }
}

/// The nodes of a listing for async code ([`List::stream_async`]): `next().await`, one request per
/// page on the runtime, never a blocking call.
#[cfg(feature = "async")]
pub struct ListStream<'a, C: CanList>(ListIter<'a, C>);

#[cfg(feature = "async")]
impl<C: CanList> ListStream<'_, C> {
    /// [`ListIter::one_state`].
    pub fn one_state(&self) -> bool {
        self.0.one_state()
    }

    /// The next node, `None` after the last.
    pub async fn next(&mut self) -> Option<Result<C::Model>> {
        self.0.next_async().await
    }

    /// [`ListStream::next`] under the name [`ListIter::next_async`] has.
    pub async fn next_async(&mut self) -> Option<Result<C::Model>> {
        self.0.next_async().await
    }
}

/// The nodes of a listing, all pages ([`List::iter`]).
pub struct ListIter<'a, C: CanList> {
    db: &'a Db,
    c: C,
    params: Vec<(&'static str, String)>,
    buf: std::collections::VecDeque<C::Model>,
    next: Option<String>,
    started: bool,
    /// The `as_of` of `params` is the first page's version, pinned here, not given by the caller:
    /// a profile that does not allow it (403) is read again without it (OliviaDB/oliviadb#252).
    pinned: bool,
    done: bool,
    required: bool,
    one_state: bool,
}

impl<C: CanList> Iterator for ListIter<'_, C> {
    type Item = Result<C::Model>;
    fn next(&mut self) -> Option<Self::Item> {
        self.db.conn.drive(async { self.next_a().await.transpose() }).transpose()
    }
}

impl<C: CanList> ListIter<'_, C> {
    /// Whether everything read so far, and at the end everything read, came from one state.
    pub fn one_state(&self) -> bool {
        self.one_state
    }

    /// The next node, `None` after the last; the next page is one request on the runtime
    /// (needs a `Db` over `AsyncNative`).
    #[cfg(feature = "async")]
    pub async fn next_async(&mut self) -> Option<Result<C::Model>> {
        if let Err(e) = self.db.conn.require_async() {
            self.done = true;
            return Some(Err(e));
        }
        self.next_a().await
    }

    async fn next_a(&mut self) -> Option<Result<C::Model>> {
        loop {
            if let Some(m) = self.buf.pop_front() {
                return Some(Ok(m));
            }
            if self.done {
                return None;
            }
            if self.started {
                let Some(next) = self.next.take() else {
                    self.done = true;
                    return None;
                };
                self.params.retain(|(k, _)| *k != "after");
                if !next.is_empty() {
                    self.params.push(("after", next));
                }
            }
            let before = self.params.iter().find(|(k, _)| *k == "after").map(|(_, v)| v.clone());
            match list_page_soft::<C>(self.db, self.c.path(), self.params.clone(), self.pinned && !self.required).await {
                Err(e) => {
                    self.done = true;
                    return Some(Err(e));
                }
                Ok((p, refused)) => {
                    self.one_state &= p.one_state;
                    if refused {
                        self.params.retain(|(k, _)| *k != "as_of");
                        self.pinned = false;
                    } else if !self.started && !self.params.iter().any(|(k, _)| *k == "as_of") {
                        self.params.push(("as_of", p.version.0.to_string()));
                        self.pinned = true;
                    }
                    self.started = true;
                    if p.next.is_some() && p.next == before {
                        self.done = true;
                        return Some(Err(Error::Decode("the listing's next did not advance: stopped instead of reading the same page again".into())));
                    }
                    self.next = p.next;
                    self.buf.extend(p.nodes);
                }
            }
        }
    }
}

/// An index and the first parts to look up (generated per index of the schema).
pub trait LookupKey {
    /// Decoded lookup result type (`Option<LookupHit<R>>` for unique, `Vec<LookupHit<R>>` for non-unique).
    type Out;
    /// Name of the secondary index to query.
    fn index(&self) -> &str;
    /// The parts given, as the `key` parameter (each encoded, joined by `,`).
    fn key(&self) -> String;
    /// Decodes raw `(path, record, root)` hits returned by the server into [`Self::Out`].
    fn collect(hits: Vec<(String, String, Option<Value>)>, db: &Db) -> Result<Self::Out>;
}

/// One node found through an index.
#[derive(Debug, Clone, PartialEq)]
pub struct LookupHit<R> {
    /// The indexed node's path.
    pub path: String,
    /// Its record's path (the root's).
    pub record: String,
    /// The record's root, when the caller's profile shows it.
    pub root: Option<R>,
}

fn root_of<R: Model>(r: Option<Value>, db: &Db) -> Result<Option<R>> {
    r.map(|v| R::from_raw(&Raw { v: &v, layouts: Some(db) })).transpose()
}

/// A lookup through a `unique` index: the node found with its path, or none.
pub struct Unique<R> {
    /// Name of the unique secondary index.
    pub index: &'static str,
    /// Percent-encoded lookup key string.
    pub key: String,
    _r: PhantomData<R>,
}

impl<R> Unique<R> {
    /// Builds a unique secondary-index lookup key for `index` with key `parts`.
    pub fn new(index: &'static str, parts: Vec<String>) -> Unique<R> {
        Unique { index, key: parts.iter().map(|p| enc(p)).collect::<Vec<_>>().join(","), _r: PhantomData }
    }
}

impl<R: Model> LookupKey for Unique<R> {
    type Out = Option<LookupHit<R>>;
    fn index(&self) -> &str {
        self.index
    }
    fn key(&self) -> String {
        self.key.clone()
    }
    fn collect(hits: Vec<(String, String, Option<Value>)>, db: &Db) -> Result<Option<LookupHit<R>>> {
        match hits.into_iter().next() {
            None => Ok(None),
            Some((path, record, r)) => Ok(Some(LookupHit { path, record, root: root_of(r, db)? })),
        }
    }
}

/// A lookup through an index that is not unique: every node found.
pub struct Many<R> {
    /// Name of the non-unique secondary index.
    pub index: &'static str,
    /// Percent-encoded lookup key string.
    pub key: String,
    _r: PhantomData<R>,
}

impl<R> Many<R> {
    /// Builds a non-unique secondary-index lookup key for `index` with key `parts`.
    pub fn new(index: &'static str, parts: Vec<String>) -> Many<R> {
        Many { index, key: parts.iter().map(|p| enc(p)).collect::<Vec<_>>().join(","), _r: PhantomData }
    }
}

impl<R: Model> RangeKey for Many<R> {}

impl<R: Model> LookupKey for Many<R> {
    type Out = Vec<LookupHit<R>>;
    fn index(&self) -> &str {
        self.index
    }
    fn key(&self) -> String {
        self.key.clone()
    }
    fn collect(hits: Vec<(String, String, Option<Value>)>, db: &Db) -> Result<Vec<LookupHit<R>>> {
        hits.into_iter().map(|(path, record, r)| Ok(LookupHit { path, record, root: root_of(r, db)? })).collect()
    }
}

/// Builder for a secondary-index lookup request; execute with `.send()`.
#[must_use = "a request does nothing until .send() is called"]
pub struct Lookup<'a, K> {
    db: &'a Db,
    k: K,
    params: Vec<(&'static str, String)>,
}

impl<K: LookupKey> Lookup<'_, K> {
    /// Executes the secondary-index lookup synchronously and returns the decoded result.
    pub fn send(self) -> Result<K::Out> {
        self.db.conn.drive(self.run())
    }
    /// [`Lookup::send`] as a future (needs a `Db` over `AsyncNative`).
    #[cfg(feature = "async")]
    pub async fn send_async(self) -> Result<K::Out> {
        self.db.conn.require_async()?;
        self.run().await
    }
    async fn run(self) -> Result<K::Out> {
        // `key`: the parts, each percent-encoded, joined by commas (encoded once more in a URL).
        K::collect(self.db.conn.lookup(self.k.index(), &self.k.key()).await?, self.db)
    }
}

/// An index that is not unique: its entries are ordered by their parts, so a range of them
/// is a bounded read (`native-protocol.md` 4.5).
pub trait RangeKey: LookupKey {}

/// One page of an index range.
#[derive(Debug, Clone, PartialEq)]
pub struct LookupPage<R> {
    /// Matching index entries returned on this page.
    pub hits: Vec<LookupHit<R>>,
    /// Give it to `after` for the next page; `None` after the last.
    pub next: Option<String>,
    /// Store version at which this page was read.
    pub version: Version,
}

impl<'a, R: Model> Lookup<'a, Many<R>> {
    /// The entries whose parts after the key's sort at or after `k` (give them with
    /// [`Cursor::parts`]; one part may be a typed value: `.from(Date::ymd(2026, 3, 1))`).
    pub fn from(mut self, k: impl Into<Cursor>) -> Self {
        self.params.push(("from", k.into().0));
        self
    }
    /// The entries whose parts after the key's sort at or before `k`; fewer parts than the index
    /// has left include every entry that starts with them.
    pub fn to(mut self, k: impl Into<Cursor>) -> Self {
        self.params.push(("to", k.into().0));
        self
    }
    /// Instead of `from` and `to`: the first part after the key's is an ascending string that
    /// starts with `text`.
    pub fn prefix(mut self, text: &str) -> Self {
        self.params.push(("prefix", enc(text)));
        self
    }
    /// A page's `next`.
    pub fn after(mut self, k: impl IntoAfter) -> Self {
        self.params.push(("after", k.into_after().0));
        self
    }
    /// At most `n` hits per page (1 to 1000).
    pub fn limit(mut self, n: u32) -> Self {
        self.params.push(("limit", n.to_string()));
        self
    }

    fn all_params(&self) -> Vec<(&'static str, String)> {
        let mut p = vec![];
        if !self.k.key.is_empty() {
            p.push(("key", self.k.key.clone()));
        }
        p.extend(self.params.iter().cloned());
        p
    }

    /// One page of the range: at most 10 000 entries are examined per call, so a page may hold
    /// fewer than `limit` hits and still have a `next`.
    pub fn page(self) -> Result<LookupPage<R>> {
        self.db.conn.drive(self.page_a())
    }
    /// [`Lookup::page`] as a future (needs a `Db` over `AsyncNative`).
    #[cfg(feature = "async")]
    pub async fn page_async(self) -> Result<LookupPage<R>> {
        self.db.conn.require_async()?;
        self.page_a().await
    }
    async fn page_a(self) -> Result<LookupPage<R>> {
        let (hits, next, version) = self.db.conn.lookup_page(self.k.index, &self.all_params()).await?;
        Ok(LookupPage { hits: Many::<R>::collect(hits, self.db)?, next, version: Version(version) })
    }

    /// How many entries of the range the profile shows: the sum of the pages (`limit` entries
    /// examined each), read at one `as_of` version.
    pub fn count(self) -> Result<u64> {
        self.db.conn.drive(self.count_a())
    }
    /// [`Lookup::count`] as a future (needs a `Db` over `AsyncNative`).
    #[cfg(feature = "async")]
    pub async fn count_async(self) -> Result<u64> {
        self.db.conn.require_async()?;
        self.count_a().await
    }
    async fn count_a(self) -> Result<u64> {
        let mut p = self.all_params();
        p.retain(|(k, _)| *k != "after");
        let mut total = 0u64;
        let mut pin = !p.iter().any(|(k, _)| *k == "as_of");
        loop {
            let v = count_page(self.db, true, self.k.index, &mut p, &mut pin, false).await?;
            total += v["count"].as_u64().ok_or_else(|| Error::Decode("count: no count in the answer".into()))?;
            match v["next"].as_str() {
                None => return Ok(total),
                Some(n) => {
                    if pin && !p.iter().any(|(k, _)| *k == "as_of") {
                        p.push(("as_of", version_of(&v)?.0.to_string()));
                    }
                    p.retain(|(k, _)| *k != "after");
                    p.push(("after", n.to_string()));
                }
            }
        }
    }
}

/// An aggregate that may be searched (generated per `search` grant) and its hits' type.
pub trait Searchable {
    /// Decoded hit enum or model type returned by searching this aggregate.
    type Hit: AnyModel;
    /// Name of the aggregate searched by this handle.
    fn aggregate(&self) -> &str;
}

/// A ranked search result.
#[derive(Debug, Clone, PartialEq)]
pub struct Scored<H> {
    /// Decoded matched hit value.
    pub hit: H,
    /// Canonical path of the matched node.
    pub path: String,
    /// Relevance score assigned by the server.
    pub score: f64,
}

/// Builder for a full-text search request; execute with `.send()`.
#[must_use = "a request does nothing until .send() is called"]
pub struct Search<'a, S> {
    db: &'a Db,
    s: S,
    text: String,
    budget: Option<u64>,
    limit: Option<u32>,
}

impl<S: Searchable> Search<'_, S> {
    /// Sets the maximum token budget for the search results.
    pub fn budget(mut self, tokens: u64) -> Self {
        self.budget = Some(tokens);
        self
    }
    /// Sets the maximum number of search hits returned.
    pub fn limit(mut self, n: u32) -> Self {
        self.limit = Some(n);
        self
    }
    /// Executes the search request synchronously and returns the ranked hits.
    pub fn send(self) -> Result<Vec<Scored<S::Hit>>> {
        self.db.conn.drive(self.run())
    }
    /// [`Search::send`] as a future (needs a `Db` over `AsyncNative`).
    #[cfg(feature = "async")]
    pub async fn send_async(self) -> Result<Vec<Scored<S::Hit>>> {
        self.db.conn.require_async()?;
        self.run().await
    }
    async fn run(self) -> Result<Vec<Scored<S::Hit>>> {
        let mut b = json!({"query": self.text});
        if let Some(t) = self.budget {
            b["budget"] = json!(t);
        }
        if let Some(n) = self.limit {
            b["limit"] = json!(n);
        }
        self.db
            .conn
            .search(self.s.aggregate(), &b)
            .await?
            .into_iter()
            .map(|(v, score)| {
                Ok(Scored { hit: S::Hit::from_any(&Raw { v: &v, layouts: Some(self.db) })?, path: v["path"].as_str().unwrap_or("").to_string(), score })
            })
            .collect()
    }
}

/// Where an insert puts a new twin.
pub use crate::typed::Position;

/// Builder for a typed single-node insert request; execute with `.send()`.
#[must_use = "a request does nothing until .send() is called"]
pub struct Insert<'a, C: CollPath> {
    db: &'a Db,
    c: C,
    new: C::New,
    position: Option<Position>,
    key: Option<String>,
    handle: Option<String>,
}

impl<C: CanInsert> Insert<'_, C> {
    /// Sends the write under an idempotency key (1 to 255 characters; the profile must say
    /// `idempotency keep <duration>`): a repeat within that time answers the stored result with
    /// [`Written::replayed`] `Some(true)` and writes nothing, and a request that got no answer is sent
    /// again under the key (OliviaDB/oliviadb#322).
    pub fn idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }
    /// Sends the write under this transaction handle ([`crate::new_txn_id`], stored before the call), so
    /// that [`Db::outcome`] can be asked about it (capability `txn.id`). Not together with a key.
    pub fn txn_id(mut self, txn_id: impl Into<String>) -> Self {
        self.handle = Some(txn_id.into());
        self
    }
    /// Where a new twin goes among the twins with its key.
    pub fn position(mut self, p: Position) -> Self {
        self.position = Some(p);
        self
    }
    /// Executes the insert synchronously and returns the server's commit result.
    pub fn send(self) -> Result<Written> {
        self.db.conn.drive(self.run())
    }
    /// [`Insert::send`] as a future (needs a `Db` over `AsyncNative`; dropping it cancels the request).
    #[cfg(feature = "async")]
    pub async fn send_async(self) -> Result<Written> {
        self.db.conn.require_async()?;
        self.run().await
    }
    async fn run(self) -> Result<Written> {
        let (path, body) = insert_op(&self.c, &self.new, self.position.as_ref())?;
        Written::of_sent(&self.db.conn.write("POST", &path, &body, self.key.as_deref(), self.handle.as_deref()).await?, "insert")
    }
}

/// Builder for a typed single-node upsert (`put`) request; execute with `.send()`.
#[must_use = "a request does nothing until .send() is called"]
pub struct Put<'a, C: CollPath> {
    db: &'a Db,
    c: C,
    new: C::New,
    key: Option<String>,
    handle: Option<String>,
}

impl<C: CanPut> Put<'_, C> {
    /// Sends the write under an idempotency key (1 to 255 characters; the profile must say
    /// `idempotency keep <duration>`): a repeat within that time answers the stored result with
    /// [`Written::replayed`] `Some(true)` and writes nothing, and a request that got no answer is sent
    /// again under the key (OliviaDB/oliviadb#322).
    pub fn idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }
    /// Sends the write under this transaction handle ([`crate::new_txn_id`], stored before the call), so
    /// that [`Db::outcome`] can be asked about it (capability `txn.id`). Not together with a key.
    pub fn txn_id(mut self, txn_id: impl Into<String>) -> Self {
        self.handle = Some(txn_id.into());
        self
    }
    /// Executes the upsert synchronously and returns the server's commit result.
    pub fn send(self) -> Result<Written> {
        self.db.conn.drive(self.run())
    }
    /// [`Put::send`] as a future (needs a `Db` over `AsyncNative`).
    #[cfg(feature = "async")]
    pub async fn send_async(self) -> Result<Written> {
        self.db.conn.require_async()?;
        self.run().await
    }
    async fn run(self) -> Result<Written> {
        let (path, mut body) = insert_op(&self.c, &self.new, None)?;
        body["op"] = json!("put");
        body["path"] = json!(path.as_str());
        Written::of(&self.db.conn.txn(&handled(one_op(body, self.key.as_deref())?, self.handle.as_deref())?).await?)
    }
}

fn insert_op<C: CollPath>(c: &C, new: &C::New, position: Option<&Position>) -> Result<(Path, Value)> {
    new.validate()?;
    c.path().usable()?;
    let path = match new.level() {
        Some(l) => c.path().level(&l),
        None => c.path(),
    };
    path.usable()?;
    let fields = new.fields();
    refuse_ref(&fields)?;
    let mut body = json!({"fields": Value::Object(fields)});
    if let Some(p) = position.and_then(|p| p.json(&new.level().unwrap_or_default())) {
        body["position"] = p;
    }
    Ok((path, body))
}

/// An update of a node ([`Db::update`]): nothing is written until [`Update::send`].
#[must_use = "a request does nothing until .send() is called"]
pub struct Update<'a, P: CanUpdate> {
    db: &'a Db,
    p: P,
    patch: P::Patch,
    guards: Guards,
    key: Option<String>,
    handle: Option<String>,
}

impl<'a, P: CanUpdate> Update<'a, P> {
    /// Sends the write under an idempotency key (1 to 255 characters; the profile must say
    /// `idempotency keep <duration>`): a repeat within that time answers the stored result with
    /// [`Written::replayed`] `Some(true)` and writes nothing, and a request that got no answer is sent
    /// again under the key (OliviaDB/oliviadb#322).
    pub fn idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }
    /// Sends the write under this transaction handle ([`crate::new_txn_id`], stored before the call), so
    /// that [`Db::outcome`] can be asked about it (capability `txn.id`). Not together with a key.
    pub fn txn_id(mut self, txn_id: impl Into<String>) -> Self {
        self.handle = Some(txn_id.into());
        self
    }
    /// The conditions stated in the update ([`Guards`]); a later call replaces an earlier one.
    pub fn guards(mut self, guards: Guards) -> Self {
        self.guards = guards;
        self
    }
    /// Send the update.
    pub fn send(self) -> Result<Written> {
        self.db.conn.drive(self.db.update_guarded_a(self.p, self.patch, self.guards, self.key.as_deref(), self.handle.as_deref()))
    }
    /// [`Update::send`] as a future: socket work on the runtime, no thread held (needs a `Db` over
    /// [`crate::native::AsyncNative`]; dropping the future cancels the request on the server).
    #[cfg(feature = "async")]
    pub async fn send_async(self) -> Result<Written> {
        self.db.conn.require_async()?;
        self.db.update_guarded_a(self.p, self.patch, self.guards, self.key.as_deref(), self.handle.as_deref()).await
    }
}

/// Builder for a typed single-node delete request; execute with `.send()`.
#[must_use = "a request does nothing until .send() is called"]
pub struct Delete<'a, P> {
    db: &'a Db,
    p: P,
    if_exists: bool,
    guards: Guards,
    key: Option<String>,
    handle: Option<String>,
}

impl<P: CanDelete> Delete<'_, P> {
    /// Sends the write under an idempotency key (1 to 255 characters; the profile must say
    /// `idempotency keep <duration>`): a repeat within that time answers the stored result with
    /// [`Written::replayed`] `Some(true)` and writes nothing, and a request that got no answer is sent
    /// again under the key (OliviaDB/oliviadb#322).
    pub fn idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }
    /// Sends the write under this transaction handle ([`crate::new_txn_id`], stored before the call), so
    /// that [`Db::outcome`] can be asked about it (capability `txn.id`). Not together with a key.
    pub fn txn_id(mut self, txn_id: impl Into<String>) -> Self {
        self.handle = Some(txn_id.into());
        self
    }
    /// A missing node deletes nothing instead of answering 404 (in a transaction).
    pub fn if_exists(mut self) -> Self {
        self.if_exists = true;
        self
    }
    /// The `where` and `if_version` of `guards` are stated in the delete (OliviaDB/oliviadb#321): it
    /// is one operation of `POST /v1/txn`, refused with a 412 when they do not hold.
    pub fn guards(mut self, guards: Guards) -> Self {
        self.guards = guards;
        self
    }
    /// Executes the delete synchronously and returns the server's commit result.
    pub fn send(self) -> Result<Written> {
        self.db.conn.drive(self.run())
    }
    /// [`Delete::send`] as a future (needs a `Db` over `AsyncNative`).
    #[cfg(feature = "async")]
    pub async fn send_async(self) -> Result<Written> {
        self.db.conn.require_async()?;
        self.run().await
    }
    async fn run(self) -> Result<Written> {
        let path = stable_path(&self.p)?;
        if self.if_exists || !self.guards.is_empty() {
            let mut op = json!({"op": "delete", "path": path.as_str()});
            if self.if_exists {
                op["if_exists"] = json!(true);
            }
            self.guards.apply(&mut op, false)?;
            let v = self.db.conn.txn(&handled(one_op(op, self.key.as_deref())?, self.handle.as_deref())?).await?;
            return Written::of(&v);
        }
        Written::of_sent(&self.db.conn.write("DELETE", &path, &json!({}), self.key.as_deref(), self.handle.as_deref()).await?, "delete")
    }
}

/// How one chunk of [`Db::insert_many`] ended; `None`: not sent.
type ChunkOutcome = Option<std::result::Result<(), std::sync::Arc<Error>>>;

/// What happened to one node of [`Db::insert_many`].
#[derive(Debug, Clone)]
pub enum ItemOutcome {
    /// Inserted (committed with its chunk).
    Inserted,
    /// Its chunk failed with this error; nothing of the chunk was applied unless the error is
    /// [`Error::outcome_unknown`] (read before you write again).
    Failed(std::sync::Arc<Error>),
    /// Not sent: an earlier chunk failed and the insert was ordered.
    NotSent,
}

/// The outcomes of [`Db::insert_many`], in the order of the nodes given.
#[derive(Debug, Clone)]
pub struct InsertedMany {
    /// Per-row outcome in the exact order of the input items.
    pub items: Vec<ItemOutcome>,
}

impl InsertedMany {
    /// How many nodes were inserted.
    pub fn inserted(&self) -> usize {
        self.items.iter().filter(|i| matches!(i, ItemOutcome::Inserted)).count()
    }
    /// Whether every node was inserted.
    pub fn all_inserted(&self) -> bool {
        self.inserted() == self.items.len()
    }
}

/// The ranges of `paths` that go into one transaction: runs of at most `size` consecutive
/// operations on the same aggregate record (its root, the first two levels of the path:
/// `Customer/C1`). The order of the operations is kept.
pub(crate) fn root_runs<'p>(paths: impl IntoIterator<Item = &'p str>, size: usize) -> Vec<std::ops::Range<usize>> {
    fn root(p: &str) -> &str {
        let p = p.strip_prefix('/').unwrap_or(p);
        let mut ends = p.match_indices('/').map(|(i, _)| i);
        match (ends.next(), ends.next()) {
            (Some(_), Some(second)) => &p[..second],
            _ => p,
        }
    }
    let mut out = Vec::new();
    let mut start = 0;
    let mut n = 0;
    let mut first = "";
    for (i, p) in paths.into_iter().enumerate() {
        if i == start {
            first = root(p);
        } else if i - start >= size.max(1) || root(p) != first {
            out.push(start..i);
            start = i;
            first = root(p);
        }
        n = i + 1;
    }
    if n > start {
        out.push(start..n);
    }
    out
}

/// The transactions of one batch of operations (`a..b`), one after another. The default profile's
/// `txn scope aggregate` refuses a transaction that writes two aggregate records (403, nothing
/// applied; OliviaDB/oliviadb#269): [`RootBatch::done`] then splits the batch into one transaction for
/// each run of the same root and sets `by_root`, so that later batches are cut that way at once.
/// Drive it with `while let Some(r) = batch.next_tx() { batch.done(r, send(r)) }`; after a failure the
/// rest is not sent when `stop_at_failure`.
pub(crate) struct RootBatch<'p> {
    paths: &'p [&'p str],
    todo: std::collections::VecDeque<std::ops::Range<usize>>,
    stop_at_failure: bool,
    failed: bool,
    pub(crate) out: Vec<(std::ops::Range<usize>, ChunkOutcome)>,
}

impl<'p> RootBatch<'p> {
    pub(crate) fn new(paths: &'p [&'p str], range: std::ops::Range<usize>, by_root: &std::sync::atomic::AtomicBool, stop_at_failure: bool) -> Self {
        let todo = if by_root.load(std::sync::atomic::Ordering::SeqCst) {
            root_runs(paths[range.clone()].iter().copied(), range.len()).into_iter().map(|r| range.start + r.start..range.start + r.end).collect()
        } else {
            [range].into()
        };
        RootBatch { paths, todo, stop_at_failure, failed: false, out: Vec::new() }
    }

    /// The next transaction to send, if any.
    pub(crate) fn next_tx(&mut self) -> Option<std::ops::Range<usize>> {
        while let Some(r) = self.todo.pop_front() {
            if self.failed && self.stop_at_failure {
                self.out.push((r, None));
                continue;
            }
            return Some(r);
        }
        None
    }

    /// The result of sending `r` (from [`RootBatch::next_tx`]).
    pub(crate) fn done(&mut self, r: std::ops::Range<usize>, result: Result<()>, by_root: &std::sync::atomic::AtomicBool) {
        match result {
            Ok(()) => self.out.push((r, Some(Ok(())))),
            Err(e) => {
                if e.kind() == ErrorKind::Forbidden {
                    let parts = root_runs(self.paths[r.clone()].iter().copied(), r.len());
                    if parts.len() > 1 {
                        by_root.store(true, std::sync::atomic::Ordering::SeqCst);
                        for p in parts.into_iter().rev() {
                            self.todo.push_front(r.start + p.start..r.start + p.end);
                        }
                        return;
                    }
                }
                // A chunk above the profile's bound on a transaction (413, `txn-too-large`;
                // OliviaDB/oliviadb#269) or above the server's request limit (413, `body-too-large`;
                // #1122) applied nothing: it is cut in halves and sent again, down to one node.
                if r.len() > 1
                    && e.status() == Some(413)
                    && e.problem().is_some_and(|p| p.kind.ends_with("txn-too-large") || p.kind.ends_with("body-too-large"))
                {
                    let mid = r.start + r.len() / 2;
                    self.todo.push_front(mid..r.end);
                    self.todo.push_front(r.start..mid);
                    return;
                }
                self.failed = true;
                self.out.push((r, Some(Err(std::sync::Arc::new(e)))));
            }
        }
    }
}

/// The chunk of [`Db::insert_all`]: the records one transaction may write when the profile states no
/// maximum, on servers before 0.7.1 (`txn_limits.default_records`, 100 from 0.7.1).
pub const TXN_DEFAULT_RECORDS: usize = 16;

/// Builder for a chunked multi-node insert request; execute with `.send()`.
#[must_use = "a request does nothing until .send() is called"]
pub struct InsertMany<'a, C: CollPath> {
    db: &'a Db,
    c: C,
    items: Vec<C::New>,
    chunk: usize,
    concurrency: usize,
}

impl<C: CanInsert> InsertMany<'_, C> {
    /// Nodes per transaction (1 to 1000; default 100). Under the default `txn scope aggregate` a
    /// transaction may write one aggregate record only: a chunk that holds several roots is refused
    /// (403, nothing applied) and is then sent again as one transaction for each run of nodes of the
    /// same root (so give the nodes grouped by root, a root with its children, to fill the
    /// transactions; the later chunks of the call are cut that way at once).
    pub fn chunk(mut self, n: usize) -> Self {
        self.chunk = n.clamp(1, 1000);
        self
    }
    /// Chunks in flight at once (default 1: in order, stopping at the first failed chunk).
    pub fn concurrency(mut self, n: usize) -> Self {
        self.concurrency = n.max(1);
        self
    }
    /// Executes the chunked insert synchronously and returns the per-item outcomes.
    pub fn send(self) -> Result<InsertedMany> {
        let ops: Vec<Value> = self
            .items
            .iter()
            .map(|new| {
                let (path, mut body) = insert_op(&self.c, new, None)?;
                body["op"] = json!("insert");
                body["path"] = json!(path.as_str());
                Ok(body)
            })
            .collect::<Result<_>>()?;
        let paths: Vec<&str> = ops.iter().map(|o| o["path"].as_str().unwrap_or("")).collect();
        let outcomes: std::sync::Mutex<Vec<ChunkOutcome>> = std::sync::Mutex::new(vec![None; ops.len()]);
        let next = std::sync::atomic::AtomicUsize::new(0);
        let stop = std::sync::atomic::AtomicBool::new(false);
        let by_root = std::sync::atomic::AtomicBool::new(false);
        let ordered = self.concurrency == 1;
        let chunks = ops.len().div_ceil(self.chunk);
        std::thread::scope(|sc| {
            for _ in 0..self.concurrency.min(chunks.max(1)) {
                sc.spawn(|| loop {
                    if ordered && stop.load(std::sync::atomic::Ordering::SeqCst) {
                        return;
                    }
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let (a, b) = (i * self.chunk, ((i + 1) * self.chunk).min(ops.len()));
                    if a >= ops.len() {
                        return;
                    }
                    let mut batch = RootBatch::new(&paths, a..b, &by_root, ordered);
                    while let Some(r) = batch.next_tx() {
                        let res = self.db.conn.drive(self.db.conn.txn(&json!({"ops": &ops[r.clone()]}))).map(|_| ());
                        batch.done(r, res, &by_root);
                    }
                    let mut o = outcomes.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    for (r, res) in batch.out {
                        if matches!(res, Some(Err(_))) {
                            stop.store(true, std::sync::atomic::Ordering::SeqCst);
                        }
                        for k in r {
                            o[k] = res.clone();
                        }
                    }
                });
            }
        });
        let outcomes = outcomes.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(inserted_many(outcomes))
    }

    /// [`InsertMany::send`] as a future: the chunks are requests on the runtime, up to
    /// `concurrency` of them in flight at once, with no thread held (needs a `Db` over
    /// `AsyncNative`). The same rules: ordered chunks stop at the first failure, a chunk whose
    /// answer was lost is [`Error::outcome_unknown`].
    #[cfg(feature = "async")]
    pub async fn send_async(self) -> Result<InsertedMany> {
        self.db.conn.require_async()?;
        let ops: Vec<Value> = self
            .items
            .iter()
            .map(|new| {
                let (path, mut body) = insert_op(&self.c, new, None)?;
                body["op"] = json!("insert");
                body["path"] = json!(path.as_str());
                Ok(body)
            })
            .collect::<Result<_>>()?;
        let paths: Vec<&str> = ops.iter().map(|o| o["path"].as_str().unwrap_or("")).collect();
        let mut outcomes: Vec<ChunkOutcome> = vec![None; ops.len()];
        let by_root = std::sync::atomic::AtomicBool::new(false);
        let ordered = self.concurrency == 1;
        type Flight<'f> = std::pin::Pin<Box<dyn std::future::Future<Output = RootBatch<'f>> + Send + 'f>>;
        let mut flying: Vec<Flight<'_>> = vec![];
        let mut next = 0usize;
        let mut stop = false;
        let db = self.db;
        let (ops, paths, by_root) = (&ops, &paths[..], &by_root);
        loop {
            while flying.len() < self.concurrency && next < ops.len() && !(ordered && stop) {
                let range = next..(next + self.chunk).min(ops.len());
                next += self.chunk;
                flying.push(Box::pin(async move {
                    let mut batch = RootBatch::new(paths, range, by_root, ordered);
                    while let Some(r) = batch.next_tx() {
                        let res = db.conn.txn(&json!({"ops": &ops[r.clone()]})).await.map(|_| ());
                        batch.done(r, res, by_root);
                    }
                    batch
                }));
            }
            if flying.is_empty() {
                break;
            }
            let (k, batch) = std::future::poll_fn(|cx| {
                for (k, f) in flying.iter_mut().enumerate() {
                    if let std::task::Poll::Ready(done) = f.as_mut().poll(cx) {
                        return std::task::Poll::Ready((k, done));
                    }
                }
                std::task::Poll::Pending
            })
            .await;
            drop(flying.swap_remove(k));
            for (r, res) in batch.out {
                if matches!(res, Some(Err(_))) {
                    stop = true;
                }
                for i in r {
                    outcomes[i] = res.clone();
                }
            }
        }
        Ok(inserted_many(outcomes))
    }
}

fn inserted_many(outcomes: Vec<ChunkOutcome>) -> InsertedMany {
    let items = outcomes
        .into_iter()
        .map(|o| match o {
            Some(Ok(())) => ItemOutcome::Inserted,
            Some(Err(e)) => ItemOutcome::Failed(e),
            None => ItemOutcome::NotSent,
        })
        .collect();
    InsertedMany { items }
}

/// The operations of one transaction, collected by [`Db::txn`]'s closure.
pub struct Txn<'a> {
    db: &'a Db,
    ops: Vec<Value>,
    bound: Vec<String>,
    /// The (path, version) pairs this run read itself: only such a version makes a run repeatable.
    seen: Vec<(String, String)>,
    attempt: usize,
    /// Why a step was refused: the transaction is then not sent, also when the closure ignored the
    /// step's error (OliviaDB/oliviadb#557).
    refused: Option<String>,
    handle: Option<String>,
}

impl Txn<'_> {
    /// Send the transaction under this transaction handle ([`crate::new_txn_id`], stored by the caller),
    /// so that [`Db::outcome`] can be asked about it. One handle is one request: the function is not run
    /// again after a refusal.
    pub fn txn_id(&mut self, txn_id: impl Into<String>) {
        self.handle = Some(txn_id.into());
    }

    fn saw(&mut self, path: String, v: Version) {
        self.seen.push((path, v.0.to_string()));
    }

    /// Whether another run can succeed where this one was refused: the version the refused operation
    /// states was read by this run, so the next run reads a newer one. A version the caller gave is
    /// the same in every run (OliviaDB/oliviadb#351).
    fn may_run_again(&self, p: &Problem) -> bool {
        let guards: Vec<Option<(&str, String)>> = self
            .ops
            .iter()
            .map(|op| {
                let v = op.get("since").or_else(|| op.get("if_version"))?;
                let v = v.as_str().map_or_else(|| v.to_string(), str::to_string);
                Some((op["path"].as_str().unwrap_or(""), v))
            })
            .collect();
        let read = |g: &(&str, String)| self.seen.iter().any(|s| s.0 == g.0 && s.1 == g.1);
        match p.op_index().filter(|i| *i < guards.len()) {
            Some(i) => guards[i].as_ref().is_some_and(read),
            None => guards.iter().any(Option::is_some) && guards.iter().flatten().all(read),
        }
    }

    /// The number of the run of the closure in [`Db::txn`] (1, then 2, ... after each 412): a
    /// closure that is run again sees it, and must not repeat side effects.
    pub fn attempt(&self) -> usize {
        self.attempt
    }

    /// Every step starts here: a refused handle fails the step and the whole transaction.
    fn usable(&mut self, path: &Path) -> Result<()> {
        path.usable().inspect_err(|e| self.refused = Some(e.to_string()))
    }

    fn sendable(&mut self) -> Result<()> {
        match self.refused.take() {
            None => Ok(()),
            Some(why) => Err(Error::Config(why)),
        }
    }

    /// A precondition on field values: the transaction fails with a 412 `precondition-failed`
    /// (not retried: the same check would fail again) when a field differs. Unlike
    /// `unchanged_since` it ignores changes of other fields, so postings to one record do not
    /// conflict. Needs the profile's `get`; the fields are those the profile shows.
    pub fn check<P: CanCheck>(&mut self, p: P, f: impl FnOnce(P::Where) -> P::Where) -> Result<()> {
        self.usable(&p.path())?;
        let w: Where = f(Where::default().into()).into();
        self.ops.push(json!({"op": "check", "path": p.path().as_str(), "where": w.json()}));
        Ok(())
    }
    /// An update whose `add` of one field is bound to `name` (letters, digits, `_`) for later
    /// operations; the new value is in the answer ([`Written::value`]). `field` is the generated
    /// handle of an integer or decimal field of the node (`ShelfFields::count()`), so that a field
    /// of another node type or without an `add` result does not compile; its name as a string is
    /// taken too, and then a wrong one is refused when the transaction runs.
    pub fn update_as<P: CanUpdate>(&mut self, p: P, patch: P::Patch, name: &str, field: impl Addable<P::Model>) -> Result<Bound> {
        self.usable(&p.path())?;
        let field = field.field_name();
        let (f, a) = patch_parts(&patch)?;
        check_limits(patch.limits(), &f)?;
        if !a.contains_key(field) {
            return Err(Error::Config(format!("update_as: the patch has no `add` of {field}")));
        }
        let mut op = write_body(f, a);
        op["op"] = json!("update");
        op["path"] = json!(stable_path(&p)?.as_str());
        op["as"] = json!({ name: field });
        self.ops.push(op);
        self.bound.push(name.to_string());
        Ok(Bound { name: name.to_string(), op: self.ops.len() - 1, field: field.to_string() })
    }
    /// An insert whose key (a single integer or decimal key part) is a value bound by `update_as`
    /// earlier in this transaction; the new node's own key part is replaced by it.
    pub fn insert_bound<C: CanInsert>(&mut self, c: C, b: &Bound, new: C::New) -> Result<()> {
        self.usable(&c.path())?;
        if !self.bound.contains(&b.name) {
            return Err(Error::Config(format!("${} is not bound in this transaction", b.name)));
        }
        let (_, mut body) = insert_op(&c, &new, None)?;
        body["op"] = json!("insert");
        body["path"] = json!(c.path().level(&format!("${}", b.name)).as_str());
        self.ops.push(body);
        Ok(())
    }

    /// Read a node now; its version is what `unchanged_since` takes. The read is **not part of the
    /// transaction**: it is the newest version at this moment, and the commit does not depend on
    /// it unless the closure gives the version to `unchanged_since` (or uses `update_checked`,
    /// which does).
    pub fn get<P: CanGet>(&mut self, p: P) -> Result<(P::Model, Version)> {
        let path = p.path().as_str().to_string();
        let (node, v) = self.db.get(p).send_versioned()?;
        self.saw(path, v);
        Ok((node, v))
    }
    /// `get` whose node is part of the transaction: the commit fails with a 412 when the node changed
    /// after this read (`unchanged since` the version returned, spec `sdk-dsl.md` 3), and
    /// [`Db::txn`] then runs the closure again. What is under the node is not covered:
    /// [`Txn::unchanged_since_aggregate`] covers it.
    pub fn read<P: CanGet>(&mut self, p: P) -> Result<(P::Model, Version)> {
        self.usable(&p.path())?;
        let path = stable_path(&p)?;
        let (node, v) = self.db.get(p).send_versioned()?;
        self.saw(path.as_str().to_string(), v);
        self.ops.push(json!({"op": "unchanged", "path": path.as_str(), "since": v}));
        Ok((node, v))
    }
    /// [`Txn::read`] in a [`Db::txn_async`] closure.
    #[cfg(feature = "async")]
    pub async fn read_async<P: CanGet>(&mut self, p: P) -> Result<(P::Model, Version)> {
        self.usable(&p.path())?;
        let path = stable_path(&p)?;
        let (node, v) = self.db.get(p).send_versioned_async().await?;
        self.saw(path.as_str().to_string(), v);
        self.ops.push(json!({"op": "unchanged", "path": path.as_str(), "since": v}));
        Ok((node, v))
    }
    /// [`Txn::get`] in a [`Db::txn_async`] closure.
    #[cfg(feature = "async")]
    pub async fn get_async<P: CanGet>(&mut self, p: P) -> Result<(P::Model, Version)> {
        let path = p.path().as_str().to_string();
        let (node, v) = self.db.get(p).send_versioned_async().await?;
        self.saw(path, v);
        Ok((node, v))
    }
    /// [`Txn::update_checked`] in a [`Db::txn_async`] closure.
    #[cfg(feature = "async")]
    pub async fn update_checked_async<P, F>(&mut self, p: P, f: F) -> Result<()>
    where
        P: CanGet + CanUpdate,
        P::Model: Clone,
        F: FnOnce(&mut P::Model),
    {
        self.usable(&p.path())?;
        let path = stable_path(&p)?;
        let (before, v) = self.db.get(p).send_versioned_async().await?;
        self.saw(path.as_str().to_string(), v);
        self.checked_ops::<P, F>(path, before, v, f)
    }
    /// Queues an insert of `new` into collection `c` in this transaction.
    pub fn insert<C: CanInsert>(&mut self, c: C, new: C::New) -> Result<()> {
        self.usable(&c.path())?;
        let (path, mut body) = insert_op(&c, &new, None)?;
        body["op"] = json!("insert");
        body["path"] = json!(path.as_str());
        self.ops.push(body);
        Ok(())
    }
    /// An update when the node exists, an insert when it does not ([`Written::ops`] says which,
    /// per operation).
    pub fn put<C: CanPut>(&mut self, c: C, new: C::New) -> Result<()> {
        self.usable(&c.path())?;
        let (path, mut body) = insert_op(&c, &new, None)?;
        body["op"] = json!("put");
        body["path"] = json!(path.as_str());
        self.ops.push(body);
        Ok(())
    }
    /// Queues an update of node `p` with `patch` in this transaction.
    pub fn update<P: CanUpdate>(&mut self, p: P, patch: P::Patch) -> Result<()> {
        self.usable(&p.path())?;
        let (f, a) = patch_parts(&patch)?;
        check_limits(patch.limits(), &f)?;
        let mut op = write_body(f, a);
        op["op"] = json!("update");
        op["path"] = json!(stable_path(&p)?.as_str());
        self.ops.push(op);
        Ok(())
    }
    /// Queues a delete of node `p` in this transaction (404 if absent).
    pub fn delete<P: CanDelete>(&mut self, p: P) -> Result<()> {
        self.usable(&p.path())?;
        self.ops.push(json!({"op": "delete", "path": stable_path(&p)?.as_str()}));
        Ok(())
    }
    /// [`Txn::update`] with the conditions of `guards` stated in the operation ([`Guards`]).
    pub fn update_guarded<P: CanUpdate>(&mut self, p: P, patch: P::Patch, guards: Guards) -> Result<()> {
        self.usable(&p.path())?;
        let (f, a) = patch_parts(&patch)?;
        check_limits(patch.limits(), &f)?;
        let mut op = write_body(f, a);
        op["op"] = json!("update");
        op["path"] = json!(stable_path(&p)?.as_str());
        guards.apply(&mut op, true)?;
        self.ops.push(op);
        Ok(())
    }
    /// [`Txn::update_guarded`] asking for `returning`: the handle's [`Written::get`] reads the node as the update
    /// left it, as the model (OliviaDB/oliviadb#320). Needs generated code that lists the model's key parts
    /// ([`Model::KEY`]).
    pub fn update_returning<P: CanUpdate>(&mut self, p: P, patch: P::Patch, guards: Guards) -> Result<Returning<<P as NodePath>::Model>> {
        self.usable(&p.path())?;
        if <<P as NodePath>::Model as Model>::KEY.is_empty() {
            return Err(Error::Config("update_returning: this model does not list its key parts (generate the code again with this release)".into()));
        }
        let path = stable_path(&p)?.as_str().to_string();
        self.update_guarded(p, patch, guards.returning_all())?;
        Ok(Returning { op: self.ops.len() - 1, path, model: std::marker::PhantomData })
    }
    /// [`Txn::delete`] with the `where` and `if_version` of `guards`.
    pub fn delete_guarded<P: CanDelete>(&mut self, p: P, guards: Guards) -> Result<()> {
        self.usable(&p.path())?;
        let mut op = json!({"op": "delete", "path": stable_path(&p)?.as_str()});
        guards.apply(&mut op, false)?;
        self.ops.push(op);
        Ok(())
    }
    /// The transaction applies only if the node is as it was at version `v` (412 otherwise).
    pub fn unchanged_since<P: NodePath>(&mut self, p: &P, v: Version) -> Result<()> {
        self.usable(&p.path())?;
        self.ops.push(json!({"op": "unchanged", "path": p.path().as_str(), "since": v}));
        Ok(())
    }
    /// The transaction applies only if the node **and everything under it** is as it was at `v`: a child
    /// added, changed or removed since is a change (412). The server refuses it under a profile with
    /// `rows` rules in the aggregate and above 100,000 nodes.
    pub fn unchanged_since_aggregate<P: NodePath>(&mut self, p: &P, v: Version) -> Result<()> {
        self.usable(&p.path())?;
        self.ops.push(json!({"op": "unchanged", "path": p.path().as_str(), "since": v, "scope": "aggregate"}));
        Ok(())
    }
    /// Read the node, change its model with `f`, and write back the fields `f` changed, on the
    /// condition that the node is unchanged since the read (a 412 runs the transaction again).
    pub fn update_checked<P, F>(&mut self, p: P, f: F) -> Result<()>
    where
        P: CanGet + CanUpdate,
        P::Model: Clone,
        F: FnOnce(&mut P::Model),
    {
        self.usable(&p.path())?;
        let path = stable_path(&p)?;
        let (before, v) = self.db.get(p).send_versioned()?;
        self.saw(path.as_str().to_string(), v);
        self.checked_ops::<P, F>(path, before, v, f)
    }
    fn checked_ops<P, F>(&mut self, path: Path, before: P::Model, v: Version, f: F) -> Result<()>
    where
        P: CanGet + CanUpdate,
        P::Model: Clone,
        F: FnOnce(&mut P::Model),
    {
        let mut after = before.clone();
        f(&mut after);
        if before.fixed() != after.fixed() {
            return Err(Error::Config(format!(
                "update_checked: {} has a key, a path, a child listing or a masked field changed; an update cannot write it, so the change would have been dropped",
                P::Model::TYPE
            )));
        }
        let (b, a) = (before.to_fields(), after.to_fields());
        let changed: Map<String, Value> = a.into_iter().filter(|(k, x)| b.get(k) != Some(x)).collect();
        if let Some(granted) = <P::Patch as Patch>::granted() {
            if let Some(k) = changed.keys().find(|k| !granted.contains(&k.as_str())) {
                return Err(Error::Config(format!("update_checked: the profile does not grant changing {k} of {}", P::Model::TYPE)));
            }
        }
        check_limits(<P::Patch as Patch>::field_limits(), &changed)?;
        self.ops.push(json!({"op": "unchanged", "path": path.as_str(), "since": v}));
        if !changed.is_empty() {
            self.ops.push(json!({"op": "update", "path": path.as_str(), "fields": changed}));
        }
        Ok(())
    }
}

// ---- the change stream ----

/// A path whose changes the profile lets watch (generated per `watch` grant; all paths without
/// `--profile`), and the models its changes decode into (the type and the types under it).
pub trait CanWatch {
    /// Decoded change union or model type emitted for mutations under this path.
    type Change: AnyModel;
    /// Returns the watched path pattern.
    fn watch_path(&self) -> Path;
}

/// What a change did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Op {
    /// Node was newly inserted.
    Insert,
    /// Existing node was updated or replaced.
    Replace,
    /// Node was deleted.
    Delete,
    /// An operation a newer server sends that this client does not know (a variant without the
    /// name keeps `Op` `Copy`, as generated code uses it).
    Unknown,
}

/// One record of the change stream (`docs/network-api.md`, "Change stream"): the node before
/// and after, each as its model.
#[derive(Debug, Clone, PartialEq)]
pub struct Change<C> {
    /// The idempotency key: the same for the same change on every copy.
    pub key: String,
    /// Where to resume after this record.
    pub position: String,
    /// Canonical path of the changed node.
    pub path: String,
    /// Schema type path of the changed node (for example `"Customer/Account"`).
    pub type_: String,
    /// Mutation kind applied to the node.
    pub op: Op,
    /// Store version at which the change committed.
    pub version: Version,
    /// Node state before the change (`None` on insert or erasure).
    pub before: Option<C>,
    /// Node state after the change (`None` on delete or erasure).
    pub after: Option<C>,
    /// The data subject was erased: no node can be shown, `before` and `after` are `None`, and
    /// the op is `Delete`. A plain delete has `erased == false`. A server older than 0.5.4 does
    /// not say which node it was (`path` and `type_` are then empty).
    pub erased: bool,
}

impl<C> Change<C> {
    /// The changed node's typed key (`sdk-dsl.md` 3.10), with a generated key's `TYPE` and `from_wire`.
    pub fn node_key<K>(&self, ty: crate::v2::db::KeyType<K>, read: fn(&Value) -> std::result::Result<K, crate::v2::WireError>) -> Result<K> {
        ty.read(&self.path, read)
    }
}

impl<C: AnyModel> Change<C> {
    /// What happened to the node, in the words of a write's result: a replace is `Updated`.
    pub fn outcome(&self) -> crate::model::Outcome {
        crate::model::db::outcome_of(match self.op {
            Op::Insert => "insert",
            Op::Replace => "replace",
            Op::Delete => "delete",
            Op::Unknown => "unknown",
        })
    }

    /// A record in the HTTP JSON form: each side decoded as a node of the record's type, key
    /// and layout (the layout of the version shown last).
    pub fn from_json(v: &Value) -> Result<Change<C>> {
        Self::from_json_in(v, None)
    }

    /// [`Change::from_json`], reading a side written with a layout the generated code does not
    /// know by the writer layout's fields from `layouts`.
    pub fn from_json_in(v: &Value, layouts: Option<&dyn LayoutSource>) -> Result<Change<C>> {
        let side = |s: &str| -> Result<Option<C>> {
            match v.get(s) {
                Some(f) if f.is_object() => {
                    let node = json!({"type": v["type"], "path": v["path"], "key": v["node_key"], "fields": f, "layout": v["layout"]});
                    C::from_any(&Raw { v: &node, layouts }).map(Some)
                }
                _ => Ok(None),
            }
        };
        Ok(Change {
            key: v["key"].as_str().unwrap_or("").to_string(),
            position: v["position"].as_str().unwrap_or("").to_string(),
            path: v["path"].as_str().unwrap_or("").to_string(),
            type_: v["type"].as_str().unwrap_or("").to_string(),
            op: match v["op"].as_str() {
                Some("insert") => Op::Insert,
                Some("replace") => Op::Replace,
                Some("delete") => Op::Delete,
                // A newer server's operation is a value, not a decode error of every older client.
                Some(_) => Op::Unknown,
                None => return Err(Error::Decode("a change without an op".into())),
            },
            version: version_of(v)?,
            before: side("before")?,
            after: side("after")?,
            erased: v["erased"].as_bool().unwrap_or(false),
        })
    }
}

/// A batch of the change stream and the position after it.
#[derive(Debug, Clone, PartialEq)]
pub struct Changes<C> {
    /// Ordered change records returned in this batch.
    pub changes: Vec<Change<C>>,
    /// Position token to resume from on the next batch or stream.
    pub position: String,
}

/// Builder for a typed change-stream watch request; execute with `.batch()` or `.stream()`.
#[must_use = "a request does nothing until .send() is called"]
pub struct Watch<'a, C> {
    db: &'a Db,
    paths: Vec<String>,
    /// Why one of the handles given is refused (OliviaDB/oliviadb#557).
    refused: Option<String>,
    from: String,
    limit: Option<u32>,
    buffer: usize,
    poll: Duration,
    _c: PhantomData<C>,
}

impl<C: AnyModel> Watch<'_, C> {
    /// A level `%2A` is the key `*` as a literal: what `.account("*")` makes of a wildcard. The
    /// server accepts such a watch and it delivers nothing, so it is refused here; a wildcard is
    /// a pattern (`Customer::any().accounts().any()`, OliviaDB/oliviadb#311).
    fn check_paths(&self) -> Result<()> {
        if let Some(why) = &self.refused {
            return Err(Error::Config(why.clone()));
        }
        for p in &self.paths {
            Path::from_text(p).usable()?;
            if p.split('/').any(|l| l == "%2A") {
                return Err(Error::Config(format!(
                    "watch {p}: a level `%2A` is the key \"*\" as a literal, which matches nothing a wildcard would; name a wildcard with a pattern (`Customer::any().accounts().any()`; `.any()` below the root needs code generated by `oliviadb codegen` 0.5.4 or later)"
                )));
            }
        }
        Ok(())
    }
    /// Another path whose changes decode into the same models.
    pub fn and<W: CanWatch<Change = C>>(mut self, w: W) -> Self {
        let path = w.watch_path();
        self.refused = self.refused.or_else(|| path.usable().err().map(|e| e.to_string()));
        self.paths.push(path.as_str().to_string());
        self
    }
    /// From `start`, `now` (the default) or a record's position.
    pub fn from(mut self, position: &str) -> Self {
        self.from = position.to_string();
        self
    }
    /// Sets the maximum number of changes requested per batch.
    pub fn limit(mut self, n: u32) -> Self {
        self.limit = Some(n);
        self
    }
    /// One batch: the changes after `from` up to `limit`, and the position after them
    /// (`GET /v1/changes`, HTTP). The native protocol streams changes instead: [`Self::stream`].
    pub fn send(self) -> Result<Changes<C>> {
        self.check_paths()?;
        if !matches!(self.db.conn, Conn::Http(_)) {
            return Err(Error::Config("a batch of the change stream is an HTTP request; over the native protocol use stream()".into()));
        }
        let mut q = crate::typed::Query::default();
        for p in &self.paths {
            q.add("path", p);
        }
        q.add("from", &self.from);
        if let Some(n) = self.limit {
            q.add("limit", &n.to_string());
        }
        let v = self.db.conn.http("GET", &format!("/v1/changes{}", q.as_str()), None)?;
        let changes = v["changes"]
            .as_array()
            .map(|a| a.iter().map(|c| Change::from_json_in(c, Some(self.db))).collect::<Result<Vec<_>>>())
            .transpose()?
            .unwrap_or_default();
        Ok(Changes { changes, position: v["position"].as_str().unwrap_or("").to_string() })
    }
    /// The most records the stream holds that the program has not taken (default
    /// [`crate::native::DEFAULT_CHANGE_CREDIT`], at least 1): over the native protocol the credit
    /// granted to the server, over HTTP the size of a batch (at most 1000). For [`Self::stream`].
    pub fn buffer(mut self, n: usize) -> Self {
        self.buffer = n.max(1);
        self
    }
    /// Over HTTP, how long to wait before the next batch after one with no change (default
    /// 500 ms). For [`Self::stream`].
    pub fn poll(mut self, every: Duration) -> Self {
        self.poll = every;
        self
    }
    /// [`Watch::stream`] as a future; read it with [`ChangeStream::next_async`] (needs a `Db` over
    /// `AsyncNative`; no thread is held, and dropping the stream cancels it on the server).
    #[cfg(feature = "async")]
    pub async fn stream_async(self) -> Result<ChangeStream<C>> {
        self.check_paths()?;
        let Conn::Async(a) = &self.db.conn else {
            return self.db.conn.require_async().map(|()| unreachable!());
        };
        let paths: Vec<&str> = self.paths.iter().map(String::as_str).collect();
        let c = a.n.changes_opened(&paths, &self.from, self.buffer, crate::native::DEFAULT_CHANGE_BUFFER).await?;
        let start = c.start_position().map(String::from);
        let conn = StreamConn::Async(a.clone());
        Ok(ChangeStream::new(conn, StreamSrc::Async(Box::pin(c)), self.paths, start, self.buffer, self.poll))
    }
    /// The changes as they come (spec `sdk-dsl.md` 8), over HTTP and the native protocol alike:
    /// the call returns when the server has fixed the start, so a write made after it is on the
    /// stream, and the iterator goes on until it is dropped (which ends the stream on the server).
    ///
    /// The program's pace is the flow control: a slow loop slows the stream, and nothing is
    /// dropped. [`ChangeStream::position`] is where to open it again ([`Self::from`]). The
    /// stream resumes by itself from there after a pause longer than the server waits, a lost
    /// connection or a server that was busy or shutting down; a position older than the history
    /// kept is [`Error::position_expired`] and ends it.
    pub fn stream(self) -> Result<ChangeStream<C>> {
        self.check_paths()?;
        let conn = match &self.db.conn {
            Conn::Native(n) => StreamConn::Sync(n.clone()),
            #[cfg(feature = "async")]
            Conn::Async(a) => StreamConn::Async(a.clone()),
            Conn::Http(t) => {
                let owned = t.owned().ok_or_else(|| {
                    Error::Config("a change stream over HTTP needs a transport that can give one of its own (Transport::owned); oliviadb::Client does".into())
                })?;
                StreamConn::Http(Box::new(Db::new(Conn::Http(owned))))
            }
        };
        let (src, start) = conn.open(&self.paths, &self.from, self.buffer).map_err(|e| named(e, Some(&self.from)))?;
        Ok(ChangeStream::new(conn, src, self.paths, start, self.buffer, self.poll))
    }
}

/// How often a stream that was cut off tries again without getting a record or an answer.
const RESUME_ATTEMPTS: u32 = 5;

/// How long the HTTP stream waits after a batch with no change.
const DEFAULT_POLL: Duration = Duration::from_millis(500);

/// Whether a stream that ended with `e` can go on from its position: the server's `stream-paused`,
/// `busy` and `shutting-down` (retryable 503), or a lost connection; a 401 when the opening can
/// be made again (it gets a token anew, and a refused opening ends the stream).
fn resumable(e: &Error, reopens: bool) -> bool {
    match e {
        Error::Api(p) => p.status == 503 && p.retryable || p.status == 401 && reopens,
        Error::Io(_) | Error::Connect(_) => true,
        _ => false,
    }
}

/// A 410 of a change stream as `position-expired`, with the position (a server older than 0.7
/// says only `gone`).
fn named(mut e: Error, at: Option<&str>) -> Error {
    if let Error::Api(p) = &mut e {
        if p.status == 410 {
            let m = p.members.get_or_insert_with(Default::default);
            m.reason.get_or_insert_with(|| "position-expired".into());
            if m.position.is_none() {
                m.position = at.map(String::from);
            }
        }
    }
    e
}

/// The change stream of [`Watch::stream`]: records as they come, on either protocol.
pub struct ChangeStream<C> {
    conn: StreamConn,
    src: StreamSrc,
    paths: Vec<String>,
    start: Option<String>,
    /// The position after the last record taken.
    at: Option<String>,
    buffer: usize,
    poll: Duration,
    failures: u32,
    ended: bool,
    _c: PhantomData<C>,
}

enum StreamSrc {
    Sync(crate::native::Changes),
    #[cfg(feature = "async")]
    Async(std::pin::Pin<Box<crate::native::AsyncChanges>>),
    /// The batch read and not yet taken, and where the next one starts.
    Http {
        pending: VecDeque<Value>,
        next: String,
    },
    /// Cut off: open it again from the position.
    Lost,
}

enum StreamConn {
    Sync(Native),
    #[cfg(feature = "async")]
    Async(AsyncConn),
    Http(Box<Db>),
}

fn batch_path(paths: &[String], from: &str, limit: usize) -> String {
    let mut q = crate::typed::Query::default();
    for p in paths {
        q.add("path", p);
    }
    q.add("from", from);
    q.add("limit", &limit.clamp(1, 1000).to_string());
    format!("/v1/changes{}", q.as_str())
}

/// The records of a batch answer and the position it ends at.
fn batch_of(mut v: Value) -> Result<(VecDeque<Value>, String)> {
    let at = v["position"].as_str().ok_or_else(|| Error::Decode("a batch of changes without a position".into()))?.to_string();
    let Value::Array(a) = v["changes"].take() else {
        return Err(Error::Decode("a batch of changes without its changes".into()));
    };
    Ok((a.into(), at))
}

impl StreamConn {
    /// Whether another opening gets a connection of its own: a single native connection does not.
    fn reopens(&self) -> bool {
        match self {
            StreamConn::Sync(n) => n.reconnects(),
            #[cfg(feature = "async")]
            StreamConn::Async(a) => a.n.reconnects(),
            StreamConn::Http(_) => true,
        }
    }

    /// Opens a stream from `from`: its source and the position it starts after.
    fn open(&self, paths: &[String], from: &str, buffer: usize) -> Result<(StreamSrc, Option<String>)> {
        let p: Vec<&str> = paths.iter().map(String::as_str).collect();
        match self {
            StreamConn::Sync(n) => {
                let c = n.changes_opened(&p, from, buffer, crate::native::DEFAULT_CHANGE_BUFFER)?;
                let start = c.start_position().map(String::from);
                Ok((StreamSrc::Sync(c), start))
            }
            #[cfg(feature = "async")]
            StreamConn::Async(a) => {
                let c = a.block(a.n.changes_opened(&p, from, buffer, crate::native::DEFAULT_CHANGE_BUFFER))?;
                let start = c.start_position().map(String::from);
                Ok((StreamSrc::Async(Box::pin(c)), start))
            }
            StreamConn::Http(db) => {
                let (pending, next) = batch_of(db.conn.http("GET", &batch_path(paths, from, buffer), None)?)?;
                let start = if from == "now" { next.clone() } else { from.to_string() };
                Ok((StreamSrc::Http { pending, next }, Some(start)))
            }
        }
    }
}

/// Sleeps `d`, leaving early when `stop` says so; whether it did.
fn pause(d: Duration, stop: &dyn Fn() -> bool) -> bool {
    let end = std::time::Instant::now() + d;
    loop {
        if stop() {
            return true;
        }
        let left = end.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return false;
        }
        std::thread::sleep(left.min(Duration::from_millis(20)));
    }
}

impl LayoutSource for StreamConn {
    fn layout_fields(&self, id: &str) -> Result<Option<crate::native::LayoutFields>> {
        match self {
            StreamConn::Sync(n) => n.known_layout(id),
            #[cfg(feature = "async")]
            StreamConn::Async(a) => Ok(a.n.layout_fields(id)),
            StreamConn::Http(db) => db.layout_fields(id),
        }
    }
}

impl<C> ChangeStream<C> {
    fn new(conn: StreamConn, src: StreamSrc, paths: Vec<String>, start: Option<String>, buffer: usize, poll: Duration) -> ChangeStream<C> {
        ChangeStream { conn, src, paths, at: start.clone(), start, buffer, poll, failures: 0, ended: false, _c: PhantomData }
    }

    /// The position the stream starts after, as the server fixed it when [`Watch::stream`]
    /// returned (OliviaDB/oliviadb#379): a write made after the call is on the stream. `None`
    /// when the server did not confirm it (native protocol, older than 0.6): the start was then
    /// fixed when it first read the log, and a write made right after the call may fall before it.
    pub fn start_position(&self) -> Option<&str> {
        self.start.as_deref()
    }
    /// Whether the server confirmed the start ([`ChangeStream::start_position`] is `Some`).
    pub fn start_confirmed(&self) -> bool {
        self.start.is_some()
    }
    /// The position after the last record taken from the stream (before the first, the start):
    /// a stream opened [`Watch::from`] it has exactly the records after it.
    pub fn position(&self) -> Option<&str> {
        self.at.as_deref()
    }

    fn took(&mut self, v: &Value) {
        if let Some(p) = v["position"].as_str() {
            self.at = Some(p.to_string());
        }
        self.failures = 0;
    }

    /// What follows an error of the stream: how long to wait before it is opened again, or the
    /// error the stream ends with.
    fn cut_off(&mut self, e: Error, opening: bool) -> std::result::Result<Duration, Error> {
        let refused_opening = opening && e.status() == Some(401);
        if !refused_opening && resumable(&e, self.conn.reopens()) && self.at.is_some() && self.failures < RESUME_ATTEMPTS {
            // `stream-paused` names the position after the last record it sent, all of which
            // have been taken: records the caller may not see are passed over.
            if let Error::Api(p) = &e {
                if let Some(at) = p.members.as_deref().and_then(|m| m.position.as_deref()) {
                    self.at = Some(at.to_string());
                }
            }
            self.failures += 1;
            self.src = StreamSrc::Lost;
            return Ok(Duration::from_millis(50 << self.failures));
        }
        self.ended = true;
        self.src = StreamSrc::Lost;
        Err(named(e, self.at.as_deref()))
    }

    /// The next record in the HTTP JSON form, waiting for one; `None` when the stream is over or
    /// `stop` said so.
    fn next_value(&mut self, stop: &dyn Fn() -> bool) -> Option<Result<Value>> {
        loop {
            if self.ended || stop() {
                return None;
            }
            let opening = matches!(self.src, StreamSrc::Lost);
            let item: Result<Value> = match &mut self.src {
                StreamSrc::Sync(c) => c.next_until(stop)?.and_then(|c| c.to_json()),
                #[cfg(feature = "async")]
                StreamSrc::Async(c) => {
                    use futures_core::Stream;
                    let StreamConn::Async(a) = &self.conn else { unreachable!() };
                    a.block_opt(std::future::poll_fn(|cx| c.as_mut().poll_next(cx)))?.and_then(|c| c.to_json())
                }
                StreamSrc::Http { pending, next } => match pending.pop_front() {
                    Some(v) => Ok(v),
                    None => {
                        let StreamConn::Http(db) = &self.conn else { unreachable!() };
                        match db.conn.http("GET", &batch_path(&self.paths, next, self.buffer), None).and_then(batch_of) {
                            Ok((batch, at)) => {
                                self.failures = 0;
                                let empty = batch.is_empty();
                                *pending = batch;
                                *next = at;
                                if empty && pause(self.poll, stop) {
                                    return None;
                                }
                                continue;
                            }
                            Err(e) => Err(e),
                        }
                    }
                },
                StreamSrc::Lost => {
                    let from = self.at.clone().unwrap_or_default();
                    match self.conn.open(&self.paths, &from, self.buffer) {
                        Ok((src, _)) => {
                            self.src = src;
                            continue;
                        }
                        Err(e) => Err(e),
                    }
                }
            };
            match item {
                Ok(v) => {
                    self.took(&v);
                    return Some(Ok(v));
                }
                Err(e) => match self.cut_off(e, opening) {
                    Ok(wait) => {
                        if pause(wait, stop) {
                            return None;
                        }
                    }
                    Err(e) => return Some(Err(e)),
                },
            }
        }
    }
}

impl<C: AnyModel> ChangeStream<C> {
    /// The next change as a future; `None` when the stream ended. For a stream opened with
    /// [`Watch::stream_async`]; dropping the future loses no record.
    #[cfg(feature = "async")]
    pub async fn next_async(&mut self) -> Option<Result<Change<C>>> {
        use futures_core::Stream;
        loop {
            if self.ended {
                return None;
            }
            let StreamConn::Async(a) = &self.conn else {
                return Some(Err(Error::Config("next_async: the stream is not over a native connection on tokio".into())));
            };
            let opening = matches!(self.src, StreamSrc::Lost);
            let item = match &mut self.src {
                StreamSrc::Async(c) => std::future::poll_fn(|cx| c.as_mut().poll_next(cx)).await?.and_then(|c| c.to_json()),
                StreamSrc::Lost => {
                    let from = self.at.clone().unwrap_or_default();
                    let p: Vec<&str> = self.paths.iter().map(String::as_str).collect();
                    match a.n.changes_opened(&p, &from, self.buffer, crate::native::DEFAULT_CHANGE_BUFFER).await {
                        Ok(c) => {
                            self.src = StreamSrc::Async(Box::pin(c));
                            continue;
                        }
                        Err(e) => Err(e),
                    }
                }
                _ => return Some(Err(Error::Config("next_async: the stream was not opened with stream_async".into()))),
            };
            match item {
                Ok(v) => {
                    self.took(&v);
                    return Some(Change::from_json_in(&v, Some(&self.conn)));
                }
                Err(e) => match self.cut_off(e, opening) {
                    Ok(wait) => tokio::time::sleep(wait).await,
                    Err(e) => return Some(Err(e)),
                },
            }
        }
    }

    /// The next change as [`Iterator::next`] gives it, giving up (`None`) when `stop` says so
    /// while the stream is silent: a thread that reads for a receiver that was dropped.
    pub(crate) fn next_until(&mut self, stop: &dyn Fn() -> bool) -> Option<Result<Change<C>>> {
        let item = self.next_value(stop)?;
        Some(item.and_then(|v| Change::from_json_in(&v, Some(&self.conn))))
    }
}

impl<C: AnyModel> Iterator for ChangeStream<C> {
    type Item = Result<Change<C>>;
    fn next(&mut self) -> Option<Result<Change<C>>> {
        self.next_until(&|| false)
    }
}

// ---- untyped ----

/// A node of any type (`get_untyped`, `list_untyped`).
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    /// Schema node type name.
    pub type_: String,
    /// Canonical slash-separated path of the node.
    pub path: String,
    /// Decoded JSON map of key parts for this node's level.
    pub key: Map<String, Value>,
    /// Decoded JSON map of visible non-key fields.
    pub fields: Map<String, Value>,
    /// Layout fingerprint with which the node was written.
    pub layout: String,
    /// Children by type, in a tree read.
    pub children: Option<std::collections::BTreeMap<String, Vec<Node>>>,
}

impl Node {
    /// Decodes an untyped [`Node`] from an API JSON object.
    pub fn from_json(v: &Value) -> Node {
        let obj = |k: &str| v.get(k).and_then(|x| x.as_object()).cloned().unwrap_or_default();
        Node {
            type_: v["type"].as_str().unwrap_or("").to_string(),
            path: v["path"].as_str().unwrap_or("").to_string(),
            key: obj("key"),
            fields: obj("fields"),
            layout: v["layout"].as_str().unwrap_or("").to_string(),
            children: v
                .get("children")
                .and_then(|c| c.as_object())
                .map(|c| c.iter().map(|(t, a)| (t.clone(), a.as_array().map(|a| a.iter().map(Node::from_json).collect()).unwrap_or_default())).collect()),
        }
    }
}

/// Builder for an untyped node or subtree read request; execute with `.send()`.
#[must_use = "a request does nothing until .send() is called"]
pub struct UntypedGet<'a> {
    db: &'a Db,
    p: Path,
    tree: bool,
    as_of: Option<String>,
}

impl UntypedGet<'_> {
    /// Requests the entire granted subtree under this node in one read.
    pub fn tree(mut self) -> Self {
        self.tree = true;
        self
    }
    /// Pins the read to snapshot version `v`.
    pub fn as_of(mut self, v: Version) -> Self {
        self.as_of = Some(v.0.to_string());
        self
    }
    /// Read as of a time: the newest state at that instant (also for an instant after the last
    /// commit), when the profile says `as_of allowed`. The instant is sent as RFC 3339 in UTC to
    /// the millisecond (OliviaDB/oliviadb#325).
    pub fn as_of_time(mut self, t: std::time::SystemTime) -> Self {
        self.as_of = Some(rfc3339_utc(t));
        self
    }
    /// Executes the untyped read synchronously and returns the decoded [`Node`].
    pub fn send(self) -> Result<Node> {
        self.db.conn.drive(self.run())
    }
    /// [`UntypedGet::send`] as a future (needs a `Db` over `AsyncNative`).
    #[cfg(feature = "async")]
    pub async fn send_async(self) -> Result<Node> {
        self.db.conn.require_async()?;
        self.run().await
    }
    async fn run(self) -> Result<Node> {
        let mut q = vec![];
        if self.tree {
            q.push(("tree", "true".to_string()));
        }
        if let Some(v) = self.as_of {
            q.push(("as_of", v));
        }
        Ok(Node::from_json(&self.db.conn.read(&self.p, &q, false).await?))
    }
}

/// Builder for an untyped collection listing request; execute with `.send()`.
#[must_use = "a request does nothing until .send() is called"]
pub struct UntypedList<'a> {
    db: &'a Db,
    p: Path,
    params: Vec<(&'static str, String)>,
}

impl UntypedList<'_> {
    /// Starts listing strictly after cursor or key `k`.
    pub fn after(mut self, k: impl IntoAfter) -> Self {
        self.params.push(("after", k.into_after().0));
        self
    }
    /// Caps the page to at most `n` nodes.
    pub fn limit(mut self, n: u32) -> Self {
        self.params.push(("limit", n.to_string()));
        self
    }
    /// Executes the untyped listing synchronously and returns one [`Page`] of nodes.
    pub fn send(self) -> Result<Page<Node>> {
        self.db.conn.drive(self.run())
    }
    /// [`UntypedList::send`] as a future (needs a `Db` over `AsyncNative`).
    #[cfg(feature = "async")]
    pub async fn send_async(self) -> Result<Page<Node>> {
        self.db.conn.require_async()?;
        self.run().await
    }
    async fn run(self) -> Result<Page<Node>> {
        let v = self.db.conn.read(&self.p, &self.params, true).await?;
        let nodes = v["nodes"].as_array().map(|a| a.iter().map(Node::from_json).collect()).unwrap_or_default();
        Ok(Page { nodes, next: v["next"].as_str().map(String::from), version: version_of(&v)?, one_state: true })
    }
}

#[cfg(test)]
mod tests {
    /// The first copy of a keyed write gets no answer, the second is refused for its credential:
    /// what happened to the write stays unknown (token function, rule 5).
    #[test]
    fn a_401_after_a_lost_answer_is_an_unknown_outcome() {
        struct LostThenRefused(std::sync::atomic::AtomicUsize);
        impl crate::Transport for LostThenRefused {
            fn send(&self, _: &str, _: &str, _: Option<&str>) -> super::Result<(u16, String)> {
                match self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                    0 => Err(super::Error::io("fixture: no answer")),
                    _ => Ok((401, r#"{"type":"about:blank","title":"unauthorized","status":401,"detail":"token expired","retryable":false}"#.into())),
                }
            }
        }
        let db = super::Db::new(super::Conn::Http(Box::new(LostThenRefused(Default::default()))));
        let body = serde_json::json!({"idempotency_key": "k", "ops": []});
        let e = db.conn.drive(db.conn.txn(&body)).unwrap_err();
        assert!(e.outcome_unknown(), "{e}");
    }

    #[test]
    fn the_pause_before_a_further_run_is_drawn_up_to_an_end_that_doubles_up_to_200_ms() {
        for (k, end) in [(1, 20), (2, 40), (3, 80), (4, 160), (5, 200), (1000, 200)] {
            let drawn: Vec<u128> = (0..20_000).map(|_| super::rerun_pause(k).as_millis()).collect();
            assert_eq!((drawn.iter().min(), drawn.iter().max()), (Some(&1), Some(&end)), "run {k}");
        }
    }

    // OliviaDB/oliviadb#344: a reference is built from a typed path, which encodes the key parts
    // (spec/path-keys.md: `%20` for a space, `%2C` for `,`), so the reference equals the one read
    // back from the server and needs no encoding by the caller.
    #[test]
    fn a_reference_is_built_from_a_typed_path() {
        struct Owner(super::Path);
        impl super::NodePath for Owner {
            type Model = super::doc_fixture::Note;
            fn path(&self) -> super::Path {
                self.0.clone()
            }
        }
        let by_key = super::Ref::to(&Owner(super::Path::root("Customer").key(["S 1"])));
        assert_eq!(by_key, super::Ref::new("S%201"));
        let read_back = <super::Ref<super::doc_fixture::Note> as super::Val>::from_json(&json!("S%201")).unwrap();
        assert_eq!(by_key, read_back);
        let comma = super::Ref::to(&Owner(super::Path::root("Customer").key(["a,b"])));
        assert_eq!(comma.text, "a%2Cb");
        let nested = super::Ref::to(&Owner(super::Path::root("Customer").key(["C1"]).child("Note").key(["N/2"])));
        assert_eq!(nested.text, "C1/N%2F2");
        // #344: the decoded key parts, to compare with the target's own key.
        assert_eq!(by_key.key_parts(), vec!["S 1".to_string()]);
        // The typed key (OliviaDB/oliviadb#344): parts decoded and of the key's types; a text that
        // is no key of the type is an error, not a default.
        let r = super::Ref::<super::doc_fixture::Note>::new("a%2Cb,7");
        assert_eq!(r.key().unwrap(), super::doc_fixture::NoteKey { id: "a,b".into(), n: 7 });
        assert!(super::Ref::<super::doc_fixture::Note>::new("").key().is_err());
        assert!(super::Ref::<super::doc_fixture::Note>::new("a,x").key().is_err());
        assert!(super::Ref::<super::doc_fixture::Note>::new("a").key().is_err());
        assert_eq!(comma.key_parts(), vec!["a,b".to_string()]);
        assert_eq!(nested.key_parts(), vec!["C1".to_string(), "N/2".to_string()]);
        assert!(super::Ref::<super::doc_fixture::Note>::new("").key_parts().is_empty());
        assert_eq!(super::Ref::<super::doc_fixture::Note>::new("a,b%2Cc").key_parts(), vec!["a".to_string(), "b,c".to_string()]);
    }

    // OliviaDB/oliviadb#275: a `put` names the written node (network-api.md, `TxnResult`:
    // `results[].path`); a transaction of several operations has no single path.
    #[test]
    fn a_write_of_one_operation_has_the_path_of_its_result() {
        let one = json!({"version": 5, "results": [{"op": "insert", "path": "Note/N1"}]});
        assert_eq!(super::Written::of(&one).unwrap().path.as_deref(), Some("Note/N1"));
        let two = json!({"version": 5, "results": [{"op": "insert", "path": "Note/N1"}, {"op": "update", "path": "Note/N2"}]});
        assert_eq!(super::Written::of(&two).unwrap().path, None);
        let own = json!({"version": 5, "path": "Note/N9", "results": [{"op": "insert", "path": "Note/N1"}]});
        assert_eq!(super::Written::of(&own).unwrap().path.as_deref(), Some("Note/N9"));
    }

    // OliviaDB/oliviadb#341: the legacy `Decimal` has Eq, Ord and Hash of the value, whatever the
    // scales, and no pair is too large to compare.
    #[test]
    fn a_decimal_is_eq_ord_and_hash_by_value() {
        use std::collections::{BTreeSet, HashSet};
        let d = |s: &str| s.parse::<Decimal>().unwrap();
        assert_eq!(d("1.5"), d("1.50"));
        assert_eq!(d("0"), d("0.000"));
        assert_eq!(d("-0.0"), d("0"));
        assert!(d("1.5") < d("1.51") && d("-1.51") < d("-1.5") && d("-1") < d("0") && d("0") < d("0.001"));
        assert!(d("2") > d("1.999999999") && d("10") > d("9.99") && d("0.01") > d("0.009"));
        let set: HashSet<Decimal> = [d("1.5"), d("1.50"), d("1.500"), d("2")].into_iter().collect();
        assert_eq!(set.len(), 2);
        let sorted: Vec<String> =
            [d("10"), d("-2.5"), d("2.50"), d("0.5"), d("-30")].into_iter().collect::<BTreeSet<_>>().into_iter().map(|x| x.to_string()).collect();
        assert_eq!(sorted, ["-30", "-2.5", "0.5", "2.50", "10"]);
        // A pair whose scales cannot be brought together in 128 bits still compares.
        let big = Decimal::new(i128::MAX, 0);
        let small = Decimal::new(1, 30);
        assert!(big > small && small < big && big != small);
        assert_eq!(big.cmp(&big), std::cmp::Ordering::Equal);
        assert!(Decimal::new(i128::MIN, 0) < Decimal::new(i128::MAX, 38));
    }
    // Scenario "chars" (OliviaDB/oliviadb#647; spec schema.md 4.17, sdk-dsl.md 1): a `chars` limit counts Unicode
    // scalar values, so the same texts pass and fail in every SDK.
    #[test]
    fn a_chars_limit_counts_scalar_values_and_a_plain_one_bytes() {
        use super::{check_limits, compatible};
        use serde_json::{json, Map};
        let run = |limit: &str, v: &str| {
            let mut m = Map::new();
            m.insert("nick".into(), json!(v));
            check_limits(&[("nick", limit)], &m)
        };
        let smile = "\u{1F600}"; // 1 character, 2 UTF-16 units, 4 bytes
        let e = "e\u{301}"; // 2 characters (a combining mark), 3 bytes
        let thumb = "\u{1F44D}\u{1F3FD}"; // 2 characters, 4 UTF-16 units, 8 bytes
        for limit in ["string(4 chars)", "string(4 chars,ebcdic(37))"] {
            for ok in [smile.repeat(4), e.repeat(2), thumb.repeat(2), "abcd".to_string()] {
                assert!(run(limit, &ok).is_ok(), "{ok}");
            }
            for bad in [smile.repeat(5), e.repeat(2) + "e", "abcde".to_string()] {
                let x = run(limit, &bad).unwrap_err();
                assert_eq!((x.status(), x.field()), (Some(422), Some("nick")), "{bad}");
                assert!(matches!(&x, crate::error::Error::Api(p) if p.members.as_ref().and_then(|m| m.limit) == Some(4)), "{x:?}");
            }
        }
        assert!(run("string(4)", smile).is_ok() && run("string(4,ebcdic(37))", "abcd").is_ok());
        assert!(run("string(4)", &format!("{smile}a")).is_err() && run("string(4,ebcdic(37))", "abcde").is_err());
        // a widening to characters reads older nodes, and code a version behind reads newer ones
        assert!(compatible("string(4)", "string(4 chars)") && compatible("string(4)", "string(9 chars)"));
        assert!(compatible("string(4 chars)", "string(4)") && compatible("string(4 chars)", "string(9 chars)"));
        assert!(compatible("string(4,ebcdic(37))", "string(4 chars,ebcdic(37))"));
        assert!(!compatible("string(8)", "string(4 chars)") && !compatible("string(4)", "string(8)"));
        assert!(!compatible("string(4)", "string(4 chars,ebcdic(37))"));
    }

    // OliviaDB/oliviadb#120. The server's codec enforces these on a write (`string(n)` in UTF-8
    // bytes, `decimal(p,s)`: fraction digits then total digits, an integer's range, `bytes(n)`:
    // exactly n bytes); expected values follow from the descriptors' definitions.
    #[test]
    fn limits_refuse_what_the_server_refuses() {
        use super::check_limits;
        use serde_json::{json, Map, Value};
        let run = |limit: &str, v: Value| {
            let mut m = Map::new();
            m.insert("f".into(), v);
            check_limits(&[("f", limit)], &m)
        };
        assert!(run("string(4)", json!("\u{e9}\u{e9}")).is_ok(), "two 2-byte characters are 4 bytes");
        let e = run("string(3)", json!("\u{e9}\u{e9}")).unwrap_err();
        assert_eq!((e.status(), e.field()), (Some(422), Some("f")));
        assert!(run("decimal(5,2)", json!("123.45")).is_ok());
        assert!(run("decimal(5,2)", json!("123.456")).is_err(), "fraction digits");
        assert!(run("decimal(5,2)", json!("1234.5")).is_err(), "digits");
        assert!(run("decimal(5,2)", json!("-0.5")).is_ok());
        assert!(run("uint8", json!(255)).is_ok() && run("uint8", json!(256)).is_err() && run("uint8", json!(-1)).is_err());
        assert!(run("int8", json!(-128)).is_ok() && run("int8", json!(-129)).is_err());
        assert!(run("int64", json!("9223372036854775807")).is_ok() && run("int64", json!("9223372036854775808")).is_err());
        assert!(run("bytes(2)", json!("abcd")).is_ok() && run("bytes(2)", json!("ab")).is_err());
        let none = Map::new();
        assert!(check_limits(&[("f", "string(1)")], &none).is_ok(), "a field not set is not checked");
    }

    use super::*;

    /// OliviaDB/oliviadb#171 (spec native-protocol.md 4): a committed write whose answer did not
    /// fit a frame is a 200 with `results: []` and `results_omitted: true`.
    #[test]
    fn a_write_whose_results_were_left_out_says_so() {
        let w = super::Written::of(&serde_json::json!({"version": 9, "results": [], "results_omitted": true})).unwrap();
        assert!(w.results_omitted && w.ops.is_empty());
        let w = super::Written::of(&serde_json::json!({"version": 9, "results": [{"op": "insert"}]})).unwrap();
        assert!(!w.results_omitted);
        assert_eq!(w.op(), Some("insert"));
    }

    /// OliviaDB/oliviadb#569: a single PATCH answers `{"path", "version"}`: the operation is the one sent;
    /// an answer that names its results keeps them.
    #[test]
    fn a_single_write_answer_without_results_has_the_operation_the_client_sent() {
        let v = serde_json::json!({"path": "Note/N1", "version": "5"});
        let w = super::Written::of_sent(&v, "update").unwrap();
        assert_eq!((w.outcome(), w.ops.as_slice()), (Some(super::Outcome::Updated), ["update".to_string()].as_slice()));
        let w = super::Written::of_sent(&serde_json::json!({"version": 9, "results": [{"op": "unchanged"}]}), "update").unwrap();
        assert_eq!(w.outcome(), Some(super::Outcome::Unchanged));
        let w = super::Written::of_sent(&serde_json::json!({"version": 9, "results": [], "results_omitted": true}), "insert").unwrap();
        assert!(w.ops.is_empty() && w.outcome().is_none());
    }

    #[test]
    fn decimals_dates_and_timestamps_as_the_network_api_writes_them() {
        // docs/network-api.md, "Values": decimals at their scale, dates YYYY-MM-DD, timestamps
        // with six fraction digits and Z.
        let d: Decimal = "-12.50".parse().unwrap();
        assert_eq!((d.unscaled, d.scale), (-1250, 2));
        assert_eq!(d.to_string(), "-12.50");
        assert_eq!(d, "-12.5".parse::<Decimal>().unwrap());
        assert_eq!((-d).to_string(), "12.50");
        assert!("1.2.3".parse::<Decimal>().is_err() && "".parse::<Decimal>().is_err());
        // 2000-03-01 is day 11017 (30 years of 365 days and 7 leap days, then 59 + 1 days of 2000).
        assert_eq!(Date::ymd(2000, 3, 1).days, 11017);
        assert_eq!("2000-03-01".parse::<Date>().unwrap(), Date { days: 11017 });
        assert_eq!(Date { days: 11017 }.to_string(), "2000-03-01");
        let t: Timestamp = "1970-01-02T00:00:01.5Z".parse().unwrap();
        assert_eq!(t.micros, 86_401_500_000);
        assert_eq!(t.to_string(), "1970-01-02T00:00:01.500000Z");
    }

    #[test]
    fn paths_encode_key_parts() {
        // spec/path-keys.md: parts percent-encoded and joined by ","; "~" then the ordinal.
        let p = Path::root("Customer").key(["C 4/x"]).child("Txn").key(["2026-01-02T03:04:05Z", "1"]);
        assert_eq!(p.as_str(), "Customer/C%204%2Fx/Txn/2026-01-02T03:04:05Z,1");
        assert_eq!(Path::root("Customer").key(["C1"]).child("Note").level("~02").as_str(), "Customer/C1/Note/~02");
        assert_eq!(Cursor::from("a,b").0, "a%2Cb");
    }

    #[test]
    fn a_cut_tree_names_its_cut_listings_and_pages_them() {
        // docs/network-api.md, Reads: the tree node's `next` maps each cut listing's path to
        // the next of a plain listing; an empty text is a listing the limit never started.
        struct N(String);
        impl Model for N {
            const TYPE: &'static str = "Customer/Note";
            const LAYOUT: &'static str = "sha256:aa";
            const FIELDS: &'static [(u32, &'static str, &'static str)] = &[];
            fn decode(r: &Raw) -> Result<Self> {
                Ok(N(r.field::<String>("text")?))
            }
            fn to_fields(&self) -> Map<String, Value> {
                Map::new()
            }
        }
        let note = |t: &str| json!({"type": "Note", "layout": "sha256:aa", "key": {"~": "01"}, "fields": {"text": t}});
        let v = json!({"path": "Customer/C9", "version": 7, "type": "Customer", "fields": {},
            "children": {"Note": [note("a"), note("b")], "Card": []},
            "next": {"Customer/C9/Note": "b~02", "Customer/C9/Card": ""}});
        let r = Raw::new(&v);
        let mut cuts = r.cuts();
        cuts.sort_by(|a, b| a.listing.cmp(&b.listing));
        assert_eq!(cuts, [Cut { listing: "Customer/C9/Card".into(), next: String::new() }, Cut { listing: "Customer/C9/Note".into(), next: "b~02".into() }]);
        let p = r.children_page::<N>("Note").unwrap();
        assert_eq!((p.nodes.len(), p.next.as_deref(), p.version), (2, Some("b~02"), Version(7)));
        assert_eq!(p.nodes[1].0, "b");
        let p = r.children_page::<N>("Card").unwrap();
        assert_eq!((p.nodes.len(), p.next.as_deref()), (0, Some("")), "cut before its first child");
        // OliviaDB/oliviadb#266: a tree that was cut is not a complete tree, so an empty (or short)
        // list in it is not "no children".
        assert!(!r.is_tree());
        assert!(Raw::new(&json!({"path": "Customer/C9", "version": 7, "children": {"Note": []}})).is_tree());
        assert!(!Raw::new(&json!({"path": "Customer/C9", "version": 7})).is_tree(), "a node read");
        // No `next` member: nothing was cut.
        let w = json!({"path": "Customer/C9", "version": 7, "children": {"Note": [note("a")]}});
        assert!(Raw::new(&w).cuts().is_empty());
        assert_eq!(Raw::new(&w).children_page::<N>("Note").unwrap().next, None);
    }

    // OliviaDB/oliviadb#269: the default `txn scope aggregate` refuses a transaction that writes
    // two aggregate records (403, nothing applied); the batch is then sent by root.
    fn forbidden() -> Error {
        Error::Api(Problem { kind: "https://olivia-db.com/problems/forbidden".into(), title: "forbidden".into(), status: 403, ..Default::default() })
    }

    #[test]
    fn a_batch_of_several_roots_is_sent_again_by_root_after_a_403() {
        let paths = ["Customer/C1", "Customer/C1/Account/A1", "Customer/C2", "Customer/C2/Account/B1", "Customer/C1/Account/A3"];
        let by_root = std::sync::atomic::AtomicBool::new(false);
        let mut sent: Vec<Vec<&str>> = vec![];
        let mut b = RootBatch::new(&paths, 0..5, &by_root, true);
        while let Some(r) = b.next_tx() {
            sent.push(paths[r.clone()].to_vec());
            let roots: std::collections::BTreeSet<String> = paths[r.clone()].iter().map(|p| p.splitn(3, '/').take(2).collect::<Vec<_>>().join("/")).collect();
            let res = if roots.len() > 1 { Err(forbidden()) } else { Ok(()) };
            b.done(r, res, &by_root);
        }
        assert_eq!(sent[0].len(), 5, "the whole batch first");
        assert_eq!(&sent[1..], [vec!["Customer/C1", "Customer/C1/Account/A1"], vec!["Customer/C2", "Customer/C2/Account/B1"], vec!["Customer/C1/Account/A3"]]);
        assert!(by_root.load(std::sync::atomic::Ordering::SeqCst));
        assert!(b.out.iter().all(|(_, r)| matches!(r, Some(Ok(())))));
        // The next batch of the call is cut by root at once.
        let mut b = RootBatch::new(&paths, 0..5, &by_root, true);
        let mut n = 0;
        while let Some(r) = b.next_tx() {
            n += 1;
            b.done(r, Ok(()), &by_root);
        }
        assert_eq!(n, 3);
    }

    // OliviaDB/oliviadb#269: a chunk above `txn scope cross max N` is refused with 413 `txn-too-large`
    // and nothing applied; it is halved and sent again, so the call neither reports Ok with every
    // item failed nor needs `.chunk(n)` set to the bound.
    #[test]
    fn a_chunk_above_the_transaction_bound_is_halved_after_a_413() {
        let too_large = || {
            Error::Api(Problem { kind: "https://olivia-db.com/problems/txn-too-large".into(), title: "too large".into(), status: 413, ..Default::default() })
        };
        let paths = ["R/a"; 10];
        let by_root = std::sync::atomic::AtomicBool::new(false);
        let mut b = RootBatch::new(&paths, 0..10, &by_root, true);
        let mut sent = vec![];
        while let Some(r) = b.next_tx() {
            sent.push(r.len());
            let res = if r.len() > 3 { Err(too_large()) } else { Ok(()) };
            b.done(r, res, &by_root);
        }
        assert_eq!(sent, [10, 5, 2, 3, 5, 2, 3]);
        assert!(b.out.iter().all(|(_, r)| matches!(r, Some(Ok(())))));
        assert_eq!(b.out.iter().map(|(r, _)| r.len()).sum::<usize>(), 10, "every node is covered once");
        // One node that is still too large is a failure, not a loop.
        let mut b = RootBatch::new(&paths, 0..1, &by_root, true);
        let r = b.next_tx().unwrap();
        b.done(r, Err(too_large()), &by_root);
        assert!(matches!(b.out[0].1, Some(Err(_))));
        // A plain 413 (a body limit) is not halved.
        let mut b = RootBatch::new(&paths, 0..4, &by_root, true);
        let r = b.next_tx().unwrap();
        b.done(r, Err(Error::Api(Problem { status: 413, ..Default::default() })), &by_root);
        assert!(b.next_tx().is_none());
    }

    // OliviaDB/oliviadb#1122: the server limits a request body to 1 MiB (413 `body-too-large`,
    // nothing applied). 20 nodes of 90 KB are 1.8 MB: halved, all are stored.
    #[test]
    fn a_chunk_above_the_request_size_limit_is_halved_after_a_413() {
        let paths = ["R/a"; 20];
        let by_root = std::sync::atomic::AtomicBool::new(false);
        let mut b = RootBatch::new(&paths, 0..20, &by_root, true);
        let mut sent = vec![];
        while let Some(r) = b.next_tx() {
            sent.push(r.len());
            let too_large = Problem { kind: "https://olivia-db.com/problems/body-too-large".into(), status: 413, ..Default::default() };
            let res = if r.len() * 90_000 > 1 << 20 { Err(Error::Api(too_large)) } else { Ok(()) };
            b.done(r, res, &by_root);
        }
        assert_eq!(sent, [20, 10, 10]);
        assert!(b.out.iter().all(|(_, r)| matches!(r, Some(Ok(())))));
    }

    #[test]
    fn a_403_of_one_root_is_a_failure_and_stops_the_rest_in_order() {
        let paths = ["Shelf/a", "Shelf/b", "Shelf/c"];
        let by_root = std::sync::atomic::AtomicBool::new(true);
        let mut b = RootBatch::new(&paths, 0..3, &by_root, true);
        while let Some(r) = b.next_tx() {
            let res = if r.start == 1 { Err(forbidden()) } else { Ok(()) };
            b.done(r, res, &by_root);
        }
        let kinds: Vec<&str> = b
            .out
            .iter()
            .map(|(_, r)| match r {
                Some(Ok(())) => "ok",
                Some(Err(_)) => "failed",
                None => "not sent",
            })
            .collect();
        assert_eq!(kinds, ["ok", "failed", "not sent"]);
    }

    #[test]
    fn a_change_record_decodes_each_side() {
        // docs/network-api.md, "Change stream": before and after are the node's fields, the
        // record names its type, node key and layout.
        struct M(String);
        impl AnyModel for M {
            fn from_any(r: &Raw) -> Result<M> {
                r.check("Customer/Account", "sha256:aa")?;
                Ok(M(r.field::<String>("status")?))
            }
        }
        let v = json!({"key": "k1", "position": "agg_7", "path": "Customer/C1/Account/A1", "type": "Account", "op": "replace",
            "version": 7, "node_key": {"number": "A1"}, "before": {"status": "open"}, "after": {"status": "closed"}, "layout": "sha256:aa"});
        let c: Change<M> = Change::from_json(&v).unwrap();
        assert_eq!((c.op, c.before.unwrap().0, c.after.unwrap().0), (Op::Replace, "open".to_string(), "closed".to_string()));
        let mut d = v.clone();
        d["op"] = json!("delete");
        d.as_object_mut().unwrap().remove("after");
        assert!(Change::<M>::from_json(&d).unwrap().after.is_none());
    }

    #[test]
    fn a_typed_change_tells_an_erasure_from_a_delete() {
        // OliviaDB/oliviadb#308: an erased record has neither side; a plain delete has `erased` false.
        struct M;
        impl AnyModel for M {
            fn from_any(_: &Raw) -> Result<M> {
                Ok(M)
            }
        }
        let erased = json!({"key": "k1", "position": "agg_7", "path": "", "type": "", "op": "delete", "version": 7, "erased": true});
        let c: Change<M> = Change::from_json(&erased).unwrap();
        assert!(c.erased && c.op == Op::Delete && c.before.is_none() && c.after.is_none());
        let plain = json!({"key": "k1", "position": "agg_7", "path": "Customer/C1", "type": "Customer", "op": "delete", "version": 7});
        assert!(!Change::<M>::from_json(&plain).unwrap().erased);
    }

    /// spec/sdk-dsl.md 1: a name under another number is read only when the server has the model's
    /// layout; else the two were numbered in two places.
    #[test]
    fn a_name_numbered_elsewhere_is_refused_unless_the_server_has_the_models_layout() {
        struct Server(bool);
        impl LayoutSource for Server {
            fn layout_fields(&self, id: &str) -> Result<Option<crate::native::LayoutFields>> {
                let f = |a: &[(u32, &str)]| std::sync::Arc::new(a.iter().map(|(n, x)| (*n, x.to_string(), "string(8)".to_string())).collect::<Vec<_>>());
                Ok(match id {
                    "sha256:server" => Some(f(&[(1, "memo"), (2, "name")])),
                    "sha256:model" if self.0 => Some(f(&[(5, "memo")])),
                    _ => None,
                })
            }
        }
        let v = json!({"type": "A", "path": "A/1", "layout": "sha256:server", "fields": {"memo": "m", "name": "n"}});
        let model = [(1, "name", "string(8)"), (2, "memo", "string(8)")];
        let e = Raw { v: &v, layouts: Some(&Server(false)) }.adapt("A", "sha256:model", &model).unwrap_err().to_string();
        assert!(e.contains("A.name") && e.contains("field 1") && e.contains("field 2"), "{e}");
        // Code generated after `memo` was removed and added again reads an older node.
        let a = Raw { v: &v, layouts: Some(&Server(true)) }.adapt("A", "sha256:model", &[(5, "memo", "string(8)")]).unwrap().unwrap();
        assert!(a["fields"]["memo"].is_string());
    }

    #[test]
    fn a_change_op_a_newer_server_sends_is_a_value_not_a_decode_error() {
        // OliviaDB/oliviadb#108: Op is non_exhaustive with a fallback; an older client keeps
        // reading a stream that carries an operation it does not know.
        struct M;
        impl AnyModel for M {
            fn from_any(_: &Raw) -> Result<M> {
                Ok(M)
            }
        }
        let v = json!({"key": "k1", "position": "agg_7", "path": "Customer/C1", "type": "Customer", "op": "truncate", "version": 7});
        assert_eq!(Change::<M>::from_json(&v).unwrap().op, Op::Unknown);
        let mut none = v.clone();
        none.as_object_mut().unwrap().remove("op");
        assert!(matches!(Change::<M>::from_json(&none), Err(Error::Decode(_))));
    }

    struct Written(Vec<(u32, String, String)>);
    impl LayoutSource for Written {
        fn layout_fields(&self, id: &str) -> Result<Option<crate::native::LayoutFields>> {
            Ok((id == "sha256:old").then(|| std::sync::Arc::new(self.0.clone())))
        }
    }

    #[test]
    fn an_older_layout_is_read_by_field_number() {
        // Written: field 1 under its old name, field 3 the model does not have; the model adds
        // field 4 (spec/schema.md 4.5: a new field reads as its type's default).
        let src = Written(vec![(1, "cur".into(), "string(3)".into()), (2, "balance".into(), "decimal(18,2)".into()), (3, "gone".into(), "text".into())]);
        let v = json!({"type": "Account", "layout": "sha256:old", "key": {"number": "1"}, "fields": {"cur": "EUR", "balance": "1.00", "gone": "x"}});
        let r = Raw { v: &v, layouts: Some(&src) };
        let model = [(1, "currency", "string(3)"), (2, "balance", "decimal(18,2)"), (4, "memo", "string(10)"), (5, "opened", "date")];
        let a = r.adapt("Customer/Account", "sha256:new", &model).unwrap().unwrap();
        assert_eq!(a["fields"], json!({"currency": "EUR", "balance": "1.00", "memo": "", "opened": "1970-01-01"}));
        assert_eq!(a["layout"], json!("sha256:new"));
        // The layout the code knows: as it is.
        assert!(Raw { v: &v, layouts: Some(&src) }.adapt("Customer/Account", "sha256:old", &model).unwrap().is_none());
        // Another scale under the same number: a mismatch naming the field and both types.
        let e = r.adapt("Customer/Account", "sha256:new", &[(2, "balance", "decimal(18,3)")]).unwrap_err();
        let m = e.to_string();
        assert!(matches!(e, Error::SchemaMismatch(_)) && m.contains("balance (field 2)") && m.contains("decimal(18,2)") && m.contains("decimal(18,3)"), "{m}");
        // A layout nobody describes: a mismatch, never a guess.
        let w = json!({"type": "Account", "layout": "sha256:other", "fields": {}});
        assert!(matches!(Raw { v: &w, layouts: Some(&src) }.adapt("Customer/Account", "sha256:new", &model), Err(Error::SchemaMismatch(_))));
    }

    #[test]
    fn code_a_version_behind_reads_nodes_of_a_widened_enum() {
        // Core issue 85: `schema plan` called the change "enum widened"; the model has one member
        // less than the layout the nodes were written with.
        let wide = r#"{"enum":[{"name":"open","value":"O"},{"name":"frozen","value":"F"}]}"#;
        let narrow = r#"{"enum":[{"name":"open","value":"O"}]}"#;
        let src = Written(vec![(1, "status".into(), wide.into())]);
        let model = [(1, "status", narrow)];
        let ok = json!({"type": "Account", "layout": "sha256:old", "key": {"number": "1"}, "fields": {"status": "open"}});
        let a = Raw { v: &ok, layouts: Some(&src) }.adapt("Customer/Account", "sha256:new", &model).unwrap().unwrap();
        assert_eq!(a["fields"], json!({"status": "open"}));
        let frozen =
            json!({"path": "Customer/C1/Account/A2", "type": "Account", "layout": "sha256:old", "key": {"number": "2"}, "fields": {"status": "frozen"}});
        let e = Raw { v: &frozen, layouts: Some(&src) }.adapt("Customer/Account", "sha256:new", &model).unwrap_err();
        let m = e.to_string();
        assert!(matches!(e, Error::SchemaMismatch(_)) && m.contains("status (field 1)") && m.contains("frozen"), "{m}");
        assert!(m.contains("node Customer/C1/Account/A2: "), "the error names the node: {m}");
    }

    #[test]
    fn defaults_and_compatible_types() {
        assert_eq!(default_of("decimal(18,2)"), json!("0.00"));
        assert_eq!(default_of("decimal(5,0)"), json!("0"));
        assert_eq!(default_of("int32"), json!(0));
        assert_eq!(default_of("bytes(2)"), json!("0000"));
        assert_eq!(default_of("timestamp"), json!("1970-01-01T00:00:00.000000Z"));
        assert_eq!(default_of(r#"{"enum":[{"name":"open","value":"O"},{"name":"closed","value":"C"}]}"#), json!("open"));
        let e1 = r#"{"enum":[{"name":"open","value":"O"}]}"#;
        let e2 = r#"{"enum":[{"name":"open","value":"O"},{"name":"closed","value":"C"}]}"#;
        // An enum one side widens is compatible both ways (new code reads an older node, code a
        // version behind a newer one); an enum whose members differ is not.
        assert!(compatible(e1, e2) && compatible(e2, e1));
        let e3 = r#"{"enum":[{"name":"open","value":"X"}]}"#;
        assert!(!compatible(e1, e3) && !compatible(e3, e1));
        assert!(!compatible("string(80)", "string(120)") && !compatible("int32", "int64"));
    }

    #[test]
    fn a_node_of_another_layout_is_a_schema_mismatch() {
        let v = json!({"type": "Account", "layout": "sha256:aa", "key": {"number": "1"}, "fields": {"balance": "1.00"}});
        let r = Raw::new(&v);
        assert!(r.check("Customer/Account", "sha256:aa").is_ok());
        assert!(matches!(r.check("Customer/Account", "sha256:bb"), Err(Error::SchemaMismatch(_))));
        assert_eq!(r.field::<Decimal>("balance").unwrap(), Decimal::new(100, 2));
        // A field the answer does not show is an error naming it, never a default.
        let e = r.field::<String>("currency").unwrap_err();
        assert!(e.to_string().contains("Account.currency"), "{e}");
    }
}
