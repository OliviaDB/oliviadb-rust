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
//! conflicts is [`Error::SchemaMismatch`] naming it, never decoded by guess.

use crate::error::{Error, Problem, Result};
use crate::native::Native;
use crate::num::Version;
use crate::typed::{enc, Transport};
use serde_json::{json, Map, Value};
use std::fmt;
use std::marker::PhantomData;

// ---- values ----

/// An exact decimal: `unscaled × 10^-scale` (`decimal(p,s)` of the schema).
#[derive(Debug, Clone, Copy, Default)]
pub struct Decimal {
    pub unscaled: i128,
    pub scale: u32,
}

impl Decimal {
    pub fn new(unscaled: i128, scale: u32) -> Decimal {
        Decimal { unscaled, scale }
    }

    fn at(&self, scale: u32) -> Option<i128> {
        self.unscaled.checked_mul(10i128.checked_pow(scale.checked_sub(self.scale)?)?)
    }
}

impl PartialEq for Decimal {
    fn eq(&self, o: &Decimal) -> bool {
        let s = self.scale.max(o.scale);
        self.at(s) == o.at(s)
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
        let (i, f) = t.split_once('.').unwrap_or((t, ""));
        if (i.is_empty() && f.is_empty()) || !i.bytes().chain(f.bytes()).all(|c| c.is_ascii_digit()) {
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
    pub days: i64,
}

/// An instant in UTC (`timestamp`): microseconds since 1970-01-01T00:00:00Z.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Timestamp {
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

impl Date {
    pub fn ymd(y: i64, m: u32, d: u32) -> Date {
        Date { days: days_from_civil(y, m as i64, d as i64) }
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
        if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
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

impl std::str::FromStr for Timestamp {
    type Err = Error;
    /// `YYYY-MM-DDTHH:MM:SS[.f{1,6}]Z` (the form the network API shows; it writes six digits).
    fn from_str(s: &str) -> Result<Timestamp> {
        let bad = || Error::Decode(format!("timestamp {s:?}"));
        let t = s.strip_suffix('Z').ok_or_else(bad)?;
        let (d, tm) = t.split_once('T').ok_or_else(bad)?;
        let date: Date = d.parse().map_err(|_| bad())?;
        let (hms, frac) = tm.split_once('.').unwrap_or((tm, ""));
        let p: Vec<i64> = hms.split(':').map(|x| x.parse::<i64>()).collect::<std::result::Result<_, _>>().map_err(|_| bad())?;
        if p.len() != 3 || frac.len() > 6 || !frac.bytes().all(|c| c.is_ascii_digit()) {
            return Err(bad());
        }
        let us = if frac.is_empty() { 0 } else { format!("{frac:0<6}").parse::<i64>().map_err(|_| bad())? };
        Ok(Timestamp { micros: ((date.days * 86400 + p[0] * 3600 + p[1] * 60 + p[2]) * 1_000_000) + us })
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&crate::native::timestamp_text(self.micros))
    }
}

/// A reference field (`ref T`): the target's levels below where the reference starts, as the
/// network API shows them (`""`: none).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Ref<T> {
    pub text: String,
    _t: PhantomData<T>,
}

impl<T> Ref<T> {
    pub fn new(text: impl Into<String>) -> Ref<T> {
        Ref { text: text.into(), _t: PhantomData }
    }
    pub fn is_none(&self) -> bool {
        self.text.is_empty()
    }
}

/// A value of a field or key part, to and from the network API's JSON form.
pub trait Val: Sized {
    fn from_json(v: &Value) -> Option<Self>;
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
        v.as_str().map(Ref::new)
    }
    fn to_json(&self) -> Value {
        json!(self.text)
    }
}

// ---- decoding ----

/// A node of an answer in the network API's node form (`path`, `type`, `key`, `fields`,
/// `layout`, and `children` in a tree), which generated models decode.
pub struct Raw<'a> {
    pub v: &'a Value,
    /// Where the fields of a writer layout the generated code does not know come from (the
    /// connection's descriptors, or `GET /v1/layouts/{id}` over HTTP); none: such a node is a
    /// [`Error::SchemaMismatch`].
    pub layouts: Option<&'a dyn LayoutSource>,
}

