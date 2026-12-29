// SPDX-License-Identifier: Apache-2.0
//! Client of OliviaDB's native protocol (`native-protocol.md` of the specification
//! repository): one long-lived connection (TCP, TLS or a Unix socket) carrying many requests
//! at once, reads answered as **rows**: each node's stored key component and value bytes,
//! described by type descriptors the connection receives once. Nothing is converted on
//! arrival: a [`Node`] borrows its bytes from the received frame, and a field is decoded only
//! when it is read ([`Node::str`], [`Node::int`], [`Node::decimal`], ...), by a [`Field`]
//! resolved once per descriptor ([`Desc::field`]).
//!
//! ```no_run
//! use oliviadb::native::Native;
//! # fn main() -> oliviadb::Result<()> {
//! // TLS (the image's native port, OLIVIADB_NATIVE=1); ca_file for its self-signed certificate.
//! let tls = oliviadb::native::TlsOptions { ca_file: Some("oliviadb-ca.pem".into()), server_name: None };
//! let db = Native::connect_tls("localhost:7655", &tls, "token", "my-api-key")?;
//! let rows = db.get("Customer/C1", &[("tree", "true"), ("each", "100")])?;
//! for n in rows.nodes() {
//!     let n = n?;
//!     if let Some(f) = n.desc().field("amount") {
//!         println!("{} {:?}", n.desc().type_name(), n.decimal(&f));
//!     }
//! }
//! # Ok(()) }
//! ```
//!
//! [`Rows::to_json`] gives a result as the HTTP API's JSON answer (for debugging and the
//! contract tests, which compare the two).

// rustls 0.23.48 deprecates the ring provider constructor (no post-quantum key exchange); the
// ring provider is chosen on purpose, so the warning is allowed in this file.
#![allow(deprecated)]

use crate::trace::{self, Protocol, ReconnectEvent, ReconnectHook, RequestEvent, RequestHook, Traceparent};
use crate::{Cause, Error, Problem, Result, TokenSource};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::Duration;
use std::time::Instant;

const HEADER: usize = 10;
const MORE: u8 = 0x02;

mod op {
    /// Client-to-server handshake frame (`0x01`).
    pub const HELLO: u8 = 0x01;
    /// Server-to-client handshake reply frame (`0x02`).
    pub const READY: u8 = 0x02;
    /// Client authentication frame (`0x03`).
    pub const AUTH: u8 = 0x03;
    /// Server authentication accepted frame (`0x04`).
    pub const AUTH_OK: u8 = 0x04;
    /// Client request frame (`0x10`).
    pub const REQUEST: u8 = 0x10;
    /// Server type descriptor frame (`0x11`).
    pub const DESCRIBE: u8 = 0x11;
    /// Server binary row batch frame (`0x12`).
    pub const ROWS: u8 = 0x12;
    /// Server JSON response frame (`0x13`).
    pub const JSON: u8 = 0x13;
    /// Server RFC 9457 error frame (`0x14`).
    pub const ERROR: u8 = 0x14;
    /// Server change-stream event frame (`0x15`).
    pub const CHANGE: u8 = 0x15;
    /// Server stream-end frame (`0x16`).
    pub const END: u8 = 0x16;
    /// Server layout eviction frame (`0x17`).
    pub const UNDESCRIBE: u8 = 0x17;
    /// Server change-stream started marker frame (`0x18`).
    pub const STARTED: u8 = 0x18;
    /// Client stream cancellation frame (`0x20`).
    pub const CANCEL: u8 = 0x20;
    /// Client flow-control credit replenishment frame (`0x23`).
    pub const CREDIT: u8 = 0x23;
    /// Keepalive ping frame (`0x21`).
    pub const PING: u8 = 0x21;
}

// ---- body fields (spec section 2: big-endian integers, LEB128 varints) ----

struct Rd<'a> {
    b: &'a [u8],
    p: usize,
}

fn short() -> Error {
    Error::Decode("a frame shorter than its fields".into())
}

impl<'a> Rd<'a> {
    fn new(b: &'a [u8]) -> Rd<'a> {
        Rd { b, p: 0 }
    }
    fn at_end(&self) -> bool {
        self.p >= self.b.len()
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let s = self.b.get(self.p..self.p.checked_add(n).ok_or_else(short)?).ok_or_else(short)?;
        self.p += n;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn varint(&mut self) -> Result<u64> {
        let mut v = 0u64;
        for i in 0..10 {
            let x = self.u8()?;
            v |= ((x & 0x7F) as u64) << (7 * i);
            if x & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(Error::Decode("a varint longer than 10 bytes".into()))
    }
    fn lp(&mut self) -> Result<&'a [u8]> {
        let n = usize::try_from(self.varint()?).map_err(|_| short())?;
        self.take(n)
    }
    fn str(&mut self) -> Result<&'a str> {
        std::str::from_utf8(self.lp()?).map_err(|_| Error::Decode("a string that is not UTF-8".into()))
    }
    fn done(&self) -> bool {
        self.p == self.b.len()
    }
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn put_lp(out: &mut Vec<u8>, b: &[u8]) {
    put_varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

fn frame(op: u8, stream: u32, body: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(HEADER + body.len());
    f.extend_from_slice(&((HEADER - 4 + body.len()) as u32).to_be_bytes());
    f.push(op);
    f.push(0);
    f.extend_from_slice(&stream.to_be_bytes());
    f.extend_from_slice(body);
    f
}

// ---- types ----

/// A logical type of a field or key part (`schema.md` 4.1).
#[derive(Debug, Clone, PartialEq)]
pub enum Type {
    /// Fixed-width UTF-8 string (`string(n)`).
    String,
    /// Fixed-length raw byte array (`bytes(n)`).
    Bytes(usize),
    /// Signed or unsigned integer (`int8..64`, `uint8..64`).
    Int {
        /// `true` for signed integers, `false` for unsigned integers.
        signed: bool,
    },
    /// Exact fixed-scale decimal (`decimal(p, s)`).
    Decimal {
        /// Number of fractional decimal digits.
        scale: u32,
    },
    /// Calendar date (`YYYY-MM-DD`).
    Date,
    /// UTC timestamp (`timestamp`).
    Timestamp,
    /// Boolean value (`bool`).
    Bool,
    /// IEEE 754 64-bit floating-point number (`float64`).
    Float64,
    /// Members: (name, stored value).
    Enum(Vec<(String, String)>),
    /// Variable-length UTF-8 text (`text`).
    Text,
    /// Reference to another node (`ref`).
    Ref,
}

fn parse_type(t: &str) -> Result<Type> {
    let bad = || Error::Decode(format!("type {t}"));
    Ok(if t.starts_with("string(") {
        Type::String
    } else if let Some(n) = t.strip_prefix("bytes(").and_then(|x| x.strip_suffix(')')) {
        Type::Bytes(size(n.parse().map_err(|_| bad())?, "a bytes length")?)
    } else if let Some(s) = t.strip_prefix("decimal(").and_then(|x| x.strip_suffix(')')) {
        // Spec native-protocol.md section 5 encodes field scale as u8.
        let scale: u8 = s.split(',').nth(1).unwrap_or("0").trim().parse().map_err(|_| bad())?;
        Type::Decimal { scale: u32::from(scale) }
    } else if t.starts_with("int") {
        Type::Int { signed: true }
    } else if t.starts_with("uint") {
        Type::Int { signed: false }
    } else {
        match t {
            "date" => Type::Date,
            "timestamp" => Type::Timestamp,
            "bool" => Type::Bool,
            "float64" => Type::Float64,
            "text" => Type::Text,
            _ => {
                let v: Value = serde_json::from_str(t).map_err(|_| bad())?;
                if let Some(m) = v.get("enum").and_then(|e| e.as_array()) {
                    Type::Enum(m.iter().map(|x| (x["name"].as_str().unwrap_or("").to_string(), x["value"].as_str().unwrap_or("").to_string())).collect())
                } else if v.get("ref").is_some() {
                    Type::Ref
                } else {
                    return Err(bad());
                }
            }
        }
    })
}

/// A field of a descriptor: where it lies in a node's data and whether the caller sees it.
#[derive(Debug, Clone)]
pub struct Field {
    /// Stable schema field number.
    pub number: u32,
    /// Schema field name.
    pub name: String,
    /// Parsed logical field type.
    pub ty: Type,
    /// The type as the descriptor writes it (`string(80)`, `decimal(18,2)`, the canonical JSON
    /// of an enum or a reference).
    pub type_text: String,
    /// In the tail (`offset` is then the index among the tail fields).
    pub tail: bool,
    /// Byte offset in the fixed area, or zero-based tail index when `tail` is `true`.
    pub offset: usize,
    /// Byte length in the fixed area (or `0` for variable-length tail fields).
    pub length: usize,
    /// Decimal fractional scale for `Type::Decimal` fields (0 otherwise).
    pub scale: u32,
    /// 0 hidden, 1 shown, 2 masked (spec section 5).
    pub shown: u8,
    /// A variant case's discriminator and values, when the field belongs to one.
    case: Option<(u32, Vec<String>)>,
    /// An optional field: the byte of the presence bytes in the fixed area and the bit in it
    /// (spec section 5, `presence`); a set bit means the field has a value.
    pub presence: Option<(usize, u8)>,
}

/// A type descriptor (spec section 5).
#[derive(Debug)]
pub struct Desc {
    /// Layout fingerprint (`sha256:...`) identifying this binary wire layout.
    pub layout: String,
    /// Slash-separated schema type path (for example `Customer/Account`).
    pub type_path: String,
    bucket: usize,
    ordinal: bool,
    /// Key parts: name, type, descending.
    pub key: Vec<(String, Type, bool)>,
    fixed: usize,
    /// Field descriptors in wire layout order.
    pub fields: Vec<Field>,
    defaults: Vec<(Field, Vec<u8>)>,
    children: HashMap<u16, String>,
    /// The fixed `string(n)` fields outside variant cases, by offset (offset, n): node values
    /// carry them trimmed (spec native-protocol.md section 6.3).
    strs: Vec<(usize, usize)>,
}

impl Desc {
    /// The node type's name (the last segment of its type path).
    pub fn type_name(&self) -> &str {
        self.type_path.rsplit('/').next().unwrap_or("")
    }
    /// The aggregate's name.
    pub fn aggregate(&self) -> &str {
        self.type_path.split('/').next().unwrap_or("")
    }
    /// A field by name, to read it from nodes of this descriptor.
    pub fn field(&self, name: &str) -> Option<Field> {
        self.fields.iter().find(|f| f.name == name).cloned()
    }
}

/// An offset or a length of a descriptor: at most 2^31 - 1 (spec native-protocol.md section 5,
/// "What a client refuses").
fn size(v: u64, what: &str) -> Result<usize> {
    i32::try_from(v).ok().and_then(|v| usize::try_from(v).ok()).ok_or_else(|| Error::Decode(format!("{what} above 2^31 - 1")))
}

fn read_field(r: &mut Rd) -> Result<Field> {
    let mut f = read_field_raw(r)?;
    f.ty = parse_type(&f.type_text)?;
    Ok(f)
}

fn read_field_raw(r: &mut Rd) -> Result<Field> {
    Ok(Field {
        number: r.varint()? as u32,
        name: r.str()?.to_string(),
        type_text: r.str()?.to_string(),
        ty: Type::Bool,
        tail: r.u8()? == 1,
        offset: size(r.varint()?, "a field offset")?,
        length: size(r.varint()?, "a field length")?,
        scale: r.u8()? as u32,
        shown: r.u8()?,
        case: None,
        presence: None,
    })
}

fn describe(body: &[u8]) -> Result<(u64, Desc)> {
    let mut r = Rd::new(body);
    let id = r.varint()?;
    let layout = format!("sha256:{}", r.take(32)?.iter().map(|x| format!("{x:02x}")).collect::<String>());
    let _agg = r.str()?;
    let type_path = r.str()?.to_string();
    let _code = r.u16()?;
    let (bucket, ordinal) = (r.u8()? as usize, r.u8()? == 1);
    let mut key = vec![];
    for _ in 0..r.varint()? {
        let n = r.str()?.to_string();
        let t = parse_type(r.str()?)?;
        let desc = r.u8()? == 1;
        let coll = r.str()?;
        if !coll.is_empty() && coll != "binary" {
            return Err(Error::Decode(format!("key collation {coll}: this client reads binary collations only")));
        }
        key.push((n, t, desc));
    }
    let fixed = size(r.varint()?, "a fixed length")?;
    let mut fields = vec![];
    for _ in 0..r.varint()? {
        fields.push(read_field(&mut r)?);
    }
    for _ in 0..r.varint()? {
        let d = r.varint()? as u32;
        let vals: Vec<String> = (0..r.varint()?).map(|_| r.str().map(String::from)).collect::<Result<_>>()?;
        for _ in 0..r.varint()? {
            let mut f = read_field(&mut r)?;
            f.case = Some((d, vals.clone()));
            fields.push(f);
        }
    }
    let mut defaults = vec![];
    for _ in 0..r.varint()? {
        let f = read_field(&mut r)?;
        defaults.push((f, r.lp()?.to_vec()));
    }
    let mut children = HashMap::new();
    for _ in 0..r.varint()? {
        let c = r.u16()?;
        children.insert(c, r.str()?.to_string());
    }
    // The optional trailing `presence` section: a descriptor of a layout without optional
    // fields ends after `children`.
    if !r.at_end() {
        for _ in 0..r.varint()? {
            let number = r.varint()? as u32;
            let byte = size(r.varint()?, "a presence offset")?;
            let bit = r.u8()?;
            // Spec native-protocol.md section 5 and schema.md 4.1 ("Presence bytes"): bit is
            // i mod 8 (0..8). A bit outside a byte is a malformed descriptor.
            if bit >= 8 {
                return Err(Error::Decode(format!("presence bit {bit} outside 0..8")));
            }
            if let Some(f) = fields.iter_mut().find(|f| f.number == number) {
                f.presence = Some((byte, bit));
            }
        }
    }
    let mut strs: Vec<(usize, usize)> =
        fields.iter().filter(|f| f.case.is_none() && !f.tail && matches!(f.ty, Type::String)).map(|f| (f.offset, f.length)).collect();
    strs.sort_unstable();
    Ok((id, Desc { layout, type_path, bucket, ordinal, key, fixed, fields, defaults, children, strs }))
}

type Descs = Arc<HashMap<u64, Arc<Desc>>>;

// ---- values ----

fn be_int(b: &[u8], signed: bool) -> i128 {
    let mut v: i128 = if signed && b.first().is_some_and(|x| x & 0x80 != 0) { -1 } else { 0 };
    for &x in b {
        v = (v << 8) | x as i128;
    }
    v
}

fn packed(b: &[u8]) -> Option<i128> {
    let mut v: i128 = 0;
    for (i, &x) in b.iter().enumerate() {
        let (hi, lo) = (x >> 4, x & 15);
        if hi > 9 {
            return None;
        }
        v = v.checked_mul(10)?.checked_add(i128::from(hi))?;
        if i + 1 < b.len() {
            if lo > 9 {
                return None;
            }
            v = v.checked_mul(10)?.checked_add(i128::from(lo))?;
        } else {
            return match lo {
                0xC | 0xF | 0xA | 0xE => Some(v),
                0xD | 0xB => v.checked_neg(),
                _ => None,
            };
        }
    }
    None
}

/// A decimal's text with `scale` digits after the point.
pub fn decimal_text(unscaled: i128, scale: u32) -> String {
    let digits = unscaled.unsigned_abs().to_string();
    let s = scale as usize;
    let body = if s == 0 {
        digits
    } else {
        let d = format!("{digits:0>width$}", width = s + 1);
        format!("{}.{}", &d[..d.len() - s], &d[d.len() - s..])
    };
    if unscaled < 0 {
        format!("-{body}")
    } else {
        body
    }
}

fn civil(z: i64) -> (i64, u32, u32) {
    let z = i128::from(z) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    ((yoe + era * 400 + i128::from(m <= 2)) as i64, m, d)
}

/// `YYYY-MM-DD` of days since 1970-01-01.
pub fn date_text(days: i64) -> String {
    let (y, m, d) = civil(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// `YYYY-MM-DDTHH:MM:SS.ffffffZ` of microseconds since the epoch.
pub fn timestamp_text(us: i64) -> String {
    let (days, rem) = (us.div_euclid(86_400_000_000), us.rem_euclid(86_400_000_000));
    format!("{}T{:02}:{:02}:{:02}.{:06}Z", date_text(days), rem / 3_600_000_000, rem / 60_000_000 % 60, rem / 1_000_000 % 60, rem % 1_000_000)
}

fn int_json(v: i128) -> Value {
    if v.unsigned_abs() < (1u128 << 53) {
        json!(v as i64)
    } else {
        json!(v.to_string())
    }
}

// ---- nodes ----

/// One node of a result: borrowed from the frame it came in.
pub struct Node<'a> {
    desc: Arc<Desc>,
    /// Tree depth of this node (`0` for the requested root or top-level listing item).
    pub depth: usize,
    /// The node's own key component, as stored (`path-keys.md`).
    pub key: &'a [u8],
    /// The value as received: layout bytes, with the fixed strings trimmed (`trim`).
    data: &'a [u8],
    /// Where each fixed string is in `data`: (layout offset, n, offset in data, trimmed
    /// length). Empty: `data` is layout bytes as they are.
    trim: Vec<(usize, usize, usize, usize)>,
    masks: Vec<(u32, &'a str)>,
    /// The granted child listings (a tree read), by type name.
    pub lists: Option<Vec<String>>,
    /// LOOKUP: the indexed node's path.
    pub hit: Option<&'a str>,
    /// SEARCH: canonical path of the matched node's parent.
    pub parent: Option<&'a str>,
    /// SEARCH: relevance score of the matched node.
    pub score: Option<f32>,
}

/// A key part's value.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyValue {
    /// Signed or unsigned integer key value.
    Int(i128),
    /// 64-bit floating-point key value.
    Float(f64),
    /// Boolean key value.
    Bool(bool),
    /// Raw fixed-length byte key value.
    Bytes(Vec<u8>),
    /// UTF-8 string, date, timestamp, decimal, or enum key value.
    Str(String),
}

impl<'a> Node<'a> {
    /// Returns the type descriptor ([`Desc`]) used to decode this node's fields.
    pub fn desc(&self) -> &Desc {
        &self.desc
    }

    /// The bytes at a layout offset and length: a fixed string's trimmed bytes, any other
    /// range where the strings before it leave it in `data`.
    fn span(&self, off: usize, len: usize) -> Option<&'a [u8]> {
        if self.trim.is_empty() {
            return self.data.get(off..off.checked_add(len)?);
        }
        if let Some(&(_, _, wo, k)) = self.trim.iter().find(|t| t.0 == off && t.1 == len) {
            return self.data.get(wo..wo.checked_add(k)?);
        }
        let at = self.wire_at(off)?;
        self.data.get(at..at.checked_add(len)?)
    }

    /// The offset in `data` of a layout offset outside the fixed strings.
    fn wire_at(&self, off: usize) -> Option<usize> {
        let mut at = off;
        for &(lo, n, wo, k) in &self.trim {
            let lo_end = lo.checked_add(n)?;
            if lo_end <= off {
                at = (off - lo_end).checked_add(wo)?.checked_add(k)?;
            } else if lo < off {
                return None;
            }
        }
        Some(at)
    }

    fn tails(&self) -> Vec<&'a [u8]> {
        let mut out = vec![];
        let Some(mut p) = self.wire_at(self.desc.fixed) else { return out };
        let d = self.data;
        while p < d.len() {
            // Each tail value: its length as a varint, then its bytes. A varint or a value that
            // runs past the data ends the list there (never an index past it).
            let mut n = 0u64;
            for i in 0..10 {
                let Some(&x) = d.get(p) else { return out };
                p += 1;
                n |= u64::from(x & 0x7F) << (7 * i);
                if x & 0x80 == 0 {
                    break;
                }
            }
            let e = p.saturating_add(usize::try_from(n).unwrap_or(usize::MAX)).min(d.len());
            out.push(&d[p..e]);
            p = e;
        }
        out
    }

    fn present(&self, f: &Field) -> bool {
        match &f.case {
            None => true,
            Some((disc, vals)) => self.desc.fields.iter().find(|x| x.number == *disc).is_some_and(|x| {
                self.span(x.offset, x.length).and_then(|b| std::str::from_utf8(b).ok()).is_some_and(|s| vals.iter().any(|v| v == s.trim_end_matches(' ')))
            }),
        }
    }

    /// An optional field without a value in this node.
    fn absent(&self, f: &Field) -> bool {
        f.presence.is_some_and(|(byte, bit)| self.span(byte, 1).is_none_or(|b| b[0].checked_shr(u32::from(bit)).is_none_or(|v| v & 1 == 0)))
    }

    fn bytes_of(&self, f: &Field) -> Option<&'a [u8]> {
        if f.shown != 1 || !self.present(f) || self.absent(f) {
            return None;
        }
        if f.tail {
            return self.tails().get(f.offset).copied();
        }
        self.span(f.offset, f.length)
    }

    /// A string, text, enum member or reference field (fixed strings without their padding);
    /// a masked field's masked text. `None`: hidden, or not in this node's variant case.
    pub fn str(&self, f: &Field) -> Option<&'a str> {
        if f.shown == 2 {
            return self.masks.iter().find(|(n, _)| *n == f.number).map(|(_, t)| *t);
        }
        let b = self.bytes_of(f)?;
        let s = std::str::from_utf8(b).ok()?;
        Some(if f.tail { s } else { s.trim_end_matches(' ') })
    }