/// The fields of writer layouts by id: (number, name, type text) each.
pub trait LayoutSource {
    fn layout_fields(&self, id: &str) -> Result<Option<crate::native::LayoutFields>>;
}

impl LayoutSource for Native {
    fn layout_fields(&self, id: &str) -> Result<Option<crate::native::LayoutFields>> {
        Ok(Native::layout_fields(self, id))
    }
}

/// The value a field has in a version written before the field existed (`spec/schema.md` 4.5),
/// by its type as descriptors write it: an empty string, zero, false, the first member of an
/// enum, 1970-01-01 for a date and 1970-01-01T00:00:00Z for a timestamp, bytes of zeros, an
/// empty reference; the network API's JSON form of each.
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
/// the same type, an enum the model's widens (every member, name and stored value, still there),
/// or a reference (its value is the target's path either way).
pub fn compatible(written: &str, model: &str) -> bool {
    if written == model {
        return true;
    }
    let (Ok(w), Ok(m)) = (serde_json::from_str::<Value>(written), serde_json::from_str::<Value>(model)) else { return false };
    if let (Some(we), Some(me)) = (w.get("enum").and_then(|x| x.as_array()), m.get("enum").and_then(|x| x.as_array())) {
        return we.iter().all(|a| me.iter().any(|b| a["name"] == b["name"] && a["value"] == b["value"]));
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
    pub fn adapt(&self, type_path: &str, layout: &str, fields: &[(u32, &str, &str)]) -> Result<Option<Value>> {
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
                        out.insert(name.to_string(), x.clone());
                    }
                }
                None => {
                    let x = had.and_then(|h| h.get(name)).cloned().unwrap_or_else(|| default_of(ty));
                    out.insert(name.to_string(), x);
                }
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

    /// A text field's raw value (a variant's discriminator).
    pub fn text(&self, name: &str) -> Result<String> {
        self.field(name)
    }

    /// Whether the node came from a tree read (its children are filled).
    pub fn is_tree(&self) -> bool {
        self.v.get("children").is_some()
    }

    /// The children of one type, decoded: empty in a node read.
    pub fn children<M: Model>(&self, type_name: &str) -> Result<Vec<M>> {
        match self.v.get("children").and_then(|c| c.get(type_name)).and_then(|c| c.as_array()) {
            None => Ok(vec![]),
            Some(a) => a.iter().map(|v| M::from_raw(&self.sub(v))).collect(),
        }
    }
}

/// A generated model of a node type.
pub trait Model: Sized {
    /// The type path (`Customer/Account`).
    const TYPE: &'static str;
    /// The layout id (`sha256:...`) of the type in the schema the code was generated from.
    const LAYOUT: &'static str;
    /// The model's fields as (number, name, type text): how a node written with another layout
    /// of the type is read ([`Raw::adapt`]).
    const FIELDS: &'static [(u32, &'static str, &'static str)];
    /// The model of a node (checked with [`Raw::check`] first).
    fn decode(r: &Raw) -> Result<Self>;
    /// The node's fields, as a write would give them (for `update_checked`).
    fn to_fields(&self) -> Map<String, Value>;
    fn from_raw(r: &Raw) -> Result<Self> {
        match r.adapt(Self::TYPE, Self::LAYOUT, Self::FIELDS)? {
            None => Self::decode(r),
            Some(v) => Self::decode(&r.sub(&v)),
        }
    }
}

/// A value of one of several node types, told apart by `type` (search hits).
pub trait AnyModel: Sized {
    fn from_any(r: &Raw) -> Result<Self>;
}

// ---- paths ----

/// A path of the network API, built level by level; key parts are percent-encoded and joined
/// by `,`, a twin's ordinal follows `~` (`spec/path-keys.md`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Path(String);

impl Path {
    pub fn root(aggregate: &str) -> Path {
        Path(enc(aggregate))
    }
    /// A node's level: its key parts.
    pub fn key<I, S>(mut self, parts: I) -> Path
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let p: Vec<String> = parts.into_iter().map(|s| enc(s.as_ref())).collect();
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
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A key part's text for a path: `key_part(&x)` for any [`Val`].
pub fn key_part<T: Val>(v: &T) -> String {
    v.key_text()
}

/// A generated path to one node.
pub trait NodePath {
    type Model: Model;
    fn path(&self) -> Path;
}

/// A generated path to the nodes of one type under one parent (or the roots).
pub trait CollPath {
    type Model: Model;
    /// What an insert takes.
    type New: NewNode;
    fn path(&self) -> Path;
}

/// What an update of a node may change (generated per node type and profile).
pub trait Patch {
    /// `fields` (values set) and `add` (numbers added).
    fn body(&self) -> (Map<String, Value>, Map<String, Value>);
}

/// A new node: its level (key parts) and its fields.
pub trait NewNode {
    /// The new node's level, encoded; `None` for an unkeyed type (the server adds a twin).
    fn level(&self) -> Option<String>;
    fn fields(&self) -> Map<String, Value>;
}

/// Grants: the generated code implements these on a path only when the profile it was
/// generated for grants the operation (all of them without `--profile`), so that an operation
/// the profile does not grant does not compile.
pub trait CanGet: NodePath {}
pub trait CanTree: NodePath {}
pub trait CanUpdate: NodePath {
    type Patch: Patch;
}
pub trait CanDelete: NodePath {}
pub trait CanList: CollPath {}
pub trait CanInsert: CollPath {}

// ---- the connection ----

/// What requests go through: an HTTP transport (with its failover and retries) or a native
/// protocol connection.
pub enum Conn {
    Http(Box<dyn Transport + Send + Sync>),
    Native(Native),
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

fn api(status: u16, body: &Value) -> Error {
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
    fn http(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let Conn::Http(t) = self else { unreachable!() };
        let b = body.map(|v| v.to_string());
        let (st, text) = t.send(method, path, b.as_deref())?;
        crate::typed::decode(method, path, st, &text)
    }

    /// A node, tree or listing as the network API's JSON (rows given in that form).
    fn read(&self, path: &Path, params: &[(&str, String)], listing: bool) -> Result<Value> {
        match self {
            Conn::Http(_) => self.http("GET", &format!("/v1/aggregates/{path}{}", query(params)), None),
            Conn::Native(n) => {
                let p: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
                n.get(path.as_str(), &p)?.to_json(listing)
            }
        }
    }

    fn write(&self, method: &str, path: &Path, body: &Value) -> Result<Value> {
        match self {
            Conn::Http(_) => self.http(method, &format!("/v1/aggregates/{path}"), Some(body)),
            Conn::Native(n) => match n.write(method, path.as_str(), body)? {
                (st, v) if (200..300).contains(&st) => Ok(v),
                (st, v) => Err(api(st, &v)),
            },
        }
    }

    fn txn(&self, body: &Value) -> Result<Value> {
        match self {
            Conn::Http(_) => self.http("POST", "/v1/txn", Some(body)),
            Conn::Native(n) => match n.txn(body)? {
                (st, v) if (200..300).contains(&st) => Ok(v),
                (st, v) => Err(api(st, &v)),
            },
        }
    }

    /// A lookup's results as (indexed path, record path, root node in JSON form).
    fn lookup(&self, index: &str, key: &str) -> Result<Vec<(String, String, Option<Value>)>> {
        match self {
            Conn::Http(_) => {
                let v = self.http("GET", &format!("/v1/lookup/{}{}", enc(index), query(&[("key", key.to_string())])), None)?;
                Ok(v["results"]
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
                    .unwrap_or_default())
            }
            Conn::Native(n) => {
                let rows = n.lookup(index, &[("key", key)])?;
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
                Ok(out)
            }
        }
    }

    fn search(&self, aggregate: &str, body: &Value) -> Result<Vec<(Value, f64)>> {
        match self {
            Conn::Http(_) => {
                let v = self.http("POST", &format!("/v1/search/{}", enc(aggregate)), Some(body))?;
                Ok(v["results"].as_array().map(|a| a.iter().map(|h| (h.clone(), h["score"].as_f64().unwrap_or(0.0))).collect()).unwrap_or_default())
            }
            Conn::Native(n) => {
                let rows = n.search(aggregate, body)?;
                let mut out = vec![];
                for node in rows.nodes() {
                    let node = node?;
                    let parent = node.parent.unwrap_or("").to_string();
                    out.push((Value::Object(node.to_json(&parent, true)?), node.score.unwrap_or(0.0) as f64));
                }
                Ok(out)
            }
        }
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
pub struct Db {
    conn: Conn,
    /// Writer layouts read over HTTP (`GET /v1/layouts/{id}`), by id.
    layouts: std::sync::RwLock<std::collections::HashMap<String, crate::native::LayoutFields>>,
}

impl LayoutSource for Db {
    fn layout_fields(&self, id: &str) -> Result<Option<crate::native::LayoutFields>> {
        match &self.conn {
            Conn::Native(n) => Ok(n.layout_fields(id)),
            Conn::Http(_) => {
                if let Some(f) = self.layouts.read().unwrap().get(id) {
                    return Ok(Some(f.clone()));
                }
                let v = match self.conn.http("GET", &format!("/v1/layouts/{}", enc(id)), None) {
                    Ok(v) => v,
                    Err(e) if e.status() == Some(404) => return Ok(None),
                    Err(e) => return Err(e),
                };
                let f: Vec<(u32, String, String)> = v["fields"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|x| {
                                (
                                    x["number"].as_u64().unwrap_or(0) as u32,
                                    x["name"].as_str().unwrap_or("").to_string(),
                                    x["type"].as_str().unwrap_or("").to_string(),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let f = std::sync::Arc::new(f);
                self.layouts.write().unwrap().insert(id.to_string(), f.clone());
                Ok(Some(f))
            }
        }
    }
}

impl Db {
    pub fn new(c: impl Into<Conn>) -> Db {
        Db { conn: c.into(), layouts: Default::default() }
    }

    pub fn conn(&self) -> &Conn {
        &self.conn
    }

    /// Read a node (`.tree()`: with its subtree, `.as_of(v)`: at a version).
    pub fn get<P: CanGet>(&self, p: P) -> Get<'_, P> {
        Get { db: self, p, tree: false, each: None, as_of: None }
    }

    /// A page of a listing.
    pub fn list<C: CanList>(&self, c: C) -> List<'_, C> {
        List { db: self, c, params: vec![] }
    }

    /// The records an index finds.
    pub fn lookup<K: LookupKey>(&self, k: K) -> Lookup<'_, K> {
        Lookup { db: self, k }
    }

    /// Ranked text search over an aggregate.
    pub fn search<S: Searchable>(&self, s: S, text: &str) -> Search<'_, S> {
        Search { db: self, s, text: text.to_string(), budget: None, limit: None }
    }

    pub fn insert<C: CanInsert>(&self, c: C, new: C::New) -> Insert<'_, C> {
        Insert { db: self, c, new, position: None }
    }

    pub fn update<P: CanUpdate>(&self, p: P, patch: P::Patch) -> Result<Written> {
        let (f, a) = patch.body();
        let v = self.conn.write("PATCH", &p.path(), &write_body(f, a))?;
        Written::of(&v)
    }

    pub fn delete<P: CanDelete>(&self, p: P) -> Delete<'_, P> {
        Delete { db: self, p, if_exists: false }
    }