    /// An integer field.
    pub fn int(&self, f: &Field) -> Option<i128> {
        match f.ty {
            Type::Int { signed } => self.bytes_of(f).map(|b| be_int(b, signed)),
            _ => None,
        }
    }

    /// A decimal field: the unscaled value and the scale.
    pub fn decimal(&self, f: &Field) -> Option<(i128, u32)> {
        match f.ty {
            Type::Decimal { scale } => packed(self.bytes_of(f)?).map(|v| (v, scale)),
            _ => None,
        }
    }

    /// A timestamp field: microseconds since 1970-01-01T00:00:00Z.
    pub fn timestamp(&self, f: &Field) -> Option<i64> {
        matches!(f.ty, Type::Timestamp).then(|| self.bytes_of(f).map(|b| be_int(b, true) as i64))?
    }

    /// A date field: days since 1970-01-01.
    pub fn date(&self, f: &Field) -> Option<i64> {
        matches!(f.ty, Type::Date).then(|| self.bytes_of(f).map(|b| be_int(b, true) as i64))?
    }

    /// A field's value as the HTTP API's JSON shows it.
    pub fn json(&self, f: &Field) -> Option<Value> {
        if f.shown == 2 {
            return self.str(f).map(|s| json!(s));
        }
        if f.shown == 1 && self.present(f) && self.absent(f) {
            return Some(Value::Null);
        }
        let b = self.bytes_of(f)?;
        Some(match &f.ty {
            Type::String | Type::Text | Type::Ref => json!(self.str(f)?),
            Type::Bytes(_) => json!(b.iter().map(|x| format!("{x:02x}")).collect::<String>()),
            Type::Int { signed } => int_json(be_int(b, *signed)),
            Type::Decimal { scale } => json!(decimal_text(packed(b)?, *scale)),
            Type::Date => json!(date_text(be_int(b, true) as i64)),
            Type::Timestamp => json!(timestamp_text(be_int(b, true) as i64)),
            Type::Bool => json!(b.first() == Some(&1)),
            Type::Float64 => {
                let x = f64::from_be_bytes(b.try_into().ok()?);
                serde_json::from_str(&format!("{x:?}")).unwrap_or(Value::Null)
            }
            Type::Enum(m) => {
                let s = std::str::from_utf8(b).ok()?.trim_end_matches(' ');
                json!(m.iter().find(|(_, v)| v == s).map(|(n, _)| n.as_str()).unwrap_or(s))
            }
        })
    }

    /// The node's key parts, decoded from its component (`path-keys.md`, format 2).
    pub fn key_parts(&self) -> Result<Vec<KeyValue>> {
        let mut p = 2 + self.desc.bucket;
        let mut out = vec![];
        for (_, t, desc) in &self.desc.key {
            out.push(key_part(self.key, &mut p, t, *desc)?);
        }
        Ok(out)
    }

    /// The ordinal of a twin, as hexadecimal (`~` in paths).
    pub fn ordinal(&self) -> Option<String> {
        if !self.desc.ordinal {
            return None;
        }
        let mut p = 2 + self.desc.bucket;
        for (_, t, desc) in &self.desc.key {
            key_part(self.key, &mut p, t, *desc).ok()?;
        }
        Some(self.key.get(p..self.key.len().saturating_sub(1))?.iter().map(|x| format!("{x:02x}")).collect())
    }

    /// The node's level as a path segment (`key,key~ordinal`, percent-encoded).
    pub fn segment(&self) -> Result<String> {
        let mut parts = vec![];
        for ((_, t, _), v) in self.desc.key.iter().zip(self.key_parts()?) {
            parts.push(pct(&key_text(t, &v)));
        }
        let mut s = parts.join(",");
        if let Some(o) = self.ordinal() {
            s.push('~');
            s.push_str(&o);
        }
        Ok(s)
    }

    fn key_json(&self) -> Result<Value> {
        let mut m = Map::new();
        for ((n, t, _), v) in self.desc.key.iter().zip(self.key_parts()?) {
            m.insert(n.clone(), key_value_json(t, &v));
        }
        if let Some(o) = self.ordinal() {
            m.insert("~".into(), json!(o));
        }
        Ok(Value::Object(m))
    }

    /// The node as the HTTP API's JSON shows it, under `parent` (a path, "" for a root).
    pub fn to_json(&self, parent: &str, defaults: bool) -> Result<Map<String, Value>> {
        let mut fields = Map::new();
        for f in &self.desc.fields {
            if let Some(v) = self.json(f) {
                fields.insert(f.name.clone(), v);
            }
        }
        if defaults {
            for (f, b) in &self.desc.defaults {
                match f.shown {
                    1 => {
                        // An empty default of a shown field: it is optional, and absent.
                        let v = if b.is_empty() {
                            Value::Null
                        } else if f.tail {
                            json!("")
                        } else {
                            let n = Node {
                                desc: self.desc.clone(),
                                depth: 0,
                                key: &[],
                                data: b,
                                trim: vec![],
                                masks: vec![],
                                lists: None,
                                hit: None,
                                parent: None,
                                score: None,
                            };
                            n.json(&Field { offset: 0, ..f.clone() }).unwrap_or(Value::Null)
                        };
                        fields.insert(f.name.clone(), v);
                    }
                    2 => {
                        fields.insert(f.name.clone(), json!(String::from_utf8_lossy(b)));
                    }
                    _ => {}
                }
            }
        }
        let seg = self.segment()?;
        let path = if parent.is_empty() { format!("{}/{seg}", self.desc.aggregate()) } else { format!("{parent}/{}/{seg}", self.desc.type_name()) };
        let mut v = Map::new();
        v.insert("fields".into(), Value::Object(fields));
        v.insert("key".into(), self.key_json()?);
        v.insert("layout".into(), json!(self.desc.layout));
        v.insert("path".into(), json!(path));
        v.insert("type".into(), json!(self.desc.type_name()));
        Ok(v)
    }
}

fn pct(s: &str) -> String {
    let mut o = String::new();
    for c in s.bytes() {
        if c.is_ascii_alphanumeric() || b"-._:".contains(&c) {
            o.push(c as char);
        } else {
            o.push_str(&format!("%{c:02X}"));
        }
    }
    o
}

fn key_value_json(t: &Type, v: &KeyValue) -> Value {
    match (t, v) {
        (Type::Enum(m), KeyValue::Str(s)) => json!(m.iter().find(|(_, x)| x == s).map(|(n, _)| n.clone()).unwrap_or(s.clone())),
        (Type::Decimal { scale }, KeyValue::Int(i)) => json!(decimal_text(*i, *scale)),
        (Type::Date, KeyValue::Int(i)) => json!(date_text(*i as i64)),
        (Type::Timestamp, KeyValue::Int(i)) => json!(timestamp_text(*i as i64)),
        (_, KeyValue::Int(i)) => int_json(*i),
        (_, KeyValue::Float(f)) => serde_json::from_str(&format!("{f:?}")).unwrap_or(Value::Null),
        (_, KeyValue::Bool(b)) => json!(b),
        (_, KeyValue::Bytes(b)) => json!(b.iter().map(|x| format!("{x:02x}")).collect::<String>()),
        (_, KeyValue::Str(s)) => json!(s),
    }
}

fn key_text(t: &Type, v: &KeyValue) -> String {
    match key_value_json(t, v) {
        Value::String(s) => s,
        x => x.to_string(),
    }
}

/// One key part from a component (`path-keys.md`, format 2, "Part encodings").
fn key_part(b: &[u8], p: &mut usize, t: &Type, desc: bool) -> Result<KeyValue> {
    let bad = || Error::Decode("a key part shorter than its encoding".into());
    let byte = |i: usize| -> Result<u8> { b.get(i).map(|x| if desc { !x } else { *x }).ok_or_else(bad) };
    match t {
        Type::Int { .. } | Type::Decimal { .. } | Type::Date | Type::Timestamp => {
            let h = byte(*p)?;
            let n = if h >= 0x80 { (h - 0x80) as usize } else { (0x80 - h) as usize };
            // Spec path-keys.md (format 2, "Part encodings"): signed/unsigned integers up to
            // 128 bits encode in at most 16 bytes.
            if n > 16 {
                return Err(Error::Decode(format!("an integer key part of {n} bytes (at most 16)")));
            }
            let mut m = 0u128;
            for i in 0..n {
                let x = byte(*p + 1 + i)?;
                m = (m << 8) | if h >= 0x80 { x } else { !x } as u128;
            }
            *p += 1 + n;
            let v = if h >= 0x80 {
                i128::try_from(m).map_err(|_| Error::Decode("an integer key part outside i128".into()))?
            } else if m == i128::MIN.unsigned_abs() {
                i128::MIN
            } else {
                -i128::try_from(m).map_err(|_| Error::Decode("an integer key part outside i128".into()))?
            };
            if matches!(t, Type::Date | Type::Timestamp) && i64::try_from(v).is_err() {
                return Err(Error::Decode("a date or timestamp key part outside 64 bits".into()));
            }
            Ok(KeyValue::Int(v))
        }
        Type::Float64 => {
            let mut a = [0u8; 8];
            for (i, x) in a.iter_mut().enumerate() {
                *x = byte(*p + i)?;
            }
            *p += 8;
            let k = u64::from_be_bytes(a);
            Ok(KeyValue::Float(f64::from_bits(if k >> 63 == 1 { k & !(1 << 63) } else { !k })))
        }
        Type::Bool => {
            let x = byte(*p)?;
            *p += 1;
            Ok(KeyValue::Bool(x != 0))
        }
        Type::Bytes(n) => {
            if *n > b.len().saturating_sub(*p) {
                return Err(bad());
            }
            let v = (0..*n).map(|i| byte(*p + i)).collect::<Result<Vec<_>>>()?;
            *p += *n;
            Ok(KeyValue::Bytes(v))
        }
        Type::String | Type::Text | Type::Enum(_) => {
            // Escaped (0x00 as 0x00 0xFF), ended by 0x00 0x01.
            let mut v = vec![];
            loop {
                let x = byte(*p)?;
                if x == 0 {
                    let y = byte(*p + 1)?;
                    *p += 2;
                    if y == 0x01 {
                        break;
                    }
                    v.push(0);
                } else {
                    v.push(x);
                    *p += 1;
                }
            }
            Ok(KeyValue::Str(String::from_utf8(v).map_err(|_| Error::Decode("a key string that is not UTF-8".into()))?))
        }
        Type::Ref => Err(Error::Decode("a reference as a key part".into())),
    }
}

fn node<'a>(r: &mut Rd<'a>, descs: &Descs) -> Result<std::result::Result<Node<'a>, (&'a str, &'a str)>> {
    let id = r.varint()?;
    if id == 0 {
        return Ok(Err((r.str()?, r.str()?)));
    }
    let desc = descs.get(&id).cloned().ok_or_else(|| Error::Decode(format!("descriptor {id} not held (protocol error P10)")))?;
    let depth = usize::try_from(r.varint()?).map_err(|_| Error::Decode("a node depth that overflows".into()))?;
    let key = r.lp()?;
    let data = r.lp()?;
    let trim = trimmed(&desc, data)?;
    let nf = r.u8()?;
    let lists = if nf & 1 != 0 {
        let n = r.varint()?;
        Some((0..n).map(|_| r.u16().map(|c| desc.children.get(&c).cloned().unwrap_or_default())).collect::<Result<Vec<_>>>()?)
    } else {
        None
    };
    let mut masks = vec![];
    if nf & 2 != 0 {
        for _ in 0..r.varint()? {
            masks.push((r.varint()? as u32, r.str()?));
        }
    }
    let parent = if nf & 4 != 0 { Some(r.str()?) } else { None };
    let score = if nf & 8 != 0 { Some(f32::from_bits(r.u32()?)) } else { None };
    let hit = if nf & 16 != 0 { Some(r.str()?) } else { None };
    Ok(Ok(Node { desc, depth, key, data, trim, masks, lists, hit, parent, score }))
}

/// Where a value's trimmed fixed strings are (spec section 6.3): for each, its layout offset
/// and n, and the offset and length of its bytes in the value.
fn trimmed(desc: &Desc, data: &[u8]) -> Result<Vec<(usize, usize, usize, usize)>> {
    let bad = |m: &str| Error::Decode(format!("{m} (protocol error P13)"));
    let mut out = Vec::with_capacity(desc.strs.len());
    let (mut p, mut end) = (0usize, 0usize);
    for &(off, n) in &desc.strs {
        // The descriptor's fixed strings are in offset order and do not overlap (spec section
        // 6.3); one that starts before the previous one ends cannot be restored.
        if off < end || off.checked_add(n).is_none() {
            return Err(bad("fixed strings that overlap"));
        }
        p = p.checked_add(off - end).ok_or_else(|| bad("a fixed string offset that overflows"))?;
        let mut k = 0u64;
        let mut i = 0;
        loop {
            let x = *data.get(p).ok_or_else(|| bad("a value that ends before a fixed string"))?;
            p += 1;
            k |= u64::from(x & 0x7F) << (7 * i);
            i += 1;
            if x & 0x80 == 0 {
                break;
            }
            if i == 10 {
                return Err(bad("a varint longer than 10 bytes"));
            }
        }
        let k = usize::try_from(k).map_err(|_| bad("a trimmed length above the field's"))?;
        if k > n {
            return Err(bad("a trimmed length above the field's"));
        }
        let next_p = p.checked_add(k).ok_or_else(|| bad("a value that ends inside a fixed string"))?;
        if next_p > data.len() {
            return Err(bad("a value that ends inside a fixed string"));
        }
        out.push((off, n, p, k));
        p = next_p;
        end = off + n;
    }
    if p.checked_add(desc.fixed.saturating_sub(end)).is_none_or(|need| data.len() < need) {
        return Err(bad("a value that ends inside the fixed area"));
    }
    Ok(out)
}

// ---- results ----

/// A ROWS frame's head: where its nodes start, flags, version, next, base, async state, tokens.
type Head = (usize, u8, Option<u64>, Option<String>, Option<String>, Option<(u64, bool)>, Option<u64>, BTreeMap<String, String>);

/// A read's answer: its frames as received, nodes read from them on demand.
pub struct Rows {
    frames: Vec<(Vec<u8>, Descs)>,
    /// Store version at which this result was read, if reported by the server.
    pub version: Option<u64>,
    /// A listing page's `after` for the next page.
    pub next: Option<String>,
    /// The path of the depth-0 nodes' parent.
    pub base: String,
    /// Asynchronous index progress `(applied_through, caught_up)`, if reported.
    pub applied_through: Option<(u64, bool)>,
    /// Estimated token count for search results when requested.
    pub tokens: Option<u64>,
    /// The listings a tree read's `each` cut, by canonical path, with the `next` that continues
    /// each (spec native-protocol.md section 6, "cuts"); empty: nothing was cut.
    pub cuts: BTreeMap<String, String>,
}

/// An item of a LOOKUP answer.
pub enum Entry<'a> {
    /// Decoded root node visible under the caller's profile.
    Node(Node<'a>),
    /// A record whose root the caller's profile does not show: its path and the indexed
    /// node's.
    Paths(&'a str, &'a str),
}

impl Rows {
    fn head(b: &[u8]) -> Result<Head> {
        let mut r = Rd::new(b);
        let f = r.u8()?;
        let v = if f & 1 != 0 { Some(r.u64()?) } else { None };
        let n = if f & 2 != 0 { Some(r.str()?.to_string()) } else { None };
        let base = if f & 4 != 0 { Some(r.str()?.to_string()) } else { None };
        let a = if f & 8 != 0 { Some((r.u64()?, r.u8()? == 1)) } else { None };
        let t = if f & 16 != 0 { Some(r.u64()?) } else { None };
        let mut cuts = BTreeMap::new();
        if f & 32 != 0 {
            for _ in 0..r.varint()? {
                let listing = r.str()?.to_string();
                cuts.insert(listing, r.str()?.to_string());
            }
        }
        Ok((r.p, f, v, n, base, a, t, cuts))
    }

    /// Every entry (node, or LOOKUP's path-only entry) in order.
    pub fn entries(&self) -> impl Iterator<Item = Result<Entry<'_>>> + '_ {
        self.frames.iter().flat_map(|(b, descs)| {
            let mut out = vec![];
            match Rows::head(b) {
                Err(e) => out.push(Err(e)),
                Ok((at, ..)) => {
                    let mut r = Rd::new(b);
                    r.p = at;
                    while !r.done() {
                        match node(&mut r, descs) {
                            Ok(Ok(n)) => out.push(Ok(Entry::Node(n))),
                            Ok(Err((a, h))) => out.push(Ok(Entry::Paths(a, h))),
                            Err(e) => {
                                out.push(Err(e));
                                break;
                            }
                        }
                    }
                }
            }
            out
        })
    }

    /// The nodes, in order (pre-order for a tree).
    pub fn nodes(&self) -> impl Iterator<Item = Result<Node<'_>>> + '_ {
        self.entries().filter_map(|e| match e {
            Ok(Entry::Node(n)) => Some(Ok(n)),
            Ok(Entry::Paths(..)) => None,
            Err(e) => Some(Err(e)),
        })
    }

    /// The answer as the HTTP API's JSON for a GET of a node (`listing` false) or a listing.
    /// `to_json(false)` of a listing's answer is [`Error::Config`].
    pub fn to_json(&self, listing: bool) -> Result<Value> {
        let mut paths: Vec<String> = vec![];
        let mut stack: Vec<(Map<String, Value>, String)> = vec![];
        let mut tops: Vec<Map<String, Value>> = vec![];
        let attach = |stack: &mut Vec<(Map<String, Value>, String)>, tops: &mut Vec<Map<String, Value>>| {
            let (done, tn) = stack.pop().unwrap();
            match stack.last_mut() {
                Some(p) => {
                    p.0.entry("children")
                        .or_insert_with(|| json!({}))
                        .as_object_mut()
                        .unwrap()
                        .entry(tn)
                        .or_insert_with(|| json!([]))
                        .as_array_mut()
                        .unwrap()
                        .push(Value::Object(done))
                }
                None => tops.push(done),
            }
        };
        for n in self.nodes() {
            let n = n?;
            // A node's parent is the nearest earlier node with depth one less (spec
            // native-protocol.md section 6): a deeper jump has no parent, a malformed body.
            if n.depth > paths.len() {
                return Err(Error::Decode(format!("a node at depth {} without a parent at depth {} (protocol error P01)", n.depth, n.depth - 1)));
            }
            let parent = if n.depth == 0 { n.parent.map(String::from).unwrap_or_else(|| self.base.clone()) } else { paths[n.depth - 1].clone() };
            let mut v = n.to_json(&parent, true)?;
            paths.truncate(n.depth);
            paths.push(v["path"].as_str().unwrap_or("").to_string());
            while stack.len() > n.depth {
                attach(&mut stack, &mut tops);
            }
            if let Some(l) = n.lists.as_ref().filter(|l| !l.is_empty()) {
                v.insert("children".into(), Value::Object(l.iter().map(|t| (t.clone(), json!([]))).collect()));
            }
            stack.push((v, n.desc().type_name().to_string()));
        }
        while !stack.is_empty() {
            attach(&mut stack, &mut tops);
        }
        let version = self.version.map(|v| int_json(v as i128));
        if listing {
            return Ok(json!({"next": self.next, "nodes": tops, "version": version}));
        }
        // A node read answers with one node and no next page (OliviaDB/oliviadb#952).
        let one = if tops.len() == 1 && self.next.is_none() { tops.pop() } else { None };
        let mut v = one.ok_or_else(|| Error::Config("this answer is a listing, not one node: pass true to to_json".into()))?;
        v.insert("version".into(), version.unwrap_or(Value::Null));
        // The HTTP form: "next": {"<listing path>": "<next>"}, one member per cut listing.
        if !self.cuts.is_empty() {
            v.insert("next".into(), json!(self.cuts));
        }
        Ok(Value::Object(v))
    }
}

// ---- TLS ----

/// TLS settings of [`Native::connect_tls`].
#[cfg(feature = "tls")]
#[derive(Debug, Clone, Default)]
pub struct TlsOptions {
    /// Trust the certificates of this PEM file instead of the platform's roots.
    pub ca_file: Option<std::path::PathBuf>,
    /// The name to verify in the server's certificate, when it is not the host connected to.
    pub server_name: Option<String>,
}

#[cfg(feature = "tls")]
mod tls {
    use super::{Error, Result, TlsOptions};
    use rustls::pki_types::{CertificateDer, ServerName};
    use rustls::{ClientConfig, ClientConnection, RootCertStore};
    use std::io::{self, Read, Write};
    use std::net::TcpStream;
    use std::sync::{Arc, Mutex};

    const ALPN: &[u8] = b"oliviadb/1";

    fn roots(tls: &TlsOptions) -> Result<RootCertStore> {
        let mut store = RootCertStore::empty();
        match &tls.ca_file {
            Some(p) => {
                let pem = std::fs::read(p).map_err(|e| Error::Config(format!("{}: {e}", p.display())))?;
                let certs: Vec<CertificateDer<'static>> = rustls_pki_types::pem::PemObject::pem_slice_iter(&pem)
                    .collect::<std::result::Result<_, _>>()
                    .map_err(|e| Error::Config(format!("{}: {e:?}", p.display())))?;
                if certs.is_empty() {
                    return Err(Error::Config(format!("{}: no certificate", p.display())));
                }
                for c in certs {
                    store.add(c).map_err(|e| Error::Config(format!("{}: {e}", p.display())))?;
                }
            }
            None => {
                let found = rustls_native_certs::load_native_certs();
                for c in found.certs {
                    // A platform root rustls cannot parse is skipped, as the platform's own
                    // verifier would not use it either.
                    let _ = store.add(c);
                }
                if store.is_empty() {
                    return Err(Error::Config(format!("no platform root certificates: {:?}", found.errors)));
                }
            }
        }
        Ok(store)
    }

    /// The client configuration and the server name to verify for `addr` (ALPN `oliviadb/1`).
    pub(super) fn client_config(addr: &str, tls: &TlsOptions) -> Result<(Arc<ClientConfig>, ServerName<'static>)> {
        let host = match &tls.server_name {
            Some(n) => n.clone(),
            None => {
                let h = addr.rsplit_once(':').map_or(addr, |(h, _)| h);
                h.trim_start_matches('[').trim_end_matches(']').to_string()
            }
        };
        let name = ServerName::try_from(host.clone()).map_err(|e| Error::Config(format!("server name {host}: {e}")))?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut cfg = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| Error::Config(e.to_string()))?
            .with_root_certificates(roots(tls)?)
            .with_no_client_auth();
        cfg.alpn_protocols = vec![ALPN.to_vec()];
        Ok((Arc::new(cfg), name))
    }

    /// A failed TLS handshake: an untrusted certificate says what to pass.
    pub(super) fn handshake_error(addr: &str, e: io::Error) -> Error {
        let untrusted = matches!(e.get_ref().and_then(|i| i.downcast_ref::<rustls::Error>()), Some(rustls::Error::InvalidCertificate(_)));
        let mut cause = crate::Cause::io_in(format!("{addr}: TLS handshake"), e);
        if untrusted {
            cause.append(" (the server's certificate is not trusted: pass ca_file)");
        }
        Error::Connect(cause)
    }

    /// The ALPN protocol the server selected must be ours.
    pub(super) fn check_alpn(addr: &str, got: Option<&[u8]>) -> Result<()> {
        if got != Some(ALPN) {
            return Err(Error::connect(format!("{addr}: the server selected ALPN {:?}, not oliviadb/1", got.map(String::from_utf8_lossy))));
        }
        Ok(())
    }

    /// The TLS connection, its handshake done; reads and writes from two threads share the
    /// rustls state under a lock and use two handles of the socket.
    pub(super) fn connect(addr: &str, tls: &TlsOptions, timeout: std::time::Duration) -> Result<(TlsRead, TlsWrite, TcpStream)> {
        let (cfg, name) = client_config(addr, tls)?;
        let mut conn = ClientConnection::new(cfg, name).map_err(|e| Error::connect(e.to_string()))?;
        let mut sock = super::connect_socket(addr, timeout)?;
        let _ = sock.set_nodelay(true);
        // The TLS handshake waits at most `timeout` for each read and write; the caller clears
        // the limits once the native handshake is done.
        let _ = sock.set_read_timeout(Some(timeout));
        let _ = sock.set_write_timeout(Some(timeout));
        while conn.is_handshaking() {
            conn.complete_io(&mut sock).map_err(|e| handshake_error(addr, e))?;
        }
        check_alpn(addr, conn.alpn_protocol())?;
        let rd = sock.try_clone().map_err(Error::connect)?;
        let conn = Arc::new(Mutex::new(conn));
        let down = sock.try_clone().map_err(Error::connect)?;
        Ok((
            TlsRead { sock: rd, wsock: sock.try_clone().map_err(Error::connect)?, conn: conn.clone(), raw: Vec::new(), taken: 0 },
            TlsWrite { sock, conn },
            down,
        ))
    }

    pub(super) struct TlsRead {
        sock: TcpStream,
        wsock: TcpStream,
        conn: Arc<Mutex<ClientConnection>>,
        /// Bytes read from the socket that rustls has not taken yet: rustls refuses more TLS
        /// input while its received-plaintext buffer (16 KiB) is full, so they wait here until
        /// the plaintext has been read.
        raw: Vec<u8>,
        taken: usize,
    }

    pub(super) struct TlsWrite {
        sock: TcpStream,
        conn: Arc<Mutex<ClientConnection>>,
    }

    fn other(e: impl std::fmt::Display) -> io::Error {
        io::Error::other(e.to_string())
    }

    impl Read for TlsRead {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            loop {
                {
                    let mut c = self.conn.lock().map_err(other)?;
                    match c.reader().read(buf) {
                        Ok(n) => return Ok(n),
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                        Err(e) => return Err(e),
                    }
                    // No plaintext is waiting: give rustls what is left of the last socket read,
                    // as much as it takes, and go back to the plaintext (refs
                    // OliviaDB/oliviadb#304: feeding the whole read at once overflowed the
                    // buffer when the records in it held more than 16 KiB of plaintext).
                    if self.taken < self.raw.len() {
                        let mut rest = &self.raw[self.taken..];
                        let before = rest.len();
                        c.read_tls(&mut rest)?;
                        let used = before - rest.len();
                        self.taken += used;
                        if used == 0 {
                            // The peer's close_notify: nothing more is taken.
                            return Ok(0);
                        }
                        c.process_new_packets().map_err(other)?;
                        while c.wants_write() {
                            c.write_tls(&mut self.wsock)?;
                        }
                        continue;
                    }
                }
                // Wait for bytes without holding the lock, so that writers go on.
                self.raw.resize(16 * 1024, 0);
                self.taken = 0;
                let n = self.sock.read(&mut self.raw)?;
                self.raw.truncate(n);
                if n == 0 {
                    return Ok(0);
                }
            }
        }
    }

    impl Write for TlsWrite {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut c = self.conn.lock().map_err(other)?;
            let n = c.writer().write(buf)?;
            while c.wants_write() {
                c.write_tls(&mut self.sock)?;
            }
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            let mut c = self.conn.lock().map_err(other)?;
            c.writer().flush()?;
            while c.wants_write() {
                c.write_tls(&mut self.sock)?;
            }
            self.sock.flush()
        }
    }
}

// ---- the connection ----

/// A writer layout's fields as a descriptor gives them: (number, name, type text).
pub type LayoutFields = Arc<Vec<(u32, String, String)>>;

/// How often an idle connection is kept open with a PING by default: the server closes a
/// connection with no frame in either direction for `idle_timeout` (default 300 s; spec
/// `native-protocol.md` section 3, "Clients send PING to keep a quiet connection open").
pub const KEEPALIVE: Duration = Duration::from_secs(60);

struct Inner {
    /// `host:port` of the server (the path of a Unix socket), for the text of errors.
    at: String,
    /// The fields of every writer layout a descriptor of this connection described, by layout
    /// id (typed code reads a node of an older layout by them; never dropped, a few hundred
    /// bytes per layout).
    layouts: Mutex<HashMap<String, LayoutFields>>,
    out: Mutex<Box<dyn Write + Send>>,
    streams: Mutex<Streams>,
    next: AtomicU32,
    /// Shuts the socket down in both directions: the reader then ends.
    shutdown: Box<dyn Fn() + Send + Sync>,
    /// The keep-alive interval in milliseconds, 0 for none.
    keepalive_ms: AtomicU64,
    /// The largest frame the server accepts (`max_frame` of READY): a bigger request is refused
    /// here with 413, before it is sent, and the connection stays usable (spec
    /// `native-protocol.md` section 2).
    max_frame: u32,
    /// The requests in flight the server accepts on a connection (`max_streams` of READY); one
    /// more would be answered 429, so a request waits here for a free slot instead.
    max_streams: usize,
    /// Whether the server sends STARTED first on a change stream (READY repeated `change_started=1`).
    change_started: bool,
    /// Whether the server has transaction handles (`txn.id` among READY's features).
    ready: Ready,
    /// Whether the server does credit for change streams ([`CREDIT_FEATURE`]).
    credit: bool,
    /// Signalled when a stream ends or the connection does.
    slots: Condvar,
    /// The source of the token this connection was opened with, and that token.
    token: std::sync::OnceLock<(TokenSource, String)>,
}

impl Inner {
    /// Ends a stream and wakes a request that waits for a slot.
    fn release(&self, s: u32) {
        self.streams.lock().unwrap_or_else(std::sync::PoisonError::into_inner).open.remove(&s);
        self.slots.notify_one();
    }
}

/// The mutex, waiting until `until` (`None`: without limit); `None` when it was still held then.
fn lock_until<T>(m: &std::sync::Mutex<T>, until: Option<Instant>) -> Option<std::sync::MutexGuard<'_, T>> {
    let Some(until) = until else {
        return Some(m.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    };
    loop {
        match m.try_lock() {
            Ok(g) => return Some(g),
            Err(std::sync::TryLockError::Poisoned(p)) => return Some(p.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) if Instant::now() < until => std::thread::sleep(Duration::from_millis(1)),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        }
    }
}

/// A request whose time was up before it could be sent: nothing was applied.
fn not_sent_in_time(at: &str, why: &str) -> Error {
    Error::connect(format!("{at}: timed out before the request was sent: {why}"))
}

/// Writes one frame. Any error, whatever its kind and however many bytes went out (none
/// included), ends the connection: part of the frame may have reached the peer, and on a stream
/// socket whose write timed out the peer's state is unknown, so the next frame could follow a
/// partial one. The connection is marked closed here, not left to the reader thread to notice the
/// shutdown (on Windows it may not, soon), and every request in flight is told
/// (OliviaDB/oliviadb-rust#4).
fn write_or_end(out: &mut (dyn Write + Send), frame: &[u8], inner: &Inner, s: u32) -> io::Result<()> {
    let r = out.write_all(frame);
    if let Err(e) = &r {
        let mut st = inner.streams.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        st.open.remove(&s);
        let why = st.closed.get_or_insert_with(|| format!("a write failed: {e}")).clone();
        for (_, tx) in st.open.drain() {
            let _ = tx.send(Received::Closed(why.clone()));
        }
        drop(st);
        inner.slots.notify_all();
        (inner.shutdown)();
    }
    r
}

/// The streams in flight, and why the connection ended once it has: a request sent after
/// that fails at once instead of waiting for an answer no reader will deliver.
#[derive(Default)]
struct Streams {
    open: HashMap<u32, Tx>,
    closed: Option<String>,
}

enum Received {
    Frame(u8, u8, Vec<u8>, Descs),
    Closed(String),
    /// A change stream's queue reached its bound (the number of frames): the stream was
    /// cancelled; what was queued before is still delivered.
    Overflow(usize),
}

/// How long a request that the server answered 503 `busy` (no worker free; `retryable`, the
/// request was not carried out) is sent again, with a growing pause of 50 ms up to 1 s
/// (spec `server-limits.md` section 8). See [`Native::busy_retry`].
pub const BUSY_RETRY: Duration = Duration::from_secs(10);

/// A time drawn from the upper half of `pause`, so that the callers a busy server refused together
/// do not come back together.
fn jittered(pause: Duration) -> Duration {
    let mut r = [0u8; 2];
    // Without a random source the whole pause is taken.
    if getrandom::fill(&mut r).is_err() {
        return pause;
    }
    pause / 2 + (pause / 2).mul_f64(f64::from(u16::from_le_bytes(r)) / f64::from(u16::MAX))
}

fn is_busy(e: &Error) -> bool {
    matches!(e, Error::Api(p) if p.status == 503 && p.retryable && (p.kind == "busy" || p.kind.ends_with("/busy")))
}

/// How many change frames a change stream of a server without credit (older than 0.6) keeps
/// for a reader that has not read them yet ([`Native::changes`]; [`Native::changes_buffered`]
/// sets another). Such a server pushes what it finds, so the queue is bounded and a reader
/// that stays behind gets an error (OliviaDB/oliviadb#310).
pub const DEFAULT_CHANGE_BUFFER: usize = 65_536;

/// The most change records a stream holds that the reader has not taken (spec `sdk-dsl.md` 8):
/// the credit it grants the server ([`Native::changes`]; [`Native::changes_buffered`] sets
/// another).
pub const DEFAULT_CHANGE_CREDIT: usize = 256;

/// The feature a server lists when it does credit (spec `sdk-dsl.md` 8, "A server without credit").
const CREDIT_FEATURE: &str = "watch.start-ack";

/// The credit of one change stream: `CREDIT` is sent once half of the window has been taken.
struct Grant {
    window: usize,
    taken: usize,
}

impl Grant {
    /// The credit to grant after one more record was taken, when it is time.
    fn took(&mut self) -> Option<usize> {
        self.taken += 1;
        (self.taken >= (self.window / 2).max(1)).then(|| std::mem::take(&mut self.taken))
    }
}

fn credit_frame(stream: u32, n: usize) -> Vec<u8> {
    let mut b = vec![];
    put_varint(&mut b, n as u64);
    frame(op::CREDIT, stream, &b)
}

/// The error of a change stream whose reader fell `cap` frames behind. The stream was
/// cancelled on the server; open it again from the position of the last change read.
fn overflow_error(cap: usize) -> Error {
    Error::Api(Problem {
        kind: "https://olivia-db.com/problems/change-buffer-full".into(),
        title: "change buffer full".into(),
        status: 503,
        detail: format!("change buffer full ({cap} frames not yet read): the stream was cancelled; open it again from the position of the last change read"),
        ..Problem::default()
    })
}

/// The sending side of a stream's queue, with the bound of a change stream (frames queued and
/// not yet read, against a limit) when it has one.
#[derive(Clone)]
struct Tx {
    tx: Sender<Received>,
    bound: Option<(Arc<AtomicUsize>, usize)>,
}

impl Tx {
    /// Queues `r`; the receiver counts it off when it reads it.
    fn send(&self, r: Received) -> std::result::Result<(), std::sync::mpsc::SendError<Received>> {
        if let Some((n, _)) = &self.bound {
            n.fetch_add(1, Ordering::AcqRel);
        }
        self.tx.send(r)
    }

    /// Whether the queue holds as many frames as its bound allows.
    fn is_full(&self) -> bool {
        self.bound.as_ref().is_some_and(|(n, cap)| n.load(Ordering::Acquire) >= *cap)
    }
}

/// What the handles of a connection share: when the last one goes, the socket is shut down
/// (the reader and the keep-alive thread end with it).
struct Handle {
    inner: Arc<Inner>,
    /// Dropping it wakes the keep-alive thread, which then ends; a send wakes it to read a new
    /// interval.
    wake: Mutex<Sender<()>>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        (self.inner.shutdown)();
    }
}

#[cfg(feature = "async")]
mod anative;
#[cfg(feature = "async")]
pub use anative::{AsyncChanges, AsyncNative};

/// What a connection authenticates with.
enum Credential {
    Fixed(String, String),
    Source(TokenSource),
}

impl Credential {
    fn connect(&self, connect: impl Fn(&str, &str) -> Result<Native>) -> Result<Native> {
        match self {
            Credential::Fixed(scheme, credential) => connect(scheme, credential),
            Credential::Source(source) => Native::with_token(source, connect),
        }
    }
}

/// A native-protocol connection.
///
/// **Concurrency.** `Native` is `Send + Sync` and cheap to clone; clones are handles of the
/// same connection. Requests from any number of threads share it: each request gets its own
/// stream, its answer arrives on that stream (answers of different requests never cross),
/// and the requests run on the server at the same time. Share one per process (or per
/// server you talk to); do not open one per request and do not put it in a pool. One
/// connection carries up to the server's `max_streams` requests in flight (default 1024; one
/// more is answered 429). Small reads of one connection are served one after another on the
/// server's task for it, so a process with many threads that issue small reads in a tight
/// loop can open a few connections and spread its threads over them.
///
/// **Lifecycle.** The connection stays open while a handle (or a [`Changes`] stream) exists;
/// it is kept open through quiet periods with a PING every [`KEEPALIVE`]
/// ([`Native::set_keepalive`]). [`Native::close`] or dropping the last handle shuts the
/// socket down. A connection that ended (server restart, failover, network) is not
/// reconnected by [`Native::connect_tcp`] and the other `connect_*`: a request on it fails with
/// [`Error::Connect`] (it was not sent, so sending it again is safe) naming why, and
/// [`Native::is_closed`] says so. [`Native::reconnecting`] makes a connection that connects
/// again by itself, to the next node after a failover, sends a read again and never a write that
/// was sent and got no answer ([`Error::Io`], outcome unknown: read before you write again). A
/// request waits [`TIMEOUT`] for its answer ([`Native::set_timeout`]).
#[derive(Clone)]
pub struct Native {
    c: Arc<Cell>,
}

/// What the clones of a [`Native`] share: the current connection (replaced by a new one when
/// the connection was made with a connector and ended), the timeout, and whether the caller
/// closed it.
struct Cell {
    cur: RwLock<Arc<Handle>>,
    connector: Option<Connector>,
    timeout_ms: AtomicU64,
    keepalive_ms: AtomicU64,
    busy_ms: AtomicU64,
    closed_by_client: AtomicBool,
    /// Tracing hooks ([`Native::observe`]).
    observe: RwLock<Observe>,
    /// One reconnect at a time, and the failures of the last ones (back-off). Held while the
    /// connector runs; `cur` is not, so callers that do not need a new connection never wait
    /// for it.
    reconnect: std::sync::Mutex<Reconnect>,
    /// How long a request of a reconnecting connection is tried again.
    retry: Retry,
    /// The connector's next node and how many it has: moved on when a request fails.
    good: Option<(Arc<std::sync::atomic::AtomicUsize>, usize)>,
}

/// How long a reconnecting connection tries a request again: at least `retry_for` (default 15 s)
/// and `retries` (default 3) rounds of the nodes, pausing up to 1 s.
#[derive(Debug, Clone, Copy)]
pub struct Retry {
    /// Minimum wall-clock window to keep retrying across failovers (default 15 s).
    pub retry_for: Duration,
    /// Minimum number of full rounds across configured nodes before giving up (default 3).
    pub retries: u32,
}

impl Default for Retry {
    fn default() -> Retry {
        Retry { retry_for: Duration::from_secs(15), retries: 3 }
    }
}

impl Retry {
    pub(crate) fn spent(&self, attempt: usize, nodes: usize, start: Instant) -> bool {
        attempt > self.retries as usize * nodes && start.elapsed() >= self.retry_for
    }
}

/// The pause before try `attempt` + 1: 50 ms, doubling, at most 1 s.
pub(crate) fn retry_pause(attempt: usize) -> Duration {
    Duration::from_millis(50u64 << (attempt - 1).min(5)).min(Duration::from_secs(1))
}

/// Whether a request that failed with `e` is tried again: it was not sent, or it changes nothing
/// or goes under its key, or the server said it was not done.
pub(crate) fn tried_again(e: &Error, mutating: bool, keyed: bool) -> bool {
    match e {
        Error::Connect(c) => !c.final_failure(),
        Error::Io(_) => !mutating || keyed,
        Error::Api(p) => (p.status == 503 && p.retryable && !is_busy(e)) || (keyed && (p.status == 504 || p.short_kind() == "outcome-unknown")),
        _ => false,
    }
}

/// The error when the retries of a request run out: a read that got no answer changed nothing, so
/// it is unavailable and may be asked again (OliviaDB/oliviadb#969); a write whose first copy got
/// 504 `outcome-unknown` or no answer stays unknown with the last refusal in its text
/// (OliviaDB/oliviadb#659, #1230).
pub(crate) fn given_up(last: Error, mutating: bool, unknown: Option<String>) -> Error {
    let cause = |x: &Error| match x {
        Error::Io(c) | Error::Connect(c) => c.to_string(),
        Error::Closed => "the client was closed".to_string(),
        Error::Token(e) => format!("the token function failed: {e}"),
        o => o.to_string(),
    };
    match unknown {
        Some(first) => {
            if last.outcome_unknown() {
                return last;
            }
            let second = cause(&last);
            if first == second {
                last
            } else {
                Error::io(format!("{first}, then {second}"))
            }
        }
        None => match &last {
            Error::Io(c) if !mutating => {
                let p = serde_json::json!({"type": "https://olivia-db.com/problems/unavailable", "title": "unavailable", "status": 503,
                    "detail": format!("no answer ({c})"), "retryable": true});
                Error::Api(Problem::from_response(503, &p.to_string()))
            }
            _ => last,
        },
    }
}

#[derive(Default)]
struct Reconnect {
    /// Consecutive failed connects; 0 after a success.
    failures: u32,
}

/// The wait before a connect that follows `failures` failed ones: 50 ms, doubling, at most 2 s.
fn reconnect_backoff(failures: u32) -> Duration {
    if failures == 0 {
        return Duration::ZERO;
    }
    Duration::from_millis(50u64.saturating_mul(1u64 << (failures - 1).min(6))).min(Duration::from_secs(1))
}