    /// The change stream under a path (`.and(..)` for more), from `start`, `now` or a position.
    pub fn watch<W: CanWatch>(&self, w: W) -> Watch<'_, W::Change> {
        Watch { db: self, paths: vec![w.watch_path().as_str().to_string()], from: "now".into(), limit: None, _c: PhantomData }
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
    /// once), then they are sent as one `POST /v1/txn`. An answer 412 (a precondition of
    /// `unchanged_since` or `update_checked` failed) runs `f` again, at most `RETRIES` times.
    pub fn txn<F>(&self, mut f: F) -> Result<Written>
    where
        F: FnMut(&mut Txn) -> Result<()>,
    {
        let mut last = None;
        for _ in 0..=TXN_RETRIES {
            let mut t = Txn { db: self, ops: vec![] };
            f(&mut t)?;
            match self.conn.txn(&json!({"ops": t.ops})) {
                Ok(v) => return Written::of(&v),
                Err(e) if e.status() == Some(412) => last = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(last.unwrap())
    }
}

/// How often [`Db::txn`] runs its closure again after a 412.
pub const TXN_RETRIES: usize = 3;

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

/// A write's answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Written {
    pub version: Version,
    /// The written node's path, when the answer names it (an insert: a twin's path carries
    /// the ordinal the server gave it).
    pub path: Option<String>,
}

impl Written {
    fn of(v: &Value) -> Result<Written> {
        Ok(Written { version: version_of(v)?, path: v["path"].as_str().map(String::from) })
    }
}

pub struct Get<'a, P> {
    db: &'a Db,
    p: P,
    tree: bool,
    each: Option<u32>,
    as_of: Option<Version>,
}

impl<P: CanGet> Get<'_, P> {
    pub fn as_of(mut self, v: Version) -> Self {
        self.as_of = Some(v);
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
        if let Some(v) = self.as_of {
            q.push(("as_of", v.0.to_string()));
        }
        q
    }
    /// The node as its model.
    pub fn send(self) -> Result<P::Model> {
        Ok(self.send_versioned()?.0)
    }
    /// The model and the version it was read at.
    pub fn send_versioned(self) -> Result<(P::Model, Version)> {
        let v = self.db.conn.read(&self.p.path(), &self.params(), false)?;
        Ok((P::Model::from_raw(&Raw { v: &v, layouts: Some(self.db) })?, version_of(&v)?))
    }
    /// The answer's rows, undecoded (native protocol only).
    pub fn rows(self) -> Result<crate::native::Rows> {
        let Conn::Native(n) = &self.db.conn else { return Err(Error::Config("rows: the database is not connected over the native protocol".into())) };
        let q = self.params();
        let p: Vec<(&str, &str)> = q.iter().map(|(k, v)| (*k, v.as_str())).collect();
        n.get(self.p.path().as_str(), &p)
    }
}

impl<P: CanTree> Get<'_, P> {
    /// With the node's subtree (each listing the profile grants).
    pub fn tree(mut self) -> Self {
        self.tree = true;
        self
    }
    /// At most `n` children of every listing in the subtree.
    pub fn each(mut self, n: u32) -> Self {
        self.each = Some(n);
        self
    }
}

/// One page of a listing.
#[derive(Debug, Clone, PartialEq)]
pub struct Page<M> {
    pub nodes: Vec<M>,
    /// Give it to `after` for the next page; `None` after the last.
    pub next: Option<String>,
    pub version: Version,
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
}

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

pub struct List<'a, C> {
    db: &'a Db,
    c: C,
    params: Vec<(&'static str, String)>,
}

impl<C: CanList> List<'_, C> {
    pub fn after(mut self, k: impl Into<Cursor>) -> Self {
        self.params.push(("after", k.into().0));
        self
    }
    pub fn to(mut self, k: impl Into<Cursor>) -> Self {
        self.params.push(("to", k.into().0));
        self
    }
    pub fn prefix(mut self, k: impl Into<Cursor>) -> Self {
        self.params.push(("prefix", k.into().0));
        self
    }
    pub fn limit(mut self, n: u32) -> Self {
        self.params.push(("limit", n.to_string()));
        self
    }
    pub fn as_of(mut self, v: Version) -> Self {
        self.params.push(("as_of", v.0.to_string()));
        self
    }
    pub fn send(self) -> Result<Page<C::Model>> {
        let v = self.db.conn.read(&self.c.path(), &self.params, true)?;
        let nodes = v["nodes"]
            .as_array()
            .map(|a| a.iter().map(|n| C::Model::from_raw(&Raw { v: n, layouts: Some(self.db) })).collect::<Result<Vec<_>>>())
            .transpose()?
            .unwrap_or_default();
        Ok(Page { nodes, next: v["next"].as_str().map(String::from), version: version_of(&v)? })
    }
}