#[derive(Default, Clone)]
struct Observe {
    traceparent: Option<Traceparent>,
    on_request: Option<RequestHook>,
    on_reconnect: Option<ReconnectHook>,
}

type Connector = Box<dyn Fn() -> Result<Native> + Send + Sync>;

/// The default time a connection and its handshake may take ([`Native::connect_tcp_timeout`]):
/// as long as a request waits for its answer.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// A socket whose write limit can be set between chunks.
pub(crate) trait WriteLimit {
    fn set_limit(&self, d: Option<Duration>);
}

impl WriteLimit for std::net::TcpStream {
    fn set_limit(&self, d: Option<Duration>) {
        let _ = self.set_write_timeout(d);
    }
}

/// The largest piece one socket write is given. A blocking send of a large buffer may not honour
/// `SO_SNDTIMEO` (Windows accepts it into auto-tuned buffers, and applies the limit per call), so
/// the deadline is checked, and the socket's limit reset to what is left of it, between pieces
/// (OliviaDB/oliviadb-rust#4).
const WRITE_CHUNK: usize = 16 * 1024;

/// Writes with one deadline for each `write_all`/`flush` call, not one limit per socket call: the
/// data goes in pieces of at most [`WRITE_CHUNK`], and when the deadline has passed the write
/// fails with `TimedOut`. The caller ends the connection on any write error, as before (a partly
/// written frame ends it).
pub(crate) struct DeadlineWriter<W, L> {
    inner: W,
    limit: L,
    timeout: Duration,
}

impl<W: Write, L: WriteLimit> DeadlineWriter<W, L> {
    pub(crate) fn new(inner: W, limit: L, timeout: Duration) -> Self {
        DeadlineWriter { inner, limit, timeout }
    }

    fn left(&self, deadline: Instant) -> io::Result<Duration> {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "the write timed out"));
        }
        Ok(left.max(Duration::from_millis(1)))
    }
}

impl<W: Write, L: WriteLimit> Write for DeadlineWriter<W, L> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let deadline = Instant::now() + self.timeout;
        self.limit.set_limit(Some(self.left(deadline)?));
        self.inner.write(&buf[..buf.len().min(WRITE_CHUNK)])
    }

    fn write_all(&mut self, mut buf: &[u8]) -> io::Result<()> {
        let deadline = Instant::now() + self.timeout;
        while !buf.is_empty() {
            self.limit.set_limit(Some(self.left(deadline)?));
            match self.inner.write(&buf[..buf.len().min(WRITE_CHUNK)]) {
                Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "failed to write the whole buffer")),
                Ok(n) => buf = &buf[n..],
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        let deadline = Instant::now() + self.timeout;
        self.limit.set_limit(Some(self.left(deadline)?));
        self.inner.flush()
    }
}

/// Ends the connection when the handshake has not finished in time: shuts the socket down from
/// another thread, which unblocks a read or write that ignores its socket limit. Dropping it
/// (the handshake is over) stands it down.
struct Watchdog(#[allow(dead_code)] std::sync::mpsc::Sender<()>);

impl Watchdog {
    fn start(sock: std::net::TcpStream, timeout: Duration) -> Watchdog {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            if rx.recv_timeout(timeout) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                let _ = sock.shutdown(std::net::Shutdown::Both);
            }
        });
        Watchdog(tx)
    }
}

/// Connect to `addr` (`host:port`), trying each address it resolves to, each for at most
/// `timeout`.
fn connect_socket(addr: &str, timeout: Duration) -> Result<std::net::TcpStream> {
    use std::net::ToSocketAddrs;
    let addrs = addr.to_socket_addrs().map_err(|e| Error::Connect(Cause::io_in(addr, e)))?;
    let mut last = Cause::from(format!("{addr}: no address"));
    for a in addrs {
        match std::net::TcpStream::connect_timeout(&a, timeout) {
            Ok(s) => return Ok(s),
            Err(e) => last = Cause::io_in(addr, e),
        }
    }
    Err(Error::Connect(last))
}

/// The route bytes' names (spec `native-protocol.md` section 4), for [`RequestEvent::method`].
fn route_name(route: u8) -> String {
    match route {
        0x01 => "GET",
        0x02 => "LOOKUP",
        0x03 => "SEARCH",
        0x04 => "TXN",
        0x05 => "WRITE",
        0x08 => "PROPOSAL",
        0x0A => "LAYOUT_GET",
        0x09 => "VECTOR_SEARCH",
        0x12 => "BATCH_GET",
        0x15 => "FIND",
        0x16 => "CATALOG",
        r => return format!("{r:#04x}"),
    }
    .to_string()
}

/// The default time a request waits for its answer ([`Native::set_timeout`]).
pub const TIMEOUT: Duration = Duration::from_secs(30);

impl std::fmt::Debug for Native {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Native")
            .field("closed", &self.handle().inner.streams.lock().unwrap_or_else(std::sync::PoisonError::into_inner).closed)
            .finish_non_exhaustive()
    }
}

impl Native {
    fn from_handle(h: Arc<Handle>) -> Native {
        Native {
            c: Arc::new(Cell {
                cur: RwLock::new(h),
                connector: None,
                timeout_ms: AtomicU64::new(TIMEOUT.as_millis() as u64),
                keepalive_ms: AtomicU64::new(KEEPALIVE.as_millis() as u64),
                busy_ms: AtomicU64::new(BUSY_RETRY.as_millis() as u64),
                closed_by_client: AtomicBool::new(false),
                observe: RwLock::new(Observe::default()),
                reconnect: Default::default(),
                retry: Retry::default(),
                good: None,
            }),
        }
    }