/// An index and the first parts to look up (generated per index of the schema).
pub trait LookupKey {
    type Out;
    fn index(&self) -> &str;
    /// The parts given, as the `key` parameter (each encoded, joined by `,`).
    fn key(&self) -> String;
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

/// A lookup through a `unique` index: the record's root, or none.
pub struct Unique<R> {
    pub index: &'static str,
    pub key: String,
    _r: PhantomData<R>,
}

impl<R> Unique<R> {
    pub fn new(index: &'static str, parts: Vec<String>) -> Unique<R> {
        Unique { index, key: parts.iter().map(|p| enc(p)).collect::<Vec<_>>().join(","), _r: PhantomData }
    }
}

impl<R: Model> LookupKey for Unique<R> {
    type Out = Option<R>;
    fn index(&self) -> &str {
        self.index
    }
    fn key(&self) -> String {
        self.key.clone()
    }
    fn collect(hits: Vec<(String, String, Option<Value>)>, db: &Db) -> Result<Option<R>> {
        match hits.into_iter().next() {
            None => Ok(None),
            Some((_, rec, None)) => Err(Error::Decode(format!("{rec}: the profile does not show the record's root"))),
            Some((_, _, r)) => root_of(r, db),
        }
    }
}

/// A lookup through an index that is not unique: every node found.
pub struct Many<R> {
    pub index: &'static str,
    pub key: String,
    _r: PhantomData<R>,
}

impl<R> Many<R> {
    pub fn new(index: &'static str, parts: Vec<String>) -> Many<R> {
        Many { index, key: parts.iter().map(|p| enc(p)).collect::<Vec<_>>().join(","), _r: PhantomData }
    }
}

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

pub struct Lookup<'a, K> {
    db: &'a Db,
    k: K,
}

impl<K: LookupKey> Lookup<'_, K> {
    pub fn send(self) -> Result<K::Out> {
        // `key`: the parts, each percent-encoded, joined by commas (encoded once more in a URL).
        K::collect(self.db.conn.lookup(self.k.index(), &self.k.key())?, self.db)
    }
}

/// An aggregate that may be searched (generated per `search` grant) and its hits' type.
pub trait Searchable {
    type Hit: AnyModel;
    fn aggregate(&self) -> &str;
}

/// A ranked search result.
#[derive(Debug, Clone, PartialEq)]
pub struct Scored<H> {
    pub hit: H,
    pub path: String,
    pub score: f64,
}

pub struct Search<'a, S> {
    db: &'a Db,
    s: S,
    text: String,
    budget: Option<u64>,
    limit: Option<u32>,
}

impl<S: Searchable> Search<'_, S> {
    pub fn budget(mut self, tokens: u64) -> Self {
        self.budget = Some(tokens);
        self
    }
    pub fn limit(mut self, n: u32) -> Self {
        self.limit = Some(n);
        self
    }
    pub fn send(self) -> Result<Vec<Scored<S::Hit>>> {
        let mut b = json!({"query": self.text});
        if let Some(t) = self.budget {
            b["budget"] = json!(t);
        }
        if let Some(n) = self.limit {
            b["limit"] = json!(n);
        }
        self.db
            .conn
            .search(self.s.aggregate(), &b)?
            .into_iter()
            .map(|(v, score)| {
                Ok(Scored { hit: S::Hit::from_any(&Raw { v: &v, layouts: Some(self.db) })?, path: v["path"].as_str().unwrap_or("").to_string(), score })
            })
            .collect()
    }
}

/// Where an insert puts a new twin.
pub use crate::typed::Position;

pub struct Insert<'a, C: CollPath> {
    db: &'a Db,
    c: C,
    new: C::New,
    position: Option<Position>,
}

impl<C: CanInsert> Insert<'_, C> {
    /// Where a new twin goes among the twins with its key.
    pub fn position(mut self, p: Position) -> Self {
        self.position = Some(p);
        self
    }
    pub fn send(self) -> Result<Written> {
        let (path, body) = insert_op(&self.c, &self.new, self.position.as_ref());
        Written::of(&self.db.conn.write("POST", &path, &body)?)
    }
}

fn insert_op<C: CollPath>(c: &C, new: &C::New, position: Option<&Position>) -> (Path, Value) {
    let path = match new.level() {
        Some(l) => c.path().level(&l),
        None => c.path(),
    };
    let mut body = json!({"fields": Value::Object(new.fields())});
    if let Some(p) = position.and_then(|p| p.json(&new.level().unwrap_or_default())) {
        body["position"] = p;
    }
    (path, body)
}