    /// The connection requests go through now.
    fn handle(&self) -> Arc<Handle> {
        self.c.cur.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    fn inner_closed(h: &Handle) -> bool {
        h.inner.streams.lock().unwrap_or_else(std::sync::PoisonError::into_inner).closed.is_some()
    }

    /// [`Native::connect_tcp`] with the access token a [`TokenSource`] gives. The function is
    /// asked for this connection; a refused handshake asks once more. When the token ends the
    /// server answers 401 and closes the connection: [`Native::reconnecting_tcp_token`] moves to a
    /// new one instead.
    pub fn connect_tcp_token(addr: &str, source: &TokenSource) -> Result<Native> {
        Native::with_token(source, |scheme, token| Native::connect_tcp(addr, scheme, token))
    }

    /// [`Native::connect_tcp_token`] over TLS.
    #[cfg(feature = "tls")]
    pub fn connect_tls_token(addr: &str, tls: &TlsOptions, source: &TokenSource) -> Result<Native> {
        Native::with_token(source, |scheme, token| Native::connect_tls(addr, tls, scheme, token))
    }

    /// [`Native::connect_tcp_token`] over a Unix socket.
    #[cfg(unix)]
    pub fn connect_unix_token(path: &str, source: &TokenSource) -> Result<Native> {
        Native::with_token(source, |scheme, token| Native::connect_unix(path, scheme, token))
    }

    /// [`Native::reconnecting_tcp`] with the access token a [`TokenSource`] gives: a new
    /// connection is made shortly before the token ends, and the old one is left to what runs on
    /// it (requests in flight, change streams). A request answered 401 is sent once more on a new
    /// connection with another token, when the function gives one.
    ///
    /// A connector of your own does the same: `Native::reconnecting(move || Native::connect_tcp_token(&addr, &source))`.
    pub fn reconnecting_tcp_token(addrs: &[&str], source: &TokenSource) -> Result<Native> {
        Native::reconnecting_tcp_by(addrs, Credential::Source(source.clone()), CONNECT_TIMEOUT, Retry::default())
    }

    /// [`Native::reconnecting_tcp_token`] over TLS.
    #[cfg(feature = "tls")]
    pub fn reconnecting_tls_token(addrs: &[&str], tls: &TlsOptions, source: &TokenSource) -> Result<Native> {
        Native::reconnecting_tls_by(addrs, tls, Credential::Source(source.clone()), CONNECT_TIMEOUT, Retry::default())
    }

    fn with_token(source: &TokenSource, connect: impl Fn(&str, &str) -> Result<Native>) -> Result<Native> {
        let mut token = source.get()?;
        let n = match connect("bearer", &token) {
            Err(e) if e.status() == Some(401) => {
                source.rejected(&token);
                match source.get() {
                    Ok(newer) if newer != token => {
                        token = newer;
                        connect("bearer", &token)?
                    }
                    _ => return Err(e),
                }
            }
            r => r?,
        };
        let _ = n.handle().inner.token.set((source.clone(), token));
        Ok(n)
    }

    /// Whether this connection is made again when it ends.
    pub(crate) fn reconnects(&self) -> bool {
        self.c.connector.is_some()
    }

    /// A connection that connects again: `connector` makes a connection (for instance
    /// `|| Native::connect_tcp(addr, "token", key)`, or one that tries the nodes of an HA pair in
    /// order) and is called for the first request and again whenever the connection has ended
    /// (server restart, failover, network), until [`Native::close`].
    ///
    /// What is sent again after a connection ended is decided by what could have happened to the
    /// request: one that was not sent (the connection had ended before) is sent on the new
    /// connection, and so is a read that got no answer; a write that was sent and got no answer
    /// is never sent again and fails with [`Error::Io`] ([`Error::outcome_unknown`]): read before
    /// you write again. A refusal by the server is returned as it is.
    pub fn reconnecting(connector: impl Fn() -> Result<Native> + Send + Sync + 'static) -> Result<Native> {
        Native::reconnecting_with(Retry::default(), connector)
    }

    /// [`Native::reconnecting`] that tries a request, and the first connect, again for `retry`.
    pub fn reconnecting_with(retry: Retry, connector: impl Fn() -> Result<Native> + Send + Sync + 'static) -> Result<Native> {
        Native::over(retry, None, Box::new(connector))
    }

    fn over(retry: Retry, good: Option<(Arc<std::sync::atomic::AtomicUsize>, usize)>, connector: Connector) -> Result<Native> {
        let nodes = good.as_ref().map_or(1, |(_, n)| *n);
        let start = Instant::now();
        let mut attempt = 0;
        let first = loop {
            match connector() {
                Ok(n) => break n,
                Err(e) => {
                    attempt += 1;
                    if !tried_again(&e, false, false) || retry.spent(attempt, nodes, start) {
                        return Err(e);
                    }
                    std::thread::sleep(retry_pause(attempt));
                }
            }
        };
        let h = first.handle();
        Ok(Native {
            c: Arc::new(Cell {
                cur: RwLock::new(h),
                connector: Some(connector),
                timeout_ms: AtomicU64::new(TIMEOUT.as_millis() as u64),
                keepalive_ms: AtomicU64::new(KEEPALIVE.as_millis() as u64),
                busy_ms: AtomicU64::new(BUSY_RETRY.as_millis() as u64),
                closed_by_client: AtomicBool::new(false),
                observe: RwLock::new(Observe::default()),
                reconnect: Default::default(),
                retry,
                good,
            }),
        })
    }

    /// [`Native::reconnecting`] over plain TCP to `addrs` (`host:port` each): tried in order, the
    /// one that answered last first.
    pub fn reconnecting_tcp(addrs: &[&str], scheme: &str, credential: &str) -> Result<Native> {
        Native::reconnecting_tcp_timeout(addrs, scheme, credential, CONNECT_TIMEOUT)
    }

    /// [`Native::reconnecting_tcp`] with the connect and handshake limit of
    /// [`Native::connect_tcp_timeout`] for each node: a node that accepts and never answers is
    /// given up after `timeout` and the next one is tried.
    pub fn reconnecting_tcp_timeout(addrs: &[&str], scheme: &str, credential: &str, timeout: Duration) -> Result<Native> {
        Native::reconnecting_tcp_with(addrs, scheme, credential, timeout, Retry::default())
    }

    /// [`Native::reconnecting_tcp_timeout`] that tries a request again for `retry`.
    pub fn reconnecting_tcp_with(addrs: &[&str], scheme: &str, credential: &str, timeout: Duration, retry: Retry) -> Result<Native> {
        Native::reconnecting_tcp_by(addrs, Credential::Fixed(scheme.to_string(), credential.to_string()), timeout, retry)
    }

    fn reconnecting_tcp_by(addrs: &[&str], credential: Credential, timeout: Duration, retry: Retry) -> Result<Native> {
        let addrs: Vec<String> = addrs.iter().map(|a| a.to_string()).collect();
        let good = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let nodes = (good.clone(), addrs.len().max(1));
        Native::over(
            retry,
            Some(nodes),
            Box::new(move || {
                let mut last = Error::Config("no node address".into());
                let mut settled = None; // spec 2.1: stays the answer after one pass
                for k in 0..addrs.len() {
                    let i = (good.load(Ordering::Relaxed) + k) % addrs.len();
                    match credential.connect(|scheme, c| Native::connect_tcp_timeout(&addrs[i], scheme, c, timeout)) {
                        Ok(n) => {
                            good.store(i, Ordering::Relaxed);
                            return Ok(n);
                        }
                        Err(e) if !e.retryable() => settled = Some(e),
                        Err(e) => last = e,
                    }
                }
                Err(settled.unwrap_or(last))
            }),
        )
    }

    /// [`Native::reconnecting_tcp`] over TLS ([`Native::connect_tls`]): `addrs` are tried in order,
    /// the one that answered last first, with the connect, TLS and handshake limit
    /// [`CONNECT_TIMEOUT`] for each.
    #[cfg(feature = "tls")]
    pub fn reconnecting_tls(addrs: &[&str], tls: &TlsOptions, scheme: &str, credential: &str) -> Result<Native> {
        Native::reconnecting_tls_timeout(addrs, tls, scheme, credential, CONNECT_TIMEOUT)
    }

    /// [`Native::reconnecting_tls`] with the limit given (see [`Native::reconnecting_tcp_timeout`]).
    #[cfg(feature = "tls")]
    pub fn reconnecting_tls_timeout(addrs: &[&str], tls: &TlsOptions, scheme: &str, credential: &str, timeout: Duration) -> Result<Native> {
        Native::reconnecting_tls_with(addrs, tls, scheme, credential, timeout, Retry::default())
    }

    /// [`Native::reconnecting_tls_timeout`] that tries a request again for `retry`.
    #[cfg(feature = "tls")]
    pub fn reconnecting_tls_with(addrs: &[&str], tls: &TlsOptions, scheme: &str, credential: &str, timeout: Duration, retry: Retry) -> Result<Native> {
        Native::reconnecting_tls_by(addrs, tls, Credential::Fixed(scheme.to_string(), credential.to_string()), timeout, retry)
    }

    #[cfg(feature = "tls")]
    fn reconnecting_tls_by(addrs: &[&str], tls: &TlsOptions, credential: Credential, timeout: Duration, retry: Retry) -> Result<Native> {
        let addrs: Vec<String> = addrs.iter().map(|a| a.to_string()).collect();
        let tls = tls.clone();
        let good = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let nodes = (good.clone(), addrs.len().max(1));
        Native::over(
            retry,
            Some(nodes),
            Box::new(move || {
                let mut last = Error::Config("no node address".into());
                let mut settled = None; // spec 2.1: stays the answer after one pass
                for k in 0..addrs.len() {
                    let i = (good.load(Ordering::Relaxed) + k) % addrs.len();
                    match credential.connect(|scheme, c| Native::connect_tls_timeout(&addrs[i], &tls, scheme, c, timeout)) {
                        Ok(n) => {
                            good.store(i, Ordering::Relaxed);
                            return Ok(n);
                        }
                        Err(e) if !e.retryable() => settled = Some(e),
                        Err(e) => last = e,
                    }
                }
                Err(settled.unwrap_or(last))
            }),
        )
    }

    /// How long a request waits for its answer (default [`TIMEOUT`], 30 s; `None`: without a
    /// limit). When it passes, the request is cancelled on the server as far as that is possible
    /// and fails with [`Error::Io`]: a write may have been applied (read before you write
    /// again), a read is simply lost. A change stream ([`Native::changes`]) waits for its records
    /// without limit.
    pub fn set_timeout(&self, d: Option<Duration>) {
        self.c.timeout_ms.store(d.map_or(0, |d| d.as_millis().clamp(1, u64::MAX as u128) as u64), Ordering::Relaxed);
    }

    /// The connection of a request: the current one, or a new one when it has ended and this
    /// connection reconnects.
    fn live(&self) -> Result<Arc<Handle>> {
        if self.c.closed_by_client.load(Ordering::Relaxed) {
            return Err(Error::Closed);
        }
        let h = self.handle();
        if self.c.connector.is_none() {
            return Ok(h);
        }
        if Native::inner_closed(&h) {
            return self.replace(&h);
        }
        // The token is due and the function gives another one: a new connection, and the old one
        // is left to what runs on it. It still serves when the new one cannot be made.
        if let Some((source, used)) = h.inner.token.get() {
            if source.get().is_ok_and(|now| now != *used) {
                return Ok(self.replace(&h).unwrap_or(h));
            }
        }
        Ok(h)
    }

    /// A new connection in place of `old`, unless another thread has replaced it already. The
    /// connect runs without the lock of the current connection (only one reconnect runs at a
    /// time); after failed connects the next waits a little longer each time (back-off).
    fn replace(&self, old: &Arc<Handle>) -> Result<Arc<Handle>> {
        let mut state = self.c.reconnect.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        {
            let cur = self.handle();
            if !Arc::ptr_eq(&cur, old) {
                return Ok(cur);
            }
        }
        if self.c.closed_by_client.load(Ordering::Relaxed) {
            return Err(Error::Closed);
        }
        std::thread::sleep(reconnect_backoff(state.failures));
        let hook = self.c.observe.read().unwrap_or_else(std::sync::PoisonError::into_inner).on_reconnect.clone();
        let told = |failures: u32, error: Option<&Error>| {
            if let Some(h) = &hook {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| h(&ReconnectEvent { failures, error })));
            }
        };
        let n = match (self.c.connector.as_ref().expect("a connector"))() {
            Ok(n) => {
                told(state.failures, None);
                state.failures = 0;
                n
            }
            Err(e) => {
                told(state.failures, Some(&e));
                state.failures = state.failures.saturating_add(1);
                return Err(e);
            }
        };
        let h = n.handle();
        h.inner.keepalive_ms.store(self.c.keepalive_ms.load(Ordering::Relaxed), Ordering::Relaxed);
        let _ = h.wake.lock().unwrap_or_else(std::sync::PoisonError::into_inner).send(());
        if self.c.closed_by_client.load(Ordering::Relaxed) {
            return Err(Error::Closed);
        }
        *self.c.cur.write().unwrap_or_else(std::sync::PoisonError::into_inner) = h.clone();
        Ok(h)
    }

    /// One request on the current connection, and once more on a new one when the connection
    /// ended and the request could not have been applied (see [`Native::reconnecting`]).
    fn request<T>(&self, mutating: bool, keyed: bool, f: impl Fn(&Arc<Handle>) -> Result<T>) -> Result<T> {
        let limit = Duration::from_millis(self.c.busy_ms.load(Ordering::Relaxed));
        let start = Instant::now();
        let mut pause = Duration::from_millis(50);
        loop {
            match self.request_once(mutating, keyed, &f) {
                Err(e) if is_busy(&e) && start.elapsed() + pause <= limit => {
                    std::thread::sleep(jittered(pause));
                    pause = (pause * 2).min(Duration::from_secs(1));
                }
                r => return r,
            }
        }
    }

    /// How long a request is sent again while the server answers 503 `busy` (default
    /// [`BUSY_RETRY`], 10 s; zero: not at all, the error is returned at once). The server did
    /// not run such a request, so a write is sent again as well, as the other clients do
    /// (OliviaDB/oliviadb#262). Returns the client.
    pub fn busy_retry(self, wait: Duration) -> Native {
        self.c.busy_ms.store(u64::try_from(wait.as_millis()).unwrap_or(u64::MAX), Ordering::Relaxed);
        self
    }

    fn request_once<T>(&self, mutating: bool, keyed: bool, f: &impl Fn(&Arc<Handle>) -> Result<T>) -> Result<T> {
        if self.c.connector.is_none() {
            return f(&self.live()?);
        }
        let nodes = self.c.good.as_ref().map_or(1, |(_, n)| *n);
        let start = Instant::now();
        let mut attempt = 0;
        // A keyed write whose answer was lost: what the first copy said.
        let mut unknown: Option<String> = None;
        let mut reauthenticated = false;
        loop {
            let (h, e) = match self.live() {
                Ok(h) => match f(&h) {
                    Ok(v) => return Ok(v),
                    Err(e) => (Some(h), e),
                },
                Err(e) => (None, e),
            };
            if self.c.closed_by_client.load(Ordering::Relaxed) {
                return Err(e);
            }
            // A 401 is answered before any work: once more with another token, on a new connection.
            if let Some(h) = h.as_ref().filter(|_| e.status() == Some(401) && !reauthenticated) {
                if let Some((source, used)) = h.inner.token.get() {
                    source.rejected(used);
                    if source.get().is_ok_and(|now| now != *used) {
                        reauthenticated = true;
                        let _ = self.replace(h);
                        continue;
                    }
                }
            }
            if !tried_again(&e, mutating, keyed) {
                return Err(match unknown {
                    Some(first) if e.retryable() || matches!(e, Error::Connect(_) | Error::Token(_)) || matches!(e.status(), Some(401 | 429 | 503)) => {
                        given_up(e, mutating, Some(first))
                    }
                    _ => e,
                });
            }
            if keyed && unknown.is_none() {
                match &e {
                    Error::Io(c) => unknown = Some(format!("{c}; the first copy got no answer")),
                    Error::Api(p) if p.status == 504 || p.short_kind() == "outcome-unknown" => {
                        unknown = Some(format!("the first copy answered {} {}: {}", p.status, p.short_kind(), p.detail));
                    }
                    _ => {}
                }
            }
            attempt += 1;
            if self.c.retry.spent(attempt, nodes, start) {
                return Err(given_up(e, mutating, unknown));
            }
            if let Some(h) = h {
                // Another node, if there is one.
                if let Some((good, n)) = &self.c.good {
                    good.store((good.load(Ordering::Relaxed) + 1) % n, Ordering::Relaxed);
                }
                std::thread::sleep(retry_pause(attempt));
                // A connect that fails here is tried again with the next request.
                let _ = self.replace(&h);
            } else {
                std::thread::sleep(retry_pause(attempt));
            }
        }
    }

    /// The fields of a writer layout a descriptor of this connection described: (number, name,
    /// type text), the fixed, variant-case and tail fields (`spec/native-protocol.md` 5).
    pub fn layout_fields(&self, id: &str) -> Option<LayoutFields> {
        self.handle().inner.layouts.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(id).cloned()
    }

    /// [`Native::layout_fields`], asking the server (`LAYOUT_GET`) for a layout no descriptor of this
    /// connection has described; `None` when the server does not have it.
    pub(crate) fn known_layout(&self, id: &str) -> Result<Option<LayoutFields>> {
        if let Some(f) = self.layout_fields(id) {
            return Ok(Some(f));
        }
        let (status, v) = self.layout_get(id)?;
        match status {
            200 => Ok(Some(Arc::new(crate::dsl::layout_fields_json(&v)))),
            404 => Ok(None),
            _ => Err(Error::Decode(format!("layout {id}: status {status}: {v}"))),
        }
    }

    /// Connects over plain TCP (the server serves plain text on loopback only, unless
    /// configured otherwise) and authenticates with `scheme` (`token` or `bearer`) and the
    /// credential the HTTP `Authorization` header would carry.
    pub fn connect_tcp(addr: &str, scheme: &str, credential: &str) -> Result<Native> {
        Native::connect_tcp_timeout(addr, scheme, credential, CONNECT_TIMEOUT)
    }

    /// [`Native::connect_tcp`] with a time limit for the connection and the handshake (HELLO,
    /// READY, AUTH_OK) together: a node that accepts the connection and never answers fails with
    /// [`Error::Connect`] after `timeout` instead of hanging, so a connector that tries the
    /// nodes of an HA pair moves on to the next. Default [`CONNECT_TIMEOUT`], 30 s.
    pub fn connect_tcp_timeout(addr: &str, scheme: &str, credential: &str, timeout: Duration) -> Result<Native> {
        crate::cleartext::warn(addr);
        let s = connect_socket(addr, timeout)?;
        let _ = s.set_nodelay(true);
        let _ = s.set_read_timeout(Some(timeout));
        let _ = s.set_write_timeout(Some(timeout));
        let r = s.try_clone().map_err(Error::connect)?;
        let d = s.try_clone().map_err(Error::connect)?;
        let ctl = s.try_clone().map_err(Error::connect)?;
        let w = DeadlineWriter::new(s.try_clone().map_err(Error::connect)?, s, timeout);
        let dog = Watchdog::start(ctl.try_clone().map_err(Error::connect)?, timeout);
        let n = Native::start(Box::new(r), Box::new(w), Box::new(move || drop(d.shutdown(std::net::Shutdown::Both))), scheme, credential, addr, timeout)?;
        drop(dog);
        // The reader waits for frames, so the read limit goes; a write keeps its limit (OliviaDB/oliviadb#106),
        // so a peer that stops reading cannot hold a request, and the connection's lock, for ever.
        let _ = ctl.set_read_timeout(None);
        Ok(n)
    }

    /// Connects over TLS (spec `native-protocol.md` section 1): the connection is TLS from its
    /// first byte, offers ALPN `oliviadb/1` and refuses a server that selects another protocol
    /// or none, verifies the certificate chain against the platform's roots, or `tls.ca_file`'s
    /// certificates when given, and the server name: `tls.server_name`, else the host of
    /// `addr`. Then authenticates as [`Native::connect_tcp`] does.
    #[cfg(feature = "tls")]
    pub fn connect_tls(addr: &str, tls: &TlsOptions, scheme: &str, credential: &str) -> Result<Native> {
        Native::connect_tls_timeout(addr, tls, scheme, credential, CONNECT_TIMEOUT)
    }

    /// [`Native::connect_tls`] with a time limit for the connection, the TLS handshake and the
    /// native handshake together (see [`Native::connect_tcp_timeout`]).
    #[cfg(feature = "tls")]
    pub fn connect_tls_timeout(addr: &str, tls: &TlsOptions, scheme: &str, credential: &str, timeout: Duration) -> Result<Native> {
        let (r, w, d) = tls::connect(addr, tls, timeout)?;
        let ctl = d.try_clone().map_err(Error::connect)?;
        let w = DeadlineWriter::new(w, d.try_clone().map_err(Error::connect)?, timeout);
        let dog = Watchdog::start(d.try_clone().map_err(Error::connect)?, timeout);
        let n = Native::start(Box::new(r), Box::new(w), Box::new(move || drop(d.shutdown(std::net::Shutdown::Both))), scheme, credential, addr, timeout)?;
        drop(dog);
        let _ = ctl.set_read_timeout(None);
        Ok(n)
    }

    /// Connects over a Unix socket.
    #[cfg(unix)]
    pub fn connect_unix(path: &str, scheme: &str, credential: &str) -> Result<Native> {
        let s = std::os::unix::net::UnixStream::connect(path).map_err(|e| Error::Connect(Cause::io_in(path, e)))?;
        let r = s.try_clone().map_err(Error::connect)?;
        let d = s.try_clone().map_err(Error::connect)?;
        Native::start(Box::new(r), Box::new(s), Box::new(move || drop(d.shutdown(std::net::Shutdown::Both))), scheme, credential, path, CONNECT_TIMEOUT)
    }

    /// Shuts the connection down: requests in flight and later ones fail with [`Error::Io`]
    /// ("closed by the client"). Other handles of the connection see it closed too.
    pub fn close(&self) {
        self.c.closed_by_client.store(true, Ordering::Relaxed);
        let h = self.handle();
        let mut st = h.inner.streams.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if st.closed.is_none() {
            st.closed = Some("closed by the client".into());
        }
        for (_, tx) in st.open.drain() {
            let _ = tx.send(Received::Closed("closed by the client".into()));
        }
        drop(st);
        (h.inner.shutdown)();
    }

    /// Whether the connection has ended ([`Native::close`], the server closed it, or the
    /// network failed): no request on it can succeed any more. A connection made with
    /// [`Native::reconnecting`] is closed only by [`Native::close`].
    pub fn is_closed(&self) -> bool {
        if self.c.connector.is_some() {
            return self.c.closed_by_client.load(Ordering::Relaxed);
        }
        Native::inner_closed(&self.handle())
    }

    /// The keep-alive interval: a PING is sent every `every` (`None`: never). The default,
    /// [`KEEPALIVE`], suits the server's default `idle_timeout` of 300 s; set a shorter one
    /// for a server configured with an `idle_timeout_ms` below 60 s.
    pub fn set_keepalive(&self, every: Option<Duration>) {
        let ms = every.map_or(0, |d| d.as_millis().clamp(1, u64::MAX as u128) as u64);
        self.c.keepalive_ms.store(ms, Ordering::Relaxed);
        let h = self.handle();
        h.inner.keepalive_ms.store(ms, Ordering::Relaxed);
        let _ = h.wake.lock().unwrap_or_else(std::sync::PoisonError::into_inner).send(());
    }

    fn start(
        mut rd: Box<dyn Read + Send>,
        mut wr: Box<dyn Write + Send>,
        shutdown: Box<dyn Fn() + Send + Sync>,
        scheme: &str,
        credential: &str,
        at: &str,
        timeout: Duration,
    ) -> Result<Native> {
        let t0 = Instant::now();
        // HELLO and AUTH together (spec section 3), then READY and AUTH_OK.
        let both = handshake_frames(scheme, credential);
        let fail = |e: Error| {
            shutdown();
            e
        };
        wr.write_all(&both).map_err(|e| fail(handshake_failed(at, t0, timeout, e)))?;
        let mut buf = vec![];
        let (mut max_frame, mut max_streams, mut change_started, mut credit) = (1u32 << 20, 1024usize, false, false);
        let mut ready = Ready::default();
        for want in [op::READY, op::AUTH_OK] {
            let (o, _, body) = read_frame(&mut rd, &mut buf, max_frame).map_err(|e| fail(handshake_failed(at, t0, timeout, e)))?.ok_or_else(|| {
                fail(handshake_failed(at, t0, timeout, std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "closed during the handshake")))
            })?;
            if o == op::ERROR {
                // The stream id is in front of the problem.
                return Err(fail(problem(body.get(4..).unwrap_or_default())));
            }
            if o != want {
                return Err(fail(Error::Decode(format!("opcode {o:#04x} in the handshake"))));
            }
            if o == op::READY {
                // A READY this client cannot read leaves the documented defaults.
                if let Ok((f, st, cs, cr, r)) = parse_ready(&body) {
                    ready = r;
                    credit = cr;
                    max_frame = f;
                    change_started = cs;
                    if let Some(n) = st.filter(|n| *n > 0) {
                        max_streams = n;
                    }
                }
            }
        }
        let at = at.to_string();
        let inner = Arc::new(Inner {
            at: at.clone(),
            layouts: Mutex::new(HashMap::new()),
            out: Mutex::new(wr),
            streams: Mutex::new(Streams::default()),
            next: AtomicU32::new(3),
            shutdown,
            keepalive_ms: AtomicU64::new(KEEPALIVE.as_millis() as u64),
            max_frame,
            max_streams,
            change_started,
            ready,
            credit,
            slots: Condvar::new(),
            token: Default::default(),
        });
        let i2 = inner.clone();
        // The reader: frames to their streams, descriptors kept in arrival order.
        std::thread::Builder::new()
            .name("oliviadb-native-reader".into())
            .spawn(move || {
                let mut descs: Descs = Arc::new(HashMap::new());
                let why = loop {
                    match read_frame(&mut rd, &mut buf, i2.max_frame) {
                        Ok(Some((o, flags, body))) => {
                            let stream = u32::from_be_bytes(buf_stream(&body));
                            let body = body[4..].to_vec();
                            match o {
                                op::DESCRIBE => match describe(&body) {
                                    Ok((id, d)) => {
                                        let lf: Vec<(u32, String, String)> = d.fields.iter().map(|f| (f.number, f.name.clone(), f.type_text.clone())).collect();
                                        i2.layouts
                                            .lock()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                                            .entry(d.layout.clone())
                                            .or_insert_with(|| Arc::new(lf));
                                        let mut m = (*descs).clone();
                                        m.insert(id, Arc::new(d));
                                        descs = Arc::new(m);
                                    }
                                    Err(e) => break e.to_string(),
                                },
                                op::UNDESCRIBE => {
                                    if let Ok(id) = Rd::new(&body).varint() {
                                        let mut m = (*descs).clone();
                                        m.remove(&id);
                                        descs = Arc::new(m);
                                    }
                                }
                                _ => {
                                    let tx = i2.streams.lock().unwrap_or_else(std::sync::PoisonError::into_inner).open.get(&stream).cloned();
                                    if let Some(tx) = tx {
                                        if tx.is_full() {
                                            // A change stream whose reader is behind: end it (the
                                            // frames queued stay readable) rather than grow.
                                            let cap = tx.bound.as_ref().map_or(0, |b| b.1);
                                            let _ = i2.out.lock().unwrap_or_else(std::sync::PoisonError::into_inner).write_all(&frame(
                                                op::CANCEL,
                                                0,
                                                &stream.to_be_bytes(),
                                            ));
                                            i2.release(stream);
                                            let _ = tx.send(Received::Overflow(cap));
                                        } else {
                                            let _ = tx.send(Received::Frame(o, flags, body, descs.clone()));
                                        }
                                    }
                                }
                            }
                        }
                        Ok(None) => break "the server closed the connection".to_string(),
                        // The handshake's read limit is cleared once `start` has returned, but this
                        // thread may already be waiting under it (on Windows a read under way keeps
                        // the limit it began with): a read that times out now is a wait for the
                        // next frame, which has no limit.
                        Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => continue,
                        Err(e) => break e.to_string(),
                    }
                };
                let why = format!("{at}: {why}");
                let mut st = i2.streams.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let why = st.closed.get_or_insert(why).clone();
                for (_, tx) in st.open.drain() {
                    let _ = tx.send(Received::Closed(why.clone()));
                }
                drop(st);
                i2.slots.notify_all();
                // A connection the server ended is shut down on this side too.
                (i2.shutdown)();
            })
            .map_err(Error::connect)?;
        // The keep-alive: a PING after each interval, until the last handle goes (its sender is
        // dropped) or the connection ends.
        let (wake, sleep) = channel::<()>();
        let i3 = inner.clone();
        std::thread::Builder::new()
            .name("oliviadb-native-keepalive".into())
            .spawn(move || loop {
                let ms = i3.keepalive_ms.load(Ordering::Relaxed);
                let r = if ms == 0 { sleep.recv().map_err(|_| RecvTimeoutError::Disconnected) } else { sleep.recv_timeout(Duration::from_millis(ms)) };
                match r {
                    Ok(()) => continue,
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {
                        if i3.streams.lock().unwrap_or_else(std::sync::PoisonError::into_inner).closed.is_some() {
                            break;
                        }
                        let mut ping = vec![];
                        put_lp(&mut ping, b"");
                        if i3.out.lock().unwrap_or_else(std::sync::PoisonError::into_inner).write_all(&frame(op::PING, 0, &ping)).is_err() {
                            break;
                        }
                    }
                }
            })
            .map_err(Error::connect)?;
        Ok(Native::from_handle(Arc::new(Handle { inner, wake: Mutex::new(wake) })))
    }

    /// Whether a request on this route can change data (and so may have been applied when no
    /// answer came).
    fn mutating(route: u8, params: &[(&str, &str)]) -> bool {
        match route {
            0x01 | 0x02 | 0x03 | 0x06 | 0x09 | 0x0A | 0x0B | 0x0D | 0x0E | 0x12 | 0x15 | 0x16 => false,
            0x08 => params.iter().any(|(k, v)| *k == "method" && *v != "GET"),
            // A transaction under an idempotency key may be sent again: the server answers a repeat
            // with the stored result (OliviaDB/oliviadb#322).
            0x04 | 0x05 => !params.iter().any(|(k, _)| *k == "idempotency-key"),
            _ => true,
        }
    }

    /// A write under an idempotency key: sent again under it, yet a copy that was sent and got no
    /// answer may have been committed (OliviaDB/oliviadb#659).
    fn keyed(route: u8, params: &[(&str, &str)]) -> bool {
        matches!(route, 0x04 | 0x05) && params.iter().any(|(k, _)| *k == "idempotency-key")
    }

    fn send(h: &Arc<Handle>, timeout_ms: u64, route: u8, path: &str, params: &[(&str, &str)], body: &[u8]) -> Result<(u32, Receiver<Received>)> {
        Native::send_bounded(h, timeout_ms, route, path, params, body, None).map(|(s, rx, _)| (s, rx))
    }

    /// As [`Native::send`]; with `bound` the stream's queue holds at most that many frames
    /// (the counter of the frames queued is returned for the reader to count off).
    fn send_bounded(
        h: &Arc<Handle>,
        timeout_ms: u64,
        route: u8,
        path: &str,
        params: &[(&str, &str)],
        body: &[u8],
        bound: Option<usize>,
    ) -> Result<(u32, Receiver<Received>, Arc<AtomicUsize>)> {
        let b = encode_request(route, path, params, body);
        // A request the server would refuse as too large is refused here: nothing was sent, so
        // nothing was applied, and the connection (shared by every thread) is untouched.
        let size = HEADER + b.len();
        if size > h.inner.max_frame as usize {
            let detail = format!("the request is {size} bytes; the server accepts frames of at most {} bytes (max_frame of READY)", h.inner.max_frame);
            return Err(Error::Api(Problem {
                kind: "https://olivia-db.com/problems/frame-too-large".into(),
                title: "frame too large".into(),
                status: 413,
                detail,
                ..Problem::default()
            }));
        }
        let (tx, rx) = channel();
        let queued = Arc::new(AtomicUsize::new(0));
        let tx = Tx { tx, bound: bound.map(|cap| (queued.clone(), cap)) };
        // The connection's timeout also covers the wait to be sent.
        let until = (timeout_ms != 0).then(|| Instant::now() + Duration::from_millis(timeout_ms));
        let s = {
            let mut st = h.inner.streams.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            // At most `max_streams` requests in flight: wait for a slot (the wait ends with the
            // connection, or with the timeout) rather than have the server answer 429.
            while st.closed.is_none() && st.open.len() >= h.inner.max_streams {
                st = match until {
                    None => h.inner.slots.wait(st).unwrap_or_else(std::sync::PoisonError::into_inner),
                    Some(t) => {
                        let left = t.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            return Err(not_sent_in_time(&h.inner.at, "the server's max_streams requests are in flight"));
                        }
                        h.inner.slots.wait_timeout(st, left).unwrap_or_else(std::sync::PoisonError::into_inner).0
                    }
                };
            }
            if let Some(why) = &st.closed {
                // The request never left: nothing was applied.
                return Err(Error::connect(format!("the connection is closed: {why}")));
            }
            let s = h.inner.next.fetch_add(2, Ordering::Relaxed);
            st.open.insert(s, tx);
            s
        };
        let fr = frame(op::REQUEST, s, &b);
        let Some(mut out) = lock_until(&h.inner.out, until) else {
            h.inner.release(s);
            return Err(not_sent_in_time(&h.inner.at, "another request is still being written"));
        };
        if let Err(e) = write_or_end(&mut **out, &fr, &h.inner, s) {
            return Err(Error::io(e));
        }
        Ok((s, rx, queued))
    }

    /// The next frame of a request's stream, waiting at most the timeout: a request that waited
    /// too long is cancelled.
    fn wait(&self, h: &Arc<Handle>, stream: u32, rx: &Receiver<Received>) -> Result<Received> {
        let ms = self.c.timeout_ms.load(Ordering::Relaxed);
        let r = if ms == 0 { rx.recv().map_err(|_| RecvTimeoutError::Disconnected) } else { rx.recv_timeout(Duration::from_millis(ms)) };
        match r {
            Ok(r) => Ok(r),
            Err(RecvTimeoutError::Timeout) => {
                Native::cancel_on(h, stream);
                Err(Error::io(format!("{}: timed out: no answer within {ms} ms", h.inner.at)))
            }
            Err(RecvTimeoutError::Disconnected) => Err(Error::io("the connection's reader ended")),
        }
    }

    /// Tracing hooks (OliviaDB/oliviadb#111, [`crate::trace`]): `traceparent` is asked for each
    /// request and travels as the request's `traceparent` parameter, so the server's spans are
    /// children of the caller's; `on_request` is told of each call when it ends (the retries of
    /// one call are one event). Shared by the clones of this handle.
    pub fn observe(&self, traceparent: Option<Traceparent>, on_request: Option<RequestHook>) {
        let mut o = self.c.observe.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        o.traceparent = traceparent;
        o.on_request = on_request;
    }

    /// A hook told each time this handle makes its connection again ([`Native::reconnecting_tcp`]
    /// and the other reconnecting forms), with the connects that failed before it and, when this
    /// one failed, why (OliviaDB/oliviadb#111). Called again it adds a listener; shared by the
    /// clones of this handle.
    pub fn on_reconnect(&self, f: impl for<'a> Fn(&ReconnectEvent<'a>) + Send + Sync + 'static) {
        let mut o = self.c.observe.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        o.on_reconnect = Some(trace::chain_reconnect(o.on_reconnect.take(), Arc::new(f)));
    }

    /// Another `on_request` hook next to the one [`Native::observe`] set: several listeners each
    /// hear every request, in the order added. Shared by the clones of this handle.
    pub fn add_listener(&self, f: impl for<'a> Fn(&RequestEvent<'a>) + Send + Sync + 'static) {
        let mut o = self.c.observe.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        o.on_request = Some(trace::chain(o.on_request.take(), Arc::new(f)));
    }

    /// `f` with the request's `traceparent` among its parameters, and the event told afterwards.
    fn observed<T>(
        &self,
        route: u8,
        path: &str,
        params: &[(&str, &str)],
        f: impl FnOnce(&[(&str, &str)]) -> Result<T>,
        status: impl Fn(&T) -> u16,
    ) -> Result<T> {
        let o = self.c.observe.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if o.traceparent.is_none() && o.on_request.is_none() {
            return f(params);
        }
        let tp = o.traceparent.as_ref().and_then(Traceparent::get);
        let t0 = std::time::Instant::now();
        let out = match &tp {
            Some(t) => {
                let mut p = params.to_vec();
                p.push(("traceparent", t));
                f(&p)
            }
            None => f(params),
        };
        let (st, error) = match &out {
            Ok(v) => (status(v), None),
            Err(e) => (e.status().unwrap_or(0), Some(e)),
        };
        let name = route_name(route);
        trace::emit(
            &o.on_request,
            &RequestEvent { protocol: Protocol::Native, method: &name, path, status: st, duration: t0.elapsed(), traceparent: tp.as_deref(), error },
        );
        out
    }

    fn rows(&self, route: u8, path: &str, params: &[(&str, &str)], body: &[u8]) -> Result<Rows> {
        self.observed(route, path, params, |p| self.rows0(route, path, p, body), |_| 200)
    }

    fn rows0(&self, route: u8, path: &str, params: &[(&str, &str)], body: &[u8]) -> Result<Rows> {
        self.request(Native::mutating(route, params), Native::keyed(route, params), |h| {
            let (s, rx) = Native::send(h, self.c.timeout_ms.load(Ordering::Relaxed), route, path, params, body)?;
            let mut rows = Rows { frames: vec![], version: None, next: None, base: String::new(), applied_through: None, tokens: None, cuts: BTreeMap::new() };
            let r = loop {
                match self.wait(h, s, &rx) {
                    Ok(Received::Frame(op::ROWS, flags, b, d)) => {
                        let (_, _, v, n, base, a, t, c) = Rows::head(&b)?;
                        if let Some(b) = base {
                            rows.base = b;
                        }
                        rows.frames.push((b, d));
                        if flags & MORE == 0 {
                            (rows.version, rows.next, rows.applied_through, rows.tokens, rows.cuts) = (v, n, a, t, c);
                            break Ok(rows);
                        }
                    }
                    Ok(Received::Frame(op::ERROR, _, b, _)) => break Err(problem(&b)),
                    Ok(Received::Frame(o, ..)) => break Err(Error::Decode(format!("opcode {o:#04x} in a result"))),
                    Ok(Received::Closed(why)) => break Err(Error::io(why)),
                    Ok(Received::Overflow(_)) => break Err(Error::io("a stream overflowed")),
                    Err(e) => break Err(e),
                }
            };
            h.inner.release(s);
            r
        })
    }

    /// `GET /v1/aggregates/{path}` (a node, `tree=true` with `each`, or a listing page).
    pub fn get(&self, path: &str, params: &[(&str, &str)]) -> Result<Rows> {
        self.rows(0x01, path, params, b"")
    }

    /// `GET /v1/aggregates/{path}` (`lookup`: false) or `GET /v1/lookup/{index}` (`lookup`: true)
    /// with `count=true`: a count is a JSON answer on the native protocol (spec
    /// native-protocol.md 4.5, 4.6).
    pub fn count(&self, lookup: bool, path: &str, params: &[(&str, &str)]) -> Result<Value> {
        Ok(self.json(if lookup { 0x02 } else { 0x01 }, path, params, b"")?.1)
    }

    /// `GET /v1/lookup/{index}`.
    pub fn lookup(&self, index: &str, params: &[(&str, &str)]) -> Result<Rows> {
        self.rows(0x02, index, params, b"")
    }

    /// `POST /v1/search/{aggregate}` with the HTTP body.
    pub fn search(&self, aggregate: &str, body: &Value) -> Result<Rows> {
        self.rows(0x03, aggregate, &[], body.to_string().as_bytes())
    }

    /// A JSON route: an ERROR frame and a JSON frame with a failing status are both
    /// [`Error::Api`], so a caller handles a refusal in one place.
    fn json(&self, route: u8, path: &str, params: &[(&str, &str)], body: &[u8]) -> Result<(u16, Value)> {
        self.observed(route, path, params, |p| self.json0(route, path, p, body), |v| v.0)
    }

    fn json0(&self, route: u8, path: &str, params: &[(&str, &str)], body: &[u8]) -> Result<(u16, Value)> {
        self.request(Native::mutating(route, params), Native::keyed(route, params), |h| {
            let (s, rx) = Native::send(h, self.c.timeout_ms.load(Ordering::Relaxed), route, path, params, body)?;
            let r = match self.wait(h, s, &rx) {
                Ok(Received::Frame(op::JSON, _, b, _)) => (|| {
                    let mut r = Rd::new(&b);
                    let st = r.u16()?;
                    let text = r.lp()?;
                    if !(200..300).contains(&st) {
                        return Err(Error::Api(Problem::from_response(st, &String::from_utf8_lossy(text))));
                    }
                    Ok((st, serde_json::from_slice(text).map_err(|e| Error::Decode(e.to_string()))?))
                })(),
                Ok(Received::Frame(op::ERROR, _, b, _)) => Err(problem(&b)),
                Ok(Received::Frame(o, ..)) => Err(Error::Decode(format!("opcode {o:#04x} for a JSON response"))),
                Ok(Received::Closed(why)) => Err(Error::io(why)),
                Ok(Received::Overflow(_)) => Err(Error::io("a stream overflowed")),
                Err(e) => Err(e),
            };
            h.inner.release(s);
            r
        })
    }

    /// `POST /v1/txn`: the HTTP route's status and answer. A body with an `idempotency_key` is also
    /// sent as the request parameter `idempotency-key` and may then be sent again after a lost
    /// connection (OliviaDB/oliviadb#322). One without gets a transaction handle when the server has
    /// `txn.id`, and its unknown outcome carries it ([`Error::txn_id`]).
    pub fn txn(&self, body: &Value) -> Result<(u16, Value)> {
        match body["idempotency_key"].as_str() {
            Some(k) if !k.is_empty() => self.json(0x04, "", &[("idempotency-key", k)], body.to_string().as_bytes()),
            _ => {
                let (handle, text) = txn_handle(body, self.has_txn_ids()?)?;
                self.json(0x04, "", &[], text.as_bytes()).map_err(|e| e.carrying(handle.as_deref()))
            }
        }
    }

    fn has_txn_ids(&self) -> Result<bool> {
        Ok(self.live()?.inner.ready.txn_ids)
    }

    /// What became of the write with this handle, as [`crate::Client::outcome`].
    ///
    /// # Errors
    /// [`Error::NotSupported`] when the server has no `txn.id`, else the failure of the request.
    pub fn outcome(&self, txn_id: &str) -> Result<Value> {
        match self.txn(&serde_json::json!({"lookup": true, "txn_id": txn_id}))? {
            (st, v) if (200..300).contains(&st) => Ok(v),
            (st, v) => Err(Error::Api(Problem::from_response(st, &v.to_string()))),
        }
    }

    /// The data catalog (route `0x16 CATALOG`, capability `catalog.native`): the status and the
    /// document of `GET /v1/data/catalog`. A server without the capability is not asked.
    pub fn catalog(&self) -> Result<(u16, Value)> {
        if !self.ready()?.catalog_native {
            return Err(Error::NotSupported("the server lacks catalog.native: read the data catalog over HTTP".into()));
        }
        self.json(0x16, "", &[], b"")
    }

    pub(crate) fn ready(&self) -> Result<Ready> {
        Ok(self.live()?.inner.ready)
    }

    /// `POST /v1/aggregates:batchGet` (route `BATCH_GET`): several nodes in one snapshot. A read:
    /// it is sent again after a lost connection.
    pub fn batch_get(&self, body: &Value) -> Result<(u16, Value)> {
        self.json(0x12, "", &[], body.to_string().as_bytes())
    }

    /// `POST /v1/vector-search/{index}` (route `VECTOR_SEARCH`, spec `native-protocol.md` 4.1): a read.
    pub fn vector_search(&self, index: &str, body: &Value) -> Result<(u16, Value)> {
        self.json(0x09, index, &[], body.to_string().as_bytes())
    }

    /// `POST`, `PATCH` or `DELETE /v1/aggregates/{path}`.
    pub fn write(&self, method: &str, path: &str, body: &Value) -> Result<(u16, Value)> {
        if !self.has_txn_ids()? {
            return self.json(0x05, path, &[("method", method)], body.to_string().as_bytes());
        }
        self.write_handled(method, path, body, &crate::txnid::new_txn_id(&[path]))
    }

    /// [`Native::write`] under a transaction handle the caller made (parameter `txn-id`).
    pub fn write_handled(&self, method: &str, path: &str, body: &Value, txn_id: &str) -> Result<(u16, Value)> {
        if !self.has_txn_ids()? {
            return Err(crate::txnid::none());
        }
        self.json(0x05, path, &[("method", method), ("txn-id", txn_id)], body.to_string().as_bytes()).map_err(|e| e.carrying(Some(txn_id)))
    }

    /// [`Native::write`] under an idempotency key (parameter `idempotency-key`, spec `schema.md` 6.4):
    /// it may be sent again after a lost connection.
    pub fn write_keyed(&self, method: &str, path: &str, body: &Value, key: &str) -> Result<(u16, Value)> {
        self.json(0x05, path, &[("method", method), ("idempotency-key", key)], body.to_string().as_bytes())
    }

    /// `GET /v1/find/{type}`: ask a node type (its path, `Customer/Card`) by the value of the
    /// fields `by`; the server chooses the index (no synchronous index of the type that starts
    /// with those fields: 422 `no-index`, never a scan). The status and the JSON of a lookup,
    /// whose `index` names the index used; `params` are those of [`Native::lookup`] (`limit`,
    /// `after`, `from`, `to`, `prefix`, `count`).
    pub fn find(&self, type_path: &str, by: &[&str], key: &[&str], params: &[(&str, &str)]) -> Result<(u16, Value)> {
        let p = Native::find_params(by, key, params)?;
        let p: Vec<(&str, &str)> = p.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        self.json(0x15, type_path, &p, b"")
    }

    /// The parameters of a FIND: `by` joined, `key` the values each percent-encoded and joined.
    pub(crate) fn find_params(by: &[&str], key: &[&str], params: &[(&str, &str)]) -> Result<Vec<(String, String)>> {
        if by.is_empty() || by.len() != key.len() {
            return Err(Error::Config("find: one value in key for each field in by".into()));
        }
        let mut p: Vec<(String, String)> = params.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        p.push(("by".into(), by.join(",")));
        p.push(("key".into(), key.iter().map(|k| crate::typed::enc(k)).collect::<Vec<_>>().join(",")));
        Ok(p)
    }

    /// The numbered fields of a registered writer layout (read scope).
    pub fn layout_get(&self, id: &str) -> Result<(u16, Value)> {
        self.json(0x0A, id, &[], b"")
    }

    /// List registered layouts, or retrieve one and its sources by id (admin).
    pub fn admin_layouts(&self, id: Option<&str>) -> Result<(u16, Value)> {
        self.json(0x0B, id.unwrap_or(""), &[], b"")
    }

    /// Irreversibly erase an aggregate subject (admin). It needs the confirmation of another
    /// principal with the admin scope: the first call (`request_state` `None`) answers
    /// `(202, {"input_required": ..., "request_state": ...})`; after that principal confirmed at
    /// the URL in it, call again with the `request_state`.
    pub fn agg_erase_subject(&self, aggregate: &str, subject: &str, request_state: Option<&str>) -> Result<(u16, Value)> {
        let mut body = serde_json::json!({"aggregate": aggregate, "subject": subject});
        if let Some(state) = request_state {
            body["request_state"] = serde_json::json!(state);
        }
        self.json(0x0C, "", &[], body.to_string().as_bytes())
    }

    /// The operator report (`stats` or `check`; admin).
    pub fn admin_report(&self, which: &str) -> Result<(u16, Value)> {
        let route = match which {
            "stats" => 0x0D,
            "check" => 0x0E,
            _ => return Err(Error::Config(format!("{which}: the reports are stats and check"))),
        };
        self.json(route, "", &[], b"")
    }

    /// Compact deleted recall-index entries out of the live files (admin).
    pub fn memory_index_purge(&self) -> Result<(u16, Value)> {
        self.json(0x0F, "", &[], b"{}")
    }

    /// A proposals route (`0x08`): `path` is what follows `/v1/proposals` (empty, `{id}` or
    /// `{id}/approve|reject|withdraw`), `method` GET or POST, `params` the query of a listing
    /// (`status`, `limit`, `after`). The HTTP route's status and answer.
    pub fn proposal(&self, method: &str, path: &str, params: &[(&str, &str)], body: &Value) -> Result<(u16, Value)> {
        let mut p = vec![("method", method)];
        p.extend_from_slice(params);
        self.json(0x08, path, &p, body.to_string().as_bytes())
    }

    /// Cancels a stream in flight (a change stream).
    fn cancel_on(h: &Arc<Handle>, stream: u32) {
        // A caller whose time is up does not wait behind a stalled write: CANCEL is best effort.
        if let Some(mut out) = lock_until(&h.inner.out, Some(Instant::now() + Duration::from_millis(100))) {
            let _ = out.write_all(&frame(op::CANCEL, 0, &stream.to_be_bytes()));
        }
        h.inner.release(stream);
    }

    /// The change stream of native aggregates under `paths`, from a position (`start`,
    /// `now` or a record's), until the returned [`Changes`] is dropped.
    ///
    /// The stream is credit-controlled (spec `native-protocol.md` section 3): the server sends
    /// at most [`DEFAULT_CHANGE_CREDIT`] records more than the reader has taken, so a slow
    /// reader slows its stream and loses nothing. A server without credit (older than 0.6)
    /// pushes what it finds; the queue then holds at most [`DEFAULT_CHANGE_BUFFER`] frames and
    /// a reader further behind gets an error (status 503, "change buffer full"). See
    /// [`Native::changes_buffered`]. This raw stream ends with the server's errors (for example
    /// `stream-paused`); [`crate::dsl::Watch::stream`] resumes by itself.
    pub fn changes(&self, paths: &[&str], from: &str) -> Result<Changes> {
        self.changes_opened(paths, from, DEFAULT_CHANGE_CREDIT, DEFAULT_CHANGE_BUFFER)
    }

    /// As [`Native::changes`] with at most `capacity` records (at least 1) held for the reader:
    /// the credit granted, and against a server without credit the bound of the queue.
    pub fn changes_buffered(&self, paths: &[&str], from: &str, capacity: usize) -> Result<Changes> {
        self.changes_opened(paths, from, capacity, capacity)
    }

    pub(crate) fn changes_opened(&self, paths: &[&str], from: &str, window: usize, old_cap: usize) -> Result<Changes> {
        let joined = paths.join(" ");
        let window = window.clamp(1, u32::MAX as usize);
        self.request(false, false, |h| {
            let credit = h.inner.credit;
            let n = window.to_string();
            let mut params = vec![("path", joined.as_str()), ("from", from)];
            if credit {
                params.push(("credit", &n));
            }
            // With credit the server never sends more than the window: the bound then guards
            // against a server that does (STARTED, END and ERROR are queued too).
            let cap = if credit { window.saturating_add(8) } else { old_cap.max(1) };
            let (s, rx, queued) = Native::send_bounded(h, self.c.timeout_ms.load(Ordering::Relaxed), 0x06, "", &params, b"", Some(cap))?;
            let grant = credit.then_some(Grant { window, taken: 0 });
            let mut c = Changes { conn: h.clone(), stream: s, rx, queued, start: None, grant };
            if h.inner.change_started {
                // The server fixes the start before it answers: a write sent after this call
                // returns is on the stream (spec native-protocol.md 4, "Starting a change stream").
                let r = self.wait(h, s, &c.rx)?;
                c.queued.fetch_sub(1, Ordering::AcqRel);
                match r {
                    Received::Frame(op::STARTED, _, b, _) => c.start = Some(Rd::new(&b).str()?.to_string()),
                    Received::Frame(op::ERROR, _, b, _) => return Err(problem(&b)),
                    Received::Closed(why) => return Err(lost_stream(&why)),
                    Received::Overflow(cap) => return Err(overflow_error(cap)),
                    Received::Frame(o, ..) => return Err(Error::Decode(format!("opcode {o:#04x} before STARTED"))),
                }
            }
            Ok(c)
        })
    }
}