pub struct Delete<'a, P> {
    db: &'a Db,
    p: P,
    if_exists: bool,
}

impl<P: CanDelete> Delete<'_, P> {
    /// A missing node deletes nothing instead of answering 404 (in a transaction).
    pub fn if_exists(mut self) -> Self {
        self.if_exists = true;
        self
    }
    pub fn send(self) -> Result<Written> {
        if self.if_exists {
            let v = self.db.conn.txn(&json!({"ops": [{"op": "delete", "path": self.p.path().as_str(), "if_exists": true}]}))?;
            return Written::of(&v);
        }
        Written::of(&self.db.conn.write("DELETE", &self.p.path(), &json!({}))?)
    }
}

/// The operations of one transaction, collected by [`Db::txn`]'s closure.
pub struct Txn<'a> {
    db: &'a Db,
    ops: Vec<Value>,
}

impl Txn<'_> {
    /// Read a node now; its version is what `unchanged_since` takes.
    pub fn get<P: CanGet>(&mut self, p: P) -> Result<(P::Model, Version)> {
        self.db.get(p).send_versioned()
    }
    pub fn insert<C: CanInsert>(&mut self, c: C, new: C::New) -> Result<()> {
        let (path, mut body) = insert_op(&c, &new, None);
        body["op"] = json!("insert");
        body["path"] = json!(path.as_str());
        self.ops.push(body);
        Ok(())
    }
    pub fn update<P: CanUpdate>(&mut self, p: P, patch: P::Patch) -> Result<()> {
        let (f, a) = patch.body();
        let mut op = write_body(f, a);
        op["op"] = json!("update");
        op["path"] = json!(p.path().as_str());
        self.ops.push(op);
        Ok(())
    }
    pub fn delete<P: CanDelete>(&mut self, p: P) -> Result<()> {
        self.ops.push(json!({"op": "delete", "path": p.path().as_str()}));
        Ok(())
    }
    /// The transaction applies only if the node is as it was at version `v` (412 otherwise).
    pub fn unchanged_since<P: NodePath>(&mut self, p: &P, v: Version) -> Result<()> {
        self.ops.push(json!({"op": "unchanged", "path": p.path().as_str(), "since": v}));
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
        let path = p.path();
        let (before, v) = self.db.get(p).send_versioned()?;
        let mut after = before.clone();
        f(&mut after);
        let (b, a) = (before.to_fields(), after.to_fields());
        let changed: Map<String, Value> = a.into_iter().filter(|(k, x)| b.get(k) != Some(x)).collect();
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
    type Change: AnyModel;
    fn watch_path(&self) -> Path;
}

/// What a change did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Insert,
    Replace,
    Delete,
}

/// One record of the change stream (`docs/network-api.md`, "Change stream"): the node before
/// and after, each as its model.
#[derive(Debug, Clone, PartialEq)]
pub struct Change<C> {
    /// The idempotency key: the same for the same change on every copy.
    pub key: String,
    /// Where to resume after this record.
    pub position: String,
    pub path: String,
    pub type_: String,
    pub op: Op,
    pub version: Version,
    pub before: Option<C>,
    pub after: Option<C>,
}

impl<C: AnyModel> Change<C> {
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
                o => return Err(Error::Decode(format!("change op {o:?}"))),
            },
            version: version_of(v)?,
            before: side("before")?,
            after: side("after")?,
        })
    }
}

/// A batch of the change stream and the position after it.
#[derive(Debug, Clone, PartialEq)]
pub struct Changes<C> {
    pub changes: Vec<Change<C>>,
    pub position: String,
}

pub struct Watch<'a, C> {
    db: &'a Db,
    paths: Vec<String>,
    from: String,
    limit: Option<u32>,
    _c: PhantomData<C>,
}