/// A change stream (`CHANGES`): its records as they come. Read by one thread at a time
/// (`Send`, not `Sync`); it shares the connection with other requests, and dropping it
/// cancels the stream (spec section 3, CANCEL).
pub struct Changes {
    conn: Arc<Handle>,
    stream: u32,
    rx: Receiver<Received>,
    queued: Arc<AtomicUsize>,
    start: Option<String>,
    grant: Option<Grant>,
}

impl Changes {
    /// The next item as [`Iterator::next`] gives it, giving up when `stop` says so while the
    /// stream is silent (`None`).
    pub(crate) fn next_until(&mut self, stop: &dyn Fn() -> bool) -> Option<Result<Change>> {
        loop {
            match self.rx.recv_timeout(Duration::from_millis(100)) {
                Ok(r) => return self.item(Ok(r)),
                Err(RecvTimeoutError::Timeout) if stop() => return None,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    fn item(&mut self, r: std::result::Result<Received, RecvTimeoutError>) -> Option<Result<Change>> {
        if r.is_ok() {
            self.queued.fetch_sub(1, Ordering::AcqRel);
        }
        match r {
            Ok(Received::Frame(op::STARTED, ..)) => self.next(),
            Ok(Received::Overflow(cap)) => Some(Err(overflow_error(cap))),
            Ok(Received::Frame(op::CHANGE, _, body, descs)) => {
                if let Some(n) = self.grant.as_mut().and_then(Grant::took) {
                    let f = credit_frame(self.stream, n);
                    // A connection that cannot take the frame has ended: the next read says so.
                    let _ = self.conn.inner.out.lock().unwrap_or_else(std::sync::PoisonError::into_inner).write_all(&f);
                }
                Some(Ok(Change { body, descs }))
            }
            Ok(Received::Frame(op::END, ..)) => None,
            Ok(Received::Frame(op::ERROR, _, b, _)) => Some(Err(problem(&b))),
            Ok(Received::Frame(o, ..)) => Some(Err(Error::Decode(format!("opcode {o:#04x} in a change stream")))),
            Ok(Received::Closed(why)) => Some(Err(lost_stream(&why))),
            Err(_) => None,
        }
    }

    /// The position the stream starts after, as the server fixed it before it answered
    /// (`STARTED`): every change committed after this call returned is on the stream. `None`
    /// when the server did not confirm it (a server older than the acknowledgement): the start
    /// was then resolved when the server first read the log, and a write made right after the
    /// call may fall before it.
    pub fn start_position(&self) -> Option<&str> {
        self.start.as_deref()
    }

    /// Whether the server confirmed the start ([`Changes::start_position`] is `Some`).
    pub fn start_confirmed(&self) -> bool {
        self.start.is_some()
    }
}

/// One change record, its nodes borrowed from the frame.
pub struct Change {
    body: Vec<u8>,
    descs: Descs,
}

impl Change {
    /// The record as the HTTP change stream's JSON object.
    pub fn to_json(&self) -> Result<Value> {
        let mut r = Rd::new(&self.body);
        let cflags = r.u8()?;
        let position = r.str()?;
        let version = r.u64()?;
        let op = match r.u8()? {
            1 => "insert",
            2 => "replace",
            3 => "delete",
            x => return Err(Error::Decode(format!("change op {x}"))),
        };
        let id: String = r.take(16)?.iter().map(|x| format!("{x:02x}")).collect();
        let parent = r.str()?.to_string();
        let mut sides = vec![];
        for bit in [1u8, 2] {
            if cflags & bit != 0 {
                match node(&mut r, &self.descs)? {
                    Ok(n) => sides.push((bit, n.to_json(&parent, false)?, n.desc().clone_names())),
                    Err(_) => return Err(Error::Decode("an entry in a change".into())),
                }
            }
        }
        if sides.is_empty() && r.at_end() {
            // The frame an erasure had before the server sent its identity (0.5.2 and older): it
            // ends at `parent`, no node, no path. It is an erasure, with the identity unknown
            // (OliviaDB/oliviadb#308: a mixed deployment must not fail at it).
            return Ok(json!({"key": id, "position": position, "collection": "", "path": "", "type": "",
                "node_key": Value::Null, "op": op, "version": int_json(version as i128), "layout": Value::Null, "erased": true}));
        }
        if cflags & 4 != 0 {
            // The data subject was erased: no node, so its identity follows `parent` (spec
            // native-protocol.md 6.2: path, type, key as JSON text). The record is the HTTP
            // stream's, with `"erased": true` and neither `before` nor `after`.
            let path = r.str()?.to_string();
            let ty = r.str()?.to_string();
            let node_key: Value = serde_json::from_str(r.str()?).map_err(|e| Error::Decode(format!("an erased change's key: {e}")))?;
            let collection = path.split('/').next().unwrap_or("");
            return Ok(json!({"key": id, "position": position, "collection": collection, "path": path, "type": ty,
                "node_key": node_key, "op": op, "version": int_json(version as i128), "layout": Value::Null, "erased": true}));
        }
        let (_, last, (agg, ty)) = sides.last().ok_or_else(|| Error::Decode("a change without a node".into()))?;
        let mut rec = json!({"key": id, "position": position, "collection": agg, "path": last["path"], "type": ty,
            "node_key": last["key"], "op": op, "version": int_json(version as i128), "layout": last["layout"]});
        for (bit, v, _) in &sides {
            rec[if *bit == 1 { "before" } else { "after" }] = v["fields"].clone();
        }
        Ok(rec)
    }
}

impl Desc {
    fn clone_names(&self) -> (String, String) {
        (self.aggregate().to_string(), self.type_name().to_string())
    }
}

impl Iterator for Changes {
    type Item = Result<Change>;
    fn next(&mut self) -> Option<Result<Change>> {
        let r = self.rx.recv().map_err(|_| RecvTimeoutError::Disconnected);
        self.item(r)
    }
}

impl Drop for Changes {
    fn drop(&mut self) {
        Native::cancel_on(&self.conn, self.stream);
    }
}

/// The error of a change stream whose connection ended: nothing is written by a stream, so it is
/// the retryable 503 `unavailable` (spec `transport-errors.md` 4; OliviaDB/oliviadb#1167). Open the
/// stream again after the last position.
pub(crate) fn lost_stream(why: &str) -> Error {
    let problem = serde_json::json!({"type": "https://olivia-db.com/problems/unavailable", "status": 503, "retryable": true,
        "detail": format!("the change stream was dropped, open it again from the last position: {why}")});
    Error::Api(crate::error::Problem::from_response(503, &problem.to_string()))
}

/// The capabilities of READY the client acts on.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Ready {
    pub(crate) txn_ids: bool,
    pub(crate) catalog_native: bool,
    pub(crate) catalog_fields: bool,
    pub(crate) txn_lookup: bool,
}

/// The body of READY (spec section 3): `version u16; server str; max_frame u32; options`; the
/// largest frame and the `max_streams` option when it has one.
fn parse_ready(body: &[u8]) -> Result<(u32, Option<usize>, bool, bool, Ready)> {
    let mut r = Rd::new(&body[4.min(body.len())..]);
    r.u16()?;
    r.lp()?;
    let f = r.u32()?;
    let mut streams = None;
    let mut started = false;
    let mut credit = false;
    let mut ready = Ready::default();
    for _ in 0..r.varint()? {
        let (k, v) = (r.str()?, r.str()?);
        if k == "max_streams" {
            streams = v.parse::<usize>().ok();
        }
        // READY repeats the options the server chose (spec native-protocol.md 3, HELLO): a server
        // that sends STARTED says so here; one that does not, never sends it.
        if k == "change_started" {
            started = v == "1";
        }
        if k == "features" {
            credit = v.split(',').any(|x| x == CREDIT_FEATURE);
            let has = |c: &str| v.split(',').any(|x| x == c);
            ready = Ready {
                txn_ids: has(crate::txnid::CAPABILITY),
                catalog_native: has("catalog.native"),
                catalog_fields: has("catalog.fields"),
                txn_lookup: has(crate::dsl::LOOKUP_CAPABILITY),
            };
        }
    }
    Ok((f, streams, started, credit, ready))
}

/// The handle of a `/v1/txn` body without an idempotency key, and the body to send.
pub(crate) fn txn_handle(body: &Value, has: bool) -> Result<(Option<String>, String)> {
    if let Some(h) = body["txn_id"].as_str() {
        return if has { Ok((Some(h.to_string()), body.to_string())) } else { Err(crate::txnid::none()) };
    }
    let text = body.to_string();
    match serde_json::from_value::<crate::txnid::TxnHead>(body.clone()) {
        Ok(head) if has && head.wants() => {
            let h = head.fresh();
            let text = crate::txnid::with_txn_id(&text, &h);
            Ok((Some(h), text))
        }
        _ => Ok((None, text)),
    }
}

/// The HELLO and AUTH frames that open a connection (spec section 3), sent together.
fn handshake_frames(scheme: &str, credential: &str) -> Vec<u8> {
    let mut hello = 1u16.to_be_bytes().to_vec();
    hello.extend_from_slice(&1u16.to_be_bytes());
    put_varint(&mut hello, 2);
    put_lp(&mut hello, b"client");
    put_lp(&mut hello, format!("oliviadb-rust {}", env!("CARGO_PKG_VERSION")).as_bytes());
    // STARTED, the acknowledgement of a change stream with its start position (OliviaDB/oliviadb#379).
    put_lp(&mut hello, b"change_started");
    put_lp(&mut hello, b"1");
    let mut auth = vec![];
    put_lp(&mut auth, scheme.as_bytes());
    put_lp(&mut auth, credential.as_bytes());
    let mut both = frame(op::HELLO, 1, &hello);
    both.extend(frame(op::AUTH, 1, &auth));
    both
}

/// The body of a REQUEST frame: route, path, the parameters in key order, the body.
fn encode_request(route: u8, path: &str, params: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut b = vec![route];
    put_lp(&mut b, path.as_bytes());
    let m: BTreeMap<&str, &str> = params.iter().copied().collect();
    put_varint(&mut b, m.len() as u64);
    for (k, v) in m {
        put_lp(&mut b, k.as_bytes());
        put_lp(&mut b, v.as_bytes());
    }
    put_lp(&mut b, body);
    b
}

/// The body of an ERROR frame as an [`Error`].
/// No frame is as long as a TLS alert record reads as: the answer of a TLS port to plain bytes.
fn tls_alert(buf: &[u8]) -> std::io::Result<()> {
    if buf.starts_with(&[0x15, 0x03]) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, crate::error::TlsAlert));
    }
    Ok(())
}