impl<C: AnyModel> Watch<'_, C> {
    /// Another path whose changes decode into the same models.
    pub fn and<W: CanWatch<Change = C>>(mut self, w: W) -> Self {
        self.paths.push(w.watch_path().as_str().to_string());
        self
    }
    /// From `start`, `now` (the default) or a record's position.
    pub fn from(mut self, position: &str) -> Self {
        self.from = position.to_string();
        self
    }
    pub fn limit(mut self, n: u32) -> Self {
        self.limit = Some(n);
        self
    }
    /// One batch: the changes after `from` up to `limit`, and the position after them
    /// (`GET /v1/changes`, HTTP). The native protocol streams changes instead: [`Self::stream`].
    pub fn send(self) -> Result<Changes<C>> {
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
    /// The changes as they come, over the native protocol's change stream, until the iterator is
    /// dropped (the stream is then cancelled). Over HTTP, read batches with [`Self::send`].
    pub fn stream(self) -> Result<ChangeStream<C>> {
        let Conn::Native(n) = &self.db.conn else {
            return Err(Error::Config("the change stream as it comes needs the native protocol; over HTTP read batches with send()".into()));
        };
        let paths: Vec<&str> = self.paths.iter().map(String::as_str).collect();
        Ok(ChangeStream { inner: n.changes(&paths, &self.from)?, conn: n.clone(), _c: PhantomData })
    }
}

/// The change stream over the native protocol.
pub struct ChangeStream<C> {
    inner: crate::native::Changes,
    conn: Native,
    _c: PhantomData<C>,
}

impl<C: AnyModel> Iterator for ChangeStream<C> {
    type Item = Result<Change<C>>;
    fn next(&mut self) -> Option<Result<Change<C>>> {
        self.inner.next().map(|c| c.and_then(|c| c.to_json()).and_then(|v| Change::from_json_in(&v, Some(&self.conn))))
    }
}

// ---- untyped ----

/// A node of any type (`get_untyped`, `list_untyped`).
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub type_: String,
    pub path: String,
    pub key: Map<String, Value>,
    pub fields: Map<String, Value>,
    pub layout: String,
    /// Children by type, in a tree read.
    pub children: Option<std::collections::BTreeMap<String, Vec<Node>>>,
}

impl Node {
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

pub struct UntypedGet<'a> {
    db: &'a Db,
    p: Path,
    tree: bool,
    as_of: Option<Version>,
}

impl UntypedGet<'_> {
    pub fn tree(mut self) -> Self {
        self.tree = true;
        self
    }
    pub fn as_of(mut self, v: Version) -> Self {
        self.as_of = Some(v);
        self
    }
    pub fn send(self) -> Result<Node> {
        let mut q = vec![];
        if self.tree {
            q.push(("tree", "true".to_string()));
        }
        if let Some(v) = self.as_of {
            q.push(("as_of", v.0.to_string()));
        }
        Ok(Node::from_json(&self.db.conn.read(&self.p, &q, false)?))
    }
}

pub struct UntypedList<'a> {
    db: &'a Db,
    p: Path,
    params: Vec<(&'static str, String)>,
}

impl UntypedList<'_> {
    pub fn after(mut self, k: impl Into<Cursor>) -> Self {
        self.params.push(("after", k.into().0));
        self
    }
    pub fn limit(mut self, n: u32) -> Self {
        self.params.push(("limit", n.to_string()));
        self
    }
    pub fn send(self) -> Result<Page<Node>> {
        let v = self.db.conn.read(&self.p, &self.params, true)?;
        let nodes = v["nodes"].as_array().map(|a| a.iter().map(Node::from_json).collect()).unwrap_or_default();
        Ok(Page { nodes, next: v["next"].as_str().map(String::from), version: version_of(&v)? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn defaults_and_compatible_types() {
        assert_eq!(default_of("decimal(18,2)"), json!("0.00"));
        assert_eq!(default_of("decimal(5,0)"), json!("0"));
        assert_eq!(default_of("int32"), json!(0));
        assert_eq!(default_of("bytes(2)"), json!("0000"));
        assert_eq!(default_of("timestamp"), json!("1970-01-01T00:00:00.000000Z"));
        assert_eq!(default_of(r#"{"enum":[{"name":"open","value":"O"},{"name":"closed","value":"C"}]}"#), json!("open"));
        let e1 = r#"{"enum":[{"name":"open","value":"O"}]}"#;
        let e2 = r#"{"enum":[{"name":"open","value":"O"},{"name":"closed","value":"C"}]}"#;
        // Widening an enum is compatible, narrowing is not.
        assert!(compatible(e1, e2) && !compatible(e2, e1));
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