/// A connect or handshake with `at` that failed with `e`, begun at `t0` with the limit `timeout`.
fn handshake_failed(at: &str, t0: Instant, timeout: Duration, e: std::io::Error) -> Error {
    if t0.elapsed() >= timeout {
        return Error::connect(format!("{at}: the handshake timed out after {} ms", timeout.as_millis()));
    }
    Error::Connect(Cause::io_in(format!("{at}: the handshake failed"), e))
}

fn problem(body: &[u8]) -> Error {
    let mut r = Rd::new(body);
    let parsed = (|| {
        let st = r.u16()?;
        Ok::<_, Error>((st, String::from_utf8_lossy(r.lp()?).into_owned()))
    })();
    match parsed {
        Ok((st, text)) => Error::Api(Problem::from_response(st, &text)),
        Err(e) => e,
    }
}

/// The stream id is the first four bytes of what [`read_frame`] returns.
fn buf_stream(body: &[u8]) -> [u8; 4] {
    body[..4].try_into().unwrap()
}

/// `max_frame` where READY has not said another (spec `native-protocol.md` section 2).
const DEFAULT_MAX_FRAME: u32 = 1 << 20;

/// Refuses a frame longer than the connection accepts, at its header (spec section 2, "The length
/// a client accepts"): `len` is the length field. READY may carry a smaller `max_frame` than the
/// default. A CHANGE (two nodes) and the last ROWS frame of a result (a tree read's cut listings)
/// may be four times as long.
fn check_length(len: usize, opcode: u8, flags: u8, max_frame: u32) -> std::io::Result<()> {
    let long = opcode == op::CHANGE || (opcode == op::ROWS && flags & MORE == 0);
    let most = u64::from(max_frame.max(DEFAULT_MAX_FRAME)) * if long { 4 } else { 1 };
    let size = len as u64 + 4;
    if size > most {
        return Err(std::io::Error::other(format!("a frame of {size} bytes, above max_frame (at most {most} here)")));
    }
    Ok(())
}

/// One frame: opcode, flags, and the stream id followed by the body.
fn read_frame(rd: &mut dyn Read, buf: &mut Vec<u8>, max_frame: u32) -> std::io::Result<Option<(u8, u8, Vec<u8>)>> {
    loop {
        tls_alert(buf)?;
        if buf.len() >= 4 {
            let len = u32::from_be_bytes(buf[..4].try_into().unwrap()) as usize;
            if len < 6 {
                return Err(std::io::Error::other("a frame shorter than its header"));
            }
            let total = 4usize.checked_add(len).ok_or_else(|| std::io::Error::other("a frame length that overflows"))?;
            if buf.len() >= 6 {
                check_length(len, buf[4], buf[5], max_frame)?;
            }
            if buf.len() >= total {
                let f: Vec<u8> = buf.drain(..total).collect();
                return Ok(Some((f[4], f[5], f[6..].to_vec())));
            }
        }
        let mut c = [0u8; 64 << 10];
        let n = rd.read(&mut c)?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&c[..n]);
    }
}

/// One fuzz input for the decoders of what a server sends (the cargo-fuzz target `frames`
/// in `fuzz/`, and the seed and regression inputs the test suite replays): a sequence of
/// `[kind][length: u16 big-endian][body]`. An even kind is a DESCRIBE body (its layout is
/// kept, as a connection keeps it); an odd kind is a ROWS body, decoded with the layouts
/// described so far: every entry, every node's fields, key parts and JSON. A malformed body
/// is an error, never a panic.
#[doc(hidden)]
pub fn fuzz_frames(data: &[u8]) {
    let mut descs: HashMap<u64, Arc<Desc>> = HashMap::new();
    let mut rest = data;
    while rest.len() >= 3 {
        let kind = rest[0];
        let n = (u16::from_be_bytes([rest[1], rest[2]]) as usize).min(rest.len() - 3);
        let body = &rest[3..3 + n];
        rest = &rest[3 + n..];
        if kind.is_multiple_of(2) {
            if let Ok((id, d)) = describe(body) {
                if descs.len() < 64 {
                    descs.insert(id, Arc::new(d));
                }
            }
            continue;
        }
        let rows = Rows {
            frames: vec![(body.to_vec(), Arc::new(descs.clone()))],
            version: None,
            next: None,
            base: String::new(),
            applied_through: None,
            tokens: None,
            cuts: BTreeMap::new(),
        };
        for e in rows.entries() {
            if let Ok(Entry::Node(node)) = e {
                let _ = node.to_json("", true);
                let _ = node.key_parts();
                let _ = node.segment();
                let _ = node.ordinal();
                for f in &node.desc().fields {
                    let _ = (node.str(f), node.int(f), node.decimal(f), node.timestamp(f), node.date(f), node.json(f));
                }
            }
        }
        let _ = rows.to_json(false);
        let _ = rows.to_json(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// OliviaDB/oliviadb#322: a transaction under an idempotency key may be sent again after a lost
    /// connection (the server answers a repeat with the stored result); one without may not.
    #[test]
    fn a_transaction_under_a_key_is_not_a_mutating_request() {
        assert!(!Native::mutating(0x04, &[("idempotency-key", "k")]));
        assert!(Native::mutating(0x04, &[]));
        assert!(!Native::mutating(0x05, &[("idempotency-key", "k")]));
        assert!(Native::mutating(0x05, &[]));
    }

    /// A CHANGE frame of an erased data subject (spec native-protocol.md 6.2: cflags bit 2, no
    /// node, then path, type and key after `parent`) decodes as the HTTP stream's record with
    /// `"erased": true`, not as "a change without a node" (OliviaDB/oliviadb#308: every
    /// resubscribe failed at the same frame).
    #[test]
    fn an_erased_change_frame_decodes_with_its_identity() {
        let mut b = vec![4u8];
        put_lp(&mut b, b"agg_77_0");
        b.extend_from_slice(&77u64.to_be_bytes());
        b.push(3);
        b.extend_from_slice(&[0xab; 16]);
        put_lp(&mut b, b"");
        put_lp(&mut b, b"Person/P1");
        put_lp(&mut b, b"Person");
        put_lp(&mut b, br#"{"id":"P1"}"#);
        let c = Change { body: b, descs: Arc::new(HashMap::new()) };
        let j = c.to_json().unwrap();
        assert_eq!(
            (j["op"].as_str(), j["erased"].as_bool(), j["path"].as_str(), j["type"].as_str(), j["collection"].as_str()),
            (Some("delete"), Some(true), Some("Person/P1"), Some("Person"), Some("Person")),
            "{j}"
        );
        assert_eq!((&j["node_key"], &j["key"], j["position"].as_str()), (&json!({"id": "P1"}), &json!("abababababababababababababababab"), Some("agg_77_0")));
        assert!(j.get("before").is_none() && j.get("after").is_none());
    }

    /// The 0.5.2 server's erased CHANGE frame: 67 bytes, ending at `parent`, no node and no
    /// identity (OliviaDB/oliviadb#308: the 0.5.4 client failed at it with "a frame shorter than
    /// its fields"). It decodes as an erasure whose identity is unknown.
    #[test]
    fn the_old_erased_change_frame_ends_at_parent_and_means_erased() {
        for flags in [0u8, 4] {
            let mut b = vec![flags];
            put_lp(&mut b, b"agg_77_0");
            b.extend_from_slice(&77u64.to_be_bytes());
            b.push(3);
            b.extend_from_slice(&[0xab; 16]);
            put_lp(&mut b, b"");
            let j = Change { body: b, descs: Arc::new(HashMap::new()) }.to_json().unwrap();
            assert_eq!((j["op"].as_str(), j["erased"].as_bool(), j["path"].as_str()), (Some("delete"), Some(true), Some("")), "{j}");
            assert_eq!(j["position"], json!("agg_77_0"));
            assert!(j.get("before").is_none() && j.get("after").is_none());
        }
    }

    /// Refs OliviaDB/oliviadb#304: a TLS answer larger than rustls' 16 KiB received-plaintext
    /// buffer, read in small pieces, arrives whole. The reader used to feed all of one 16 KiB
    /// socket read into rustls before it drained any plaintext, so a record that completed
    /// bytes kept from the read before overflowed the buffer ("received plaintext buffer full").
    #[cfg(feature = "tls")]
    #[test]
    fn a_tls_answer_larger_than_the_plaintext_buffer_is_read_whole() {
        let ck = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let pem = std::env::temp_dir().join(format!("oliviadb-tlsread-{}.pem", std::process::id()));
        std::fs::write(&pem, ck.cert.pem()).unwrap();
        let key = rustls_pki_types::PrivateKeyDer::Pkcs8(ck.signing_key.serialize_der().into());
        let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
        let mut cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![ck.cert.der().clone()], key)
            .unwrap();
        cfg.alpn_protocols = vec![b"oliviadb/1".to_vec()];
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = format!("localhost:{}", l.local_addr().unwrap().port());
        const TOTAL: usize = 1 << 20;
        let h = std::thread::spawn(move || {
            let (mut sock, _) = l.accept().unwrap();
            let mut conn = rustls::ServerConnection::new(std::sync::Arc::new(cfg)).unwrap();
            while conn.is_handshaking() {
                conn.complete_io(&mut sock).unwrap();
            }
            let mut s = rustls::Stream::new(&mut conn, &mut sock);
            let data: Vec<u8> = (0..TOTAL).map(|i| (i % 251) as u8).collect();
            for c in data.chunks(3000) {
                s.write_all(c).unwrap();
                s.flush().unwrap();
            }
            // Keep the connection open until the client has read everything.
            let mut b = [0u8; 1];
            let _ = s.read(&mut b);
        });
        let tls = TlsOptions { ca_file: Some(pem.clone()), server_name: None };
        let (mut rd, _wr, down) = tls::connect(&addr, &tls, Duration::from_secs(10)).unwrap();
        // Let the socket fill, so that each socket read returns a full 16 KiB.
        std::thread::sleep(Duration::from_millis(300));
        let mut got = Vec::with_capacity(TOTAL);
        let mut buf = [0u8; 700];
        while got.len() < TOTAL {
            let n = rd.read(&mut buf).expect("read");
            assert!(n > 0, "closed after {} bytes", got.len());
            got.extend_from_slice(&buf[..n]);
        }
        assert!(got.iter().enumerate().all(|(i, b)| *b == (i % 251) as u8));
        let _ = down.shutdown(std::net::Shutdown::Both);
        let _ = h.join();
        let _ = std::fs::remove_file(pem);
    }

    /// A peer that takes a little a call, ignores the socket limit (as a Windows send into
    /// auto-tuned buffers can) and is slow: a plain `write_all` of a large buffer outlasts any
    /// limit; the deadline writer fails after the timeout.
    #[test]
    fn a_deadline_writer_ends_a_slow_write_at_its_timeout() {
        struct Slow(usize);
        impl Write for Slow {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                std::thread::sleep(Duration::from_millis(20));
                Ok(b.len().min(self.0))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        struct NoLimit;
        impl WriteLimit for NoLimit {
            fn set_limit(&self, _: Option<Duration>) {}
        }
        let mut w = DeadlineWriter::new(Slow(1024), NoLimit, Duration::from_millis(300));
        let t0 = Instant::now();
        let e = w.write_all(&vec![0u8; 24 << 20]).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        assert!(t0.elapsed() < Duration::from_secs(2), "took {:?}", t0.elapsed());
        let mut w = DeadlineWriter::new(Slow(1 << 20), NoLimit, Duration::from_secs(5));
        w.write_all(&vec![0u8; 100_000]).unwrap();
    }

    /// A writer that takes `ok` bytes, then fails with `kind`.
    struct Failing {
        ok: usize,
        kind: io::ErrorKind,
    }
    impl Write for Failing {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            if self.ok == 0 {
                return Err(io::Error::new(self.kind, "injected"));
            }
            let n = b.len().min(self.ok);
            self.ok -= n;
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn inner_for_write_tests() -> (Inner, Receiver<Received>, Arc<AtomicBool>) {
        let down = Arc::new(AtomicBool::new(false));
        let d = down.clone();
        let (tx, rx) = channel();
        let inner = Inner {
            at: "test".into(),
            layouts: Mutex::new(HashMap::new()),
            out: Mutex::new(Box::new(Vec::new())),
            streams: Mutex::new(Streams::default()),
            next: AtomicU32::new(3),
            shutdown: Box::new(move || d.store(true, Ordering::SeqCst)),
            keepalive_ms: AtomicU64::new(0),
            max_frame: 1 << 20,
            max_streams: 8,
            change_started: false,
            ready: Ready::default(),
            credit: false,
            slots: Condvar::new(),
            token: Default::default(),
        };
        inner.streams.lock().unwrap().open.insert(1, Tx { tx: channel().0, bound: None });
        inner.streams.lock().unwrap().open.insert(3, Tx { tx, bound: None });
        (inner, rx, down)
    }

    /// Any write error ends the connection, whatever the kind and the byte count
    /// (OliviaDB/oliviadb-rust#4): no bytes then a timeout, a partial frame then a timeout, and
    /// WouldBlock (a Windows send timeout may surface as it). The caller sees the kind unchanged.
    #[test]
    fn any_write_error_ends_the_connection() {
        for (ok, kind) in [
            (0, io::ErrorKind::TimedOut),
            (10, io::ErrorKind::TimedOut),
            (0, io::ErrorKind::WouldBlock),
            (10, io::ErrorKind::WouldBlock),
            (0, io::ErrorKind::Other),
        ] {
            let (inner, rx, down) = inner_for_write_tests();
            let e = write_or_end(&mut Failing { ok, kind }, &[7u8; 100], &inner, 1).unwrap_err();
            assert_eq!(e.kind(), kind);
            assert!(inner.streams.lock().unwrap().closed.is_some(), "{ok} bytes then {kind:?}");
            assert!(down.load(Ordering::SeqCst));
            assert!(matches!(rx.try_recv(), Ok(Received::Closed(_))), "a request in flight is told");
        }
        let (inner, _rx, down) = inner_for_write_tests();
        write_or_end(&mut Failing { ok: 1000, kind: io::ErrorKind::TimedOut }, &[7u8; 100], &inner, 1).unwrap();
        assert!(inner.streams.lock().unwrap().closed.is_none() && !down.load(Ordering::SeqCst));
    }

    #[test]
    fn a_deadline_writer_sets_the_limit_to_what_is_left() {
        use std::cell::RefCell;
        struct Rec(RefCell<Vec<Duration>>);
        impl WriteLimit for &Rec {
            fn set_limit(&self, d: Option<Duration>) {
                self.0.borrow_mut().push(d.unwrap());
            }
        }
        let rec = Rec(RefCell::new(vec![]));
        let mut w = DeadlineWriter::new(Vec::new(), &rec, Duration::from_secs(10));
        w.write_all(&vec![1u8; WRITE_CHUNK * 3 + 1]).unwrap();
        let v = rec.0.borrow();
        assert_eq!(v.len(), 4);
        assert!(v.iter().all(|d| *d <= Duration::from_secs(10) && !d.is_zero()));
    }

    fn field(number: u32, ty: Type, tail: bool, offset: usize, length: usize, shown: u8) -> Field {
        Field { number, name: format!("f{number}"), type_text: String::new(), ty, tail, offset, length, scale: 0, shown, case: None, presence: None }
    }

    /// Spec native-protocol.md section 6.3: fixed strings arrive as a length and their bytes
    /// without trailing pad blanks; the other fields and the tail are where the trimmed
    /// strings leave them.
    #[test]
    fn trimmed_fixed_strings_read_as_their_text() {
        let fields = vec![
            field(1, Type::String, false, 0, 6, 1),
            field(2, Type::Int { signed: true }, false, 6, 4, 1),
            field(3, Type::String, false, 10, 6, 0),
            field(4, Type::Text, true, 0, 0, 1),
        ];
        let desc = Arc::new(Desc {
            layout: String::new(),
            type_path: "A".into(),
            bucket: 0,
            ordinal: false,
            key: vec![],
            fixed: 16,
            strs: vec![(0, 6), (10, 6)],
            fields,
            defaults: vec![],
            children: HashMap::new(),
        });
        // "ab" (stored "ab    "), the int -2, a hidden string (length 0), the text "xyz".
        let data = [&[2, b'a', b'b'][..], &(-2i32).to_be_bytes(), &[0], &[3, b'x', b'y', b'z']].concat();
        let trim = trimmed(&desc, &data).unwrap();
        let n = Node { desc: desc.clone(), depth: 0, key: &[], data: &data, trim, masks: vec![], lists: None, hit: None, parent: None, score: None };
        assert_eq!(n.str(&desc.fields[0]), Some("ab"));
        assert_eq!(n.int(&desc.fields[1]), Some(-2));
        assert_eq!(n.str(&desc.fields[2]), None);
        assert_eq!(n.str(&desc.fields[3]), Some("xyz"));
        // P13: a length above n, a value cut inside the fixed area.
        assert!(trimmed(&desc, &[7, b'a']).is_err());
        assert!(trimmed(&desc, &[2, b'a', b'b', 0, 0]).is_err());
    }

    /// Spec native-protocol.md section 5, `presence`: layout bytes by hand, a string(2) at 0, an
    /// int8 at 2 (optional, bit 0) and the presence byte at 3. A clear bit shows as null in JSON
    /// and as `None` in the accessors, whatever the slot holds; a set bit shows the value (an
    /// empty string and a zero are values).
    #[test]
    fn a_clear_presence_bit_is_null() {
        let mut f2 = field(2, Type::Int { signed: true }, false, 2, 1, 1);
        f2.presence = Some((3, 0));
        let mut f3 = field(3, Type::Int { signed: true }, false, 4, 1, 1);
        f3.presence = Some((3, 1));
        let fields = vec![field(1, Type::String, false, 0, 2, 1), f2, f3];
        let desc = Arc::new(Desc {
            layout: String::new(),
            type_path: "A".into(),
            bucket: 0,
            ordinal: false,
            key: vec![],
            fixed: 4,
            strs: vec![],
            fields,
            defaults: vec![],
            children: HashMap::new(),
        });
        let node = |data: &'static [u8]| Node {
            desc: desc.clone(),
            depth: 0,
            key: &[],
            data,
            trim: vec![],
            masks: vec![],
            lists: None,
            hit: None,
            parent: None,
            score: None,
        };
        let f = |i: usize| desc.fields[i].clone();
        // Both present: 7 and 0.
        let n = node(&[b'a', b' ', 7, 0b11, 0]);
        assert_eq!((n.json(&f(1)), n.json(&f(2))), (Some(json!(7)), Some(json!(0))));
        // The first absent (its slot holds 0x55, which is not shown), the second present.
        let n = node(&[b'a', b' ', 0x55, 0b10, 0]);
        assert_eq!((n.json(&f(1)), n.int(&f(1)), n.json(&f(2))), (Some(Value::Null), None, Some(json!(0))));
        // A required field is never null, and a hidden one is not shown at all.
        assert_eq!(n.json(&f(0)), Some(json!("a")));
    }

    /// The fuzz target's seed (fuzz/seeds/frames) is a well-formed DESCRIBE and ROWS pair, so
    /// the fuzzer starts from inputs that reach the node decoders.
    #[test]
    fn the_fuzz_seed_decodes_to_a_node() {
        let seed = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../fuzz/seeds/frames/describe-rows")).unwrap();
        let n = u16::from_be_bytes([seed[1], seed[2]]) as usize;
        let (id, d) = describe(&seed[3..3 + n]).unwrap();
        let rest = &seed[3 + n..];
        let m = u16::from_be_bytes([rest[1], rest[2]]) as usize;
        let descs: Descs = Arc::new(HashMap::from([(id, Arc::new(d))]));
        let rows = Rows {
            frames: vec![(rest[3..3 + m].to_vec(), descs)],
            version: None,
            next: None,
            base: String::new(),
            applied_through: None,
            tokens: None,
            cuts: BTreeMap::new(),
        };
        let nodes: Vec<_> = rows.entries().map(|e| e.unwrap()).collect();
        assert_eq!(nodes.len(), 1);
        let Entry::Node(node) = &nodes[0] else { panic!("a path-only entry") };
        let name = node.desc().field("name").unwrap();
        assert_eq!(node.str(&name), Some("Ann"));
        assert_eq!(node.key_parts().unwrap().len(), 1);
    }

    /// Malformed DESCRIBE and ROWS frames must return an error, never panic:
    /// - presence bit >= 8 (spec native-protocol.md section 5, schema.md 4.1: bit in 0..8)
    /// - field offset + length or presence offset + 1 overflowing usize
    /// - fixed-string trimmed offsets / lengths / fixed_len overflowing usize
    /// - packed decimal wider than i128, decimal scale outside u8
    /// - extreme date days (i64::MAX) in civil()
    /// - format-2 key parts: integer > 16 bytes, negative i128::MIN, huge bytes(n)
    #[test]
    fn malformed_frames_are_errors_never_panics() {
        let mut seed = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../fuzz/seeds/frames/describe-rows")).unwrap();
        let n = u16::from_be_bytes([seed[1], seed[2]]) as usize;
        let desc_body = seed[3..3 + n].to_vec();
        let rows_chunk = seed[3 + n..].to_vec();

        // 1. Presence bit >= 8 (reproduces the shift-right overflow at absent()).
        let mut bad_presence = desc_body.clone();
        put_varint(&mut bad_presence, 1); // 1 presence entry
        put_varint(&mut bad_presence, 1); // field number 1
        put_varint(&mut bad_presence, 0); // byte offset 0
        bad_presence.push(8); // bit 8 (invalid; valid bits are 0..8)
        assert!(describe(&bad_presence).is_err(), "presence bit >= 8 must be rejected");
        let mut input = vec![0u8];
        input.extend_from_slice(&(bad_presence.len() as u16).to_be_bytes());
        input.extend_from_slice(&bad_presence);
        input.extend_from_slice(&rows_chunk);
        fuzz_frames(&input);

        // Even if a Field carries bit >= 8 directly, absent() must not panic.
        let mut f_bad_bit = field(1, Type::Int { signed: true }, false, 0, 1, 1);
        f_bad_bit.presence = Some((0, 8));
        let desc_min = Arc::new(Desc {
            layout: String::new(),
            type_path: "A".into(),
            bucket: 0,
            ordinal: false,
            key: vec![],
            fixed: 1,
            strs: vec![],
            fields: vec![f_bad_bit.clone()],
            defaults: vec![],
            children: HashMap::new(),
        });
        let n_min = Node { desc: desc_min, depth: 0, key: &[], data: &[0xff], trim: vec![], masks: vec![], lists: None, hit: None, parent: None, score: None };
        assert!(n_min.absent(&f_bad_bit));

        // 2. Field offset + length overflow and string(0) wire_at(usize::MAX) overflow.
        let mut f_ovf = field(1, Type::Int { signed: true }, false, usize::MAX, 1, 1);
        f_ovf.presence = Some((usize::MAX, 0));
        let desc_ovf = Arc::new(Desc {
            layout: String::new(),
            type_path: "A".into(),
            bucket: 0,
            ordinal: false,
            key: vec![],
            fixed: 0,
            strs: vec![(0, 0)],
            fields: vec![field(2, Type::String, false, 0, 0, 1), f_ovf.clone()],
            defaults: vec![],
            children: HashMap::new(),
        });
        let trim = trimmed(&desc_ovf, &[0]).unwrap();
        let n_ovf = Node { desc: desc_ovf, depth: 0, key: &[], data: &[0], trim, masks: vec![], lists: None, hit: None, parent: None, score: None };
        assert_eq!(n_ovf.span(usize::MAX, 1), None);
        assert_eq!(n_ovf.int(&f_ovf), None);

        // 3. trimmed() overflows: string(0) followed by offset usize::MAX, and fixed = usize::MAX.
        let desc_trim_ovf = Desc {
            layout: String::new(),
            type_path: "A".into(),
            bucket: 0,
            ordinal: false,
            key: vec![],
            fixed: usize::MAX,
            strs: vec![(0, 0), (usize::MAX, 0)],
            fields: vec![],
            defaults: vec![],
            children: HashMap::new(),
        };
        assert!(trimmed(&desc_trim_ovf, &[0, 0]).is_err());

        let desc_fixed_ovf = Desc {
            layout: String::new(),
            type_path: "A".into(),
            bucket: 0,
            ordinal: false,
            key: vec![],
            fixed: usize::MAX,
            strs: vec![(0, 0)],
            fields: vec![],
            defaults: vec![],
            children: HashMap::new(),
        };
        assert!(trimmed(&desc_fixed_ovf, &[0]).is_err());

        // 4. packed() with > 38 digits (overflows i128) and decimal with huge scale.
        let mut huge_packed = vec![0x99; 20];
        huge_packed.push(0x9C);
        assert_eq!(packed(&huge_packed), None);
        assert!(parse_type("decimal(18,4294967295)").is_err());

        // 5. Extreme date value (i64::MAX) in civil() / date_text().
        let _ = date_text(i64::MAX);
        let _ = date_text(i64::MIN);

        // 6. Format-2 key_part edge cases: negative i128::MIN, integer > 16 bytes, huge bytes(n).
        let mut p = 0;
        let mut neg_min = vec![0x70]; // 0x80 - 16
        neg_min.push(!0x80);
        neg_min.extend_from_slice(&[!0x00; 15]);
        assert_eq!(key_part(&neg_min, &mut p, &Type::Int { signed: true }, false).unwrap(), KeyValue::Int(i128::MIN));

        let mut p = 0;
        let too_wide = vec![0x91; 20]; // 0x80 + 17 bytes
        assert!(key_part(&too_wide, &mut p, &Type::Int { signed: true }, false).is_err());

        let mut p = 0;
        assert!(key_part(&[], &mut p, &Type::Bytes(usize::MAX), false).is_err());

        // Keep seed used so clippy is happy.
        seed.clear();
    }

    // ---- the byte-level vectors of the specification (conformance/native-frames.json,
    // OliviaDB/oliviadb#437): bytes written from the specification by an encoder of its own ----

    fn vectors() -> Value {
        let v: Value = serde_json::from_str(include_str!("../tests/conformance/native-frames.json")).unwrap();
        assert_eq!(v["version"], 1, "a conformance version this client does not know");
        v
    }

    fn unhex(v: &Value) -> Vec<u8> {
        let s = v.as_str().unwrap();
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    fn message(name: &str) -> (Vec<u8>, Value) {
        let v = vectors();
        let m = v["messages"].as_array().unwrap().iter().find(|m| m["name"] == name).unwrap_or_else(|| panic!("no vector {name}")).clone();
        (unhex(&m["body"]), m["entries"].clone())
    }

    fn vector_descs() -> Descs {
        let (body, _) = message("describe");
        let (id, d) = describe(&body).unwrap();
        Arc::new(HashMap::from([(id, Arc::new(d))]))
    }

    fn vector_rows(name: &str) -> Rows {
        let (body, _) = message(name);
        Rows {
            frames: vec![(body, vector_descs())],
            version: None,
            next: None,
            base: String::new(),
            applied_through: None,
            tokens: None,
            cuts: BTreeMap::new(),
        }
    }

    /// Everything a caller can ask of an answer of one DESCRIBE and one ROWS body.
    fn read_answer(describe_body: Vec<u8>, rows_body: Vec<u8>) -> Result<()> {
        let (id, d) = describe(&describe_body)?;
        let descs: Descs = Arc::new(HashMap::from([(id, Arc::new(d))]));
        let rows = Rows {
            frames: vec![(rows_body, descs)],
            version: None,
            next: None,
            base: String::new(),
            applied_through: None,
            tokens: None,
            cuts: BTreeMap::new(),
        };
        for node in rows.nodes() {
            let node = node?;
            node.key_parts()?;
            let _ = (node.segment(), node.ordinal(), node.to_json("", true)?);
            for f in &node.desc().fields {
                let _ = (node.str(f), node.int(f), node.decimal(f), node.timestamp(f), node.date(f), node.json(f));
            }
        }
        Ok(())
    }

    /// Spec conformance/native-refusals.json (native-protocol.md section 5, "What a client
    /// refuses"): read, or refused as a protocol error and with no other error
    /// (OliviaDB/oliviadb#967).
    #[test]
    fn what_is_read_and_what_is_refused_conforms_to_the_cases() {
        let file: Value = serde_json::from_str(include_str!("../tests/conformance/native-refusals.json")).unwrap();
        let mut wrong = vec![];
        for c in file["cases"].as_array().unwrap() {
            let name = c["name"].as_str().unwrap();
            let got = std::panic::catch_unwind(|| read_answer(unhex(&c["describe"]), unhex(&c["rows"])));
            match (c["outcome"].as_str().unwrap(), got) {
                ("read", Ok(Ok(()))) | ("refused", Ok(Err(Error::Decode(_)))) => {}
                (want, Ok(r)) => wrong.push(format!("{name}: {want}, got {r:?}")),
                (want, Err(_)) => wrong.push(format!("{name}: {want}, got a panic")),
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn varints_and_frames_conform_to_the_vectors() {
        let v = vectors();
        for c in v["varints"].as_array().unwrap() {
            let (value, bytes): (u64, Vec<u8>) = (c["value"].as_str().unwrap().parse().unwrap(), unhex(&c["hex"]));
            let mut out = vec![];
            put_varint(&mut out, value);
            assert_eq!(out, bytes, "{c}");
            let mut r = Rd::new(&bytes);
            assert_eq!(r.varint().unwrap(), value, "{c}");
            assert!(r.done(), "{c}");
        }
        for c in v["frames"].as_array().unwrap().iter().chain(v["messages"].as_array().unwrap()) {
            let (op, flags, stream) = (c["op"].as_u64().unwrap() as u8, c["flags"].as_u64().unwrap() as u8, c["stream"].as_u64().unwrap() as u32);
            let (body, bytes) = (unhex(&c["body"]), unhex(&c["bytes"]));
            // The frame reader splits the bytes as the vectors say.
            let mut buf = vec![];
            let (rop, rflags, rest) = read_frame(&mut &bytes[..], &mut buf, DEFAULT_MAX_FRAME).unwrap().unwrap();
            assert_eq!((rop, rflags, u32::from_be_bytes(buf_stream(&rest)), &rest[4..]), (op, flags, stream, &body[..]), "{}", c["name"]);
            // The frame writer (it never sets a flag) writes them.
            if flags == 0 {
                assert_eq!(frame(op, stream, &body), bytes, "{}", c["name"]);
            }
        }
        // A request is written as the vector says.
        let (body, _) = message("request-get");
        assert_eq!(encode_request(0x01, "Account/A1", &[("limit", "2")], b""), body);
        let (body, _) = message("request-txn");
        assert_eq!(encode_request(0x04, "", &[], b"{}"), body);
        // An ERROR body is read as the HTTP problem it carries.
        let (body, _) = message("error-404");
        assert!(matches!(problem(&body), Error::Api(p) if p.status == 404), "an error 404");
    }

    #[test]
    fn descriptors_conform_to_the_vectors() {
        for (name, id, presence) in [("describe", 1u64, false), ("describe-with-presence", 2, true)] {
            let (body, entries) = message(name);
            let (got, d) = describe(&body).unwrap();
            assert_eq!(got, id, "{name}");
            let layout: String = (0..32).map(|b| format!("{b:02x}")).collect();
            assert_eq!(entries[1][1].as_str().unwrap(), layout, "{name}: the vector's layout bytes are 00 01 .. 1f");
            assert_eq!((d.layout.as_str(), d.type_path.as_str()), (format!("sha256:{layout}").as_str(), "Account"), "{name}");
            assert_eq!(d.key.iter().map(|k| k.0.as_str()).collect::<Vec<_>>(), ["id"], "{name}");
            let f: Vec<_> =
                d.fields.iter().map(|f| (f.number, f.name.as_str(), f.type_text.as_str(), f.tail, f.offset, f.length, f.scale, f.shown, f.presence)).collect();
            assert_eq!(
                f,
                [
                    (1, "name", "string(4)", false, 0, 4, 0, 1, None),
                    (2, "ssn", "string(4)", false, 4, 4, 0, 2, None),
                    (3, "balance", "decimal(18,2)", false, 8, 10, 2, 1, presence.then_some((18, 0))),
                ],
                "{name}"
            );
        }
    }

    #[test]
    fn rows_conform_to_the_vectors() {
        let key = |n: &str| unhex(&serde_json::json!(n));
        // The first frame: base present (bit 2), one node.
        let r = vector_rows("rows-first");
        let (_, f, v, next, base, async_, tokens, cuts) = Rows::head(&r.frames[0].0).unwrap();
        assert_eq!((f, v, next, base.as_deref(), async_, tokens, cuts.len()), (0x04, None, None, Some(""), None, None, 0));
        let nodes: Vec<_> = r.nodes().map(|n| n.unwrap()).collect();
        assert_eq!(nodes.len(), 1);
        let (n, d) = (&nodes[0], nodes[0].desc());
        assert_eq!((n.depth, n.key), (0, key("010041310001").as_slice()));
        assert_eq!(n.str(&d.field("name").unwrap()), Some("Ann"));
        assert_eq!(n.decimal(&d.field("balance").unwrap()), Some((1234567, 2)));
        assert_eq!(n.key_parts().unwrap(), vec![KeyValue::Str("A1".into())]);
        // The last frame: version, next and cuts (bits 0, 1, 5); a node with lists and masks.
        let r = vector_rows("rows-last");
        let (_, f, v, next, base, _, _, cuts) = Rows::head(&r.frames[0].0).unwrap();
        assert_eq!((f, v, next.as_deref(), base), (0x23, Some(100), Some("A2"), None));
        assert_eq!(cuts, BTreeMap::from([("Account/A1/Entry".to_string(), "7".to_string())]));
        let nodes: Vec<_> = r.nodes().map(|n| n.unwrap()).collect();
        assert_eq!(nodes[0].lists, Some(vec!["Entry".to_string()]));
        assert_eq!(nodes[0].json(&nodes[0].desc().field("ssn").unwrap()), Some(serde_json::json!("***")));
        // SEARCH: tokens (bit 4); parent and score on the node (1.5 is 0x3fc00000).
        let r = vector_rows("rows-search");
        assert_eq!(Rows::head(&r.frames[0].0).unwrap().6, Some(42));
        let nodes: Vec<_> = r.nodes().map(|n| n.unwrap()).collect();
        assert_eq!((nodes[0].parent, nodes[0].score), (Some("Account/A1"), Some(1.5)));
        // LOOKUP: async state (bit 3), a node with a hit, then an entry without a node.
        let r = vector_rows("rows-lookup");
        assert_eq!(Rows::head(&r.frames[0].0).unwrap().5, Some((55, true)));
        let entries: Vec<_> = r.entries().map(|e| e.unwrap()).collect();
        assert_eq!(entries.len(), 2);
        assert!(matches!(&entries[0], Entry::Node(n) if n.hit == Some("Account/A1/Entry/1")));
        assert!(matches!(&entries[1], Entry::Paths("Account/A9", "Account/A9/Entry/2")));
    }

    #[test]
    fn changes_conform_to_the_vectors() {
        let id = "a0a1a2a3a4a5a6a7a8a9aaabacadaeaf";
        for (name, position, op, version, sides) in [("change-insert", "p1", "insert", 7, (false, true)), ("change-replace", "p2", "replace", 8, (true, true))]
        {
            let (body, _) = message(name);
            let j = Change { body, descs: vector_descs() }.to_json().unwrap();
            assert_eq!(
                (j["position"].as_str(), j["op"].as_str(), j["key"].as_str(), &j["version"]),
                (Some(position), Some(op), Some(id), &serde_json::json!(version)),
                "{name}: {j}"
            );
            assert_eq!((j.get("before").is_some(), j.get("after").is_some()), sides, "{name}: {j}");
            assert_eq!(j["after"]["name"], "Ann", "{name}: {j}");
        }
        let (body, _) = message("change-erased");
        let j = Change { body, descs: vector_descs() }.to_json().unwrap();
        assert_eq!(
            (j["erased"].as_bool(), j["op"].as_str(), j["path"].as_str(), j["type"].as_str(), &j["node_key"]),
            (Some(true), Some("delete"), Some("Account/A1"), Some("Account"), &serde_json::json!({"id": "A1"})),
            "{j}"
        );
    }
}

#[cfg(test)]
mod jitter_tests {
    #[test]
    fn a_busy_pause_is_drawn_from_its_upper_half() {
        let pause = std::time::Duration::from_millis(200);
        let drawn: Vec<_> = (0..200).map(|_| super::jittered(pause)).collect();
        assert!(drawn.iter().all(|d| *d >= pause / 2 && *d <= pause), "{drawn:?}");
        assert!(drawn.iter().any(|d| *d != drawn[0]), "not one value for all callers");
    }
}
