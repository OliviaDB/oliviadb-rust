// SPDX-License-Identifier: Apache-2.0
//! The application's own structs as the model (specification `sdk-model.md`): a struct with
//! `#[derive(oliviadb::Node)]` and `#[olv(model)]` is what the SDK reads, writes and returns.
//!
//! ```no_run
//! use oliviadb::model::{Decimal, EntityDb, Version};
//! use oliviadb::schema::Schema;
//!
//! #[derive(oliviadb::Node)]
//! #[olv(aggregate, model, condition(funds = "after balance >= 0"))]
//! struct Account {
//!     #[olv(key, ty = "string(12)")]
//!     number: String,
//!     #[olv(field, ty = "decimal(12,2)")]
//!     balance: Decimal,
//! }
//!
//! # fn run(client: oliviadb::Client) -> oliviadb::Result<()> {
//! let db = EntityDb::open(client, &Schema::new("bank", 1).node::<Account>())?;
//! let at = db.reference::<Account>("A-1");
//! db.run_txn(|tx| -> oliviadb::Result<()> {
//!     tx.increment(&at, Account::BALANCE, Decimal::from_i64(-5))?;
//!     tx.require(&at, Account::FUNDS)?;
//!     Ok(())
//! })?;
//! # Ok(()) }
//! ```

pub(crate) mod db;
mod listing;

pub use crate::dsl::{Date, Timestamp};
pub use crate::v2::{Cursor, Decimal, Version};
pub use db::{Address, EntityDb, Receipt, Repository, Stored, Target, Tx, TxnOptions, TxnResult};
pub use listing::{Iter, Listing, Page, Snapshot};

use crate::error::{Error, Problem, Result};
use crate::v2::Wire;
use serde_json::Map;
use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

// ---- values (2) ----

/// Why a value type refused an input that breaks its declared schema limit (`#[derive(oliviadb::Value)]`
/// with `#[olv(ty = "...")]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueError(String);

impl ValueError {
    /// Creates a value validation error with `message`.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    /// Returns the human-readable reason the value was refused.
    pub fn message(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ValueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ValueError {}

#[doc(hidden)]
pub fn __check_str_bytes(s: &str, max: usize, ty_name: &str) -> std::result::Result<(), ValueError> {
    if s.len() > max {
        return Err(ValueError::new(format!("{ty_name}: {} bytes of UTF-8, at most {max}", s.len())));
    }
    Ok(())
}

#[doc(hidden)]
pub fn __check_str_chars(s: &str, max: usize, ty_name: &str) -> std::result::Result<(), ValueError> {
    let n = s.chars().count();
    if n > max {
        return Err(ValueError::new(format!("{ty_name}: {n} characters, at most {max}")));
    }
    Ok(())
}

#[doc(hidden)]
pub fn __check_bytes_len(b: &[u8], expected: usize, ty_name: &str) -> std::result::Result<(), ValueError> {
    if b.len() != expected {
        return Err(ValueError::new(format!("{ty_name}: {} bytes, bytes({expected}) wants {expected}", b.len())));
    }
    Ok(())
}

#[doc(hidden)]
pub fn __check_decimal(d: &Decimal, precision: u32, scale: u32, ty_name: &str) -> std::result::Result<(), ValueError> {
    if d.scale() > scale {
        return Err(ValueError::new(format!("{ty_name}: \"{d}\" has more than {scale} fraction digits")));
    }
    let scaled = d.try_scale_to(scale).map_err(|e| ValueError::new(format!("{ty_name}: {e}")))?;
    let text = scaled.to_string();
    let digits = text.bytes().filter(u8::is_ascii_digit).skip_while(|&b| b == b'0').count();
    if digits > precision as usize {
        return Err(ValueError::new(format!("{ty_name}: \"{d}\" has more than {precision} digits")));
    }
    Ok(())
}

#[doc(hidden)]
pub fn __check_int_range(v: i128, lo: i128, hi: i128, ty_name: &str) -> std::result::Result<(), ValueError> {
    if v < lo || v > hi {
        return Err(ValueError::new(format!("{ty_name}: {v} is outside {lo}..={hi}")));
    }
    Ok(())
}

/// A type of a field: its form on the wire. `bool`, the integers, `f64`, `String`, `Vec<u8>`,
/// [`Decimal`], [`Date`], [`Timestamp`], [`Ref`], `Option` of these, and what
/// `#[derive(oliviadb::Value)]` makes of a newtype or an enum.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be a field of a model",
    note = "`#[derive(oliviadb::Value)]` makes one of a newtype or of an enum of unit variants"
)]
/// A Rust type that maps to an OliviaDB schema value and encodes/decodes on the wire.
pub trait Value: Sized + Send + Sync + 'static {
    /// The field may have no value.
    const OPTIONAL: bool = false;
    /// The schema type, where the Rust type says it.
    const SCHEMA: Option<&'static str> = None;
    /// Reads the wire form; `null` is no value.
    fn from_wire(v: &Json) -> std::result::Result<Self, String>;
    /// The wire form; `null` is no value.
    fn to_wire(&self) -> Json;
}

macro_rules! values {
    ($($t:ty $(= $schema:literal)?),*) => {$(
        impl Value for $t {
            $(const SCHEMA: Option<&'static str> = Some($schema);)?
            fn from_wire(v: &Json) -> std::result::Result<Self, String> {
                <$t as Wire>::from_wire(v).map_err(|e| e.0)
            }
            fn to_wire(&self) -> Json {
                Wire::to_wire(self)
            }
        }
    )*};
}
values!(bool = "bool", i8 = "int8", i16 = "int16", i32 = "int32", i64 = "int64", u8 = "uint8", u16 = "uint16");
values!(u32 = "uint32", u64 = "uint64", f64 = "float64", String, Vec<u8>, Decimal, Date = "date", Timestamp = "timestamp");

impl<T: Value> Value for Option<T> {
    const OPTIONAL: bool = true;
    const SCHEMA: Option<&'static str> = T::SCHEMA;
    fn from_wire(v: &Json) -> std::result::Result<Self, String> {
        if v.is_null() {
            Ok(None)
        } else {
            T::from_wire(v).map(Some)
        }
    }
    fn to_wire(&self) -> Json {
        self.as_ref().map_or(Json::Null, T::to_wire)
    }
}

/// A field `increment` can add to.
#[diagnostic::on_unimplemented(message = "`increment` adds to a number, and `{Self}` is none")]
pub trait Numeric: Value {
    /// What is added.
    type Amount: Value;
}
macro_rules! numeric {
    ($($t:ty),*) => {$(
        impl Numeric for $t { type Amount = $t; }
        impl Numeric for Option<$t> { type Amount = $t; }
    )*};
}
numeric!(i8, i16, i32, i64, u8, u16, u32, u64, f64, Decimal);

/// A stored reference to a node of type `T`: it compares by address and loads nothing by itself;
/// `get(&reference)` reads it.
pub struct Ref<T> {
    keys: String,
    to: PhantomData<fn() -> T>,
}

impl<T> Ref<T> {
    /// The keys, level by level, as the server holds them.
    pub fn keys(&self) -> &str {
        &self.keys
    }
}
impl<T> From<&Address<T>> for Ref<T> {
    fn from(at: &Address<T>) -> Self {
        let keys: Vec<&str> = at.path().split('/').skip(1).step_by(2).collect();
        Ref { keys: keys.join("/"), to: PhantomData }
    }
}
impl<T> Clone for Ref<T> {
    fn clone(&self) -> Self {
        Ref { keys: self.keys.clone(), to: PhantomData }
    }
}
impl<T> fmt::Debug for Ref<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Ref({})", self.keys)
    }
}
impl<T> PartialEq for Ref<T> {
    fn eq(&self, o: &Self) -> bool {
        self.keys == o.keys
    }
}
impl<T> Eq for Ref<T> {}
impl<T: 'static> Value for Ref<T> {
    fn from_wire(v: &Json) -> std::result::Result<Self, String> {
        v.as_str().map(|s| Ref { keys: s.into(), to: PhantomData }).ok_or_else(|| format!("reference: cannot read {v}"))
    }
    fn to_wire(&self) -> Json {
        Json::String(self.keys.clone())
    }
}

/// The values of a key, in the order of its parts: a value, or a tuple of them.
pub trait KeyArgs {
    /// Encodes the key parts in declaration order as wire JSON values.
    fn parts(&self) -> Vec<Json>;
}
impl<V: Value> KeyArgs for V {
    fn parts(&self) -> Vec<Json> {
        vec![self.to_wire()]
    }
}
impl KeyArgs for &str {
    fn parts(&self) -> Vec<Json> {
        vec![Json::String((*self).to_string())]
    }
}
impl KeyArgs for () {
    fn parts(&self) -> Vec<Json> {
        vec![]
    }
}
macro_rules! key_tuple {
    ($($n:ident $i:tt),+) => {
        impl<$($n: KeyArgs),+> KeyArgs for ($($n,)+) {
            fn parts(&self) -> Vec<Json> {
                let mut out = vec![];
                $(out.extend(self.$i.parts());)+
                out
            }
        }
    };
}
key_tuple!(A 0);
key_tuple!(A 0, B 1);
key_tuple!(A 0, B 1, C 2);
key_tuple!(A 0, B 1, C 2, D 3);

/// The text of a key or index part in a path.
pub(crate) fn part_text(v: &Json) -> String {
    let text = match v {
        Json::String(s) => s.clone(),
        other => other.to_string(),
    };
    crate::v2::keytext::encode_part(&text)
}

/// The cases of a `variant on`: an enum of the application, in the struct as its `#[olv(variant)]`
/// field. Implemented by `#[derive(oliviadb::Variant)]`; not by hand.
pub trait Variant: Sized + Send + Sync + 'static {
    #[doc(hidden)]
    fn cases() -> Vec<crate::schema::CaseDesc>;
    /// The case that `member` names; without an `#[olv(unknown)]` variant, a member the enum lacks is
    /// a decode error.
    #[doc(hidden)]
    fn decode(member: &str, d: &mut Decoder<'_>) -> Result<Self>;
    /// Puts the case's fields; gives the member.
    #[doc(hidden)]
    fn encode(&self, out: &mut BTreeMap<&'static str, Json>) -> String;
    /// The fields of all the cases, each name once.
    #[doc(hidden)]
    fn field_names() -> Vec<&'static str>;
}

/// A field of one case, to name an index by: `PartyKind::REG_NO`. No condition is on it.
pub struct CaseField<V> {
    pub(crate) name: &'static str,
    of: PhantomData<fn() -> V>,
}
impl<V> Clone for CaseField<V> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<V> Copy for CaseField<V> {}
impl<V> CaseField<V> {
    #[doc(hidden)]
    pub const fn new(name: &'static str) -> Self {
        CaseField { name, of: PhantomData }
    }
}
impl<T, V: Value, X: Into<V>> IndexFields<T, X, All> for CaseField<V> {
    fn names(&self) -> Vec<&'static str> {
        vec![self.name]
    }
    fn values(v: X) -> Vec<Json> {
        vec![v.into().to_wire()]
    }
}
impl<T, V: Value> IndexFields<T, (), Leading> for CaseField<V> {
    fn names(&self) -> Vec<&'static str> {
        vec![self.name]
    }
    fn values(_: ()) -> Vec<Json> {
        vec![]
    }
}

// ---- fields, conditions and collections as constants (7) ----

/// A field of `T` holding a `V`: `Account::BALANCE`.
pub struct Field<T, V> {
    pub(crate) name: &'static str,
    of: PhantomData<fn() -> (T, V)>,
}
impl<T, V> Clone for Field<T, V> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T, V> Copy for Field<T, V> {}

impl<T, V: Value> Field<T, V> {
    #[doc(hidden)]
    pub const fn new(name: &'static str) -> Self {
        Field { name, of: PhantomData }
    }
    fn compare(&self, op: &str, v: Json) -> Cond<T> {
        let mut c = Map::new();
        c.insert(op.to_string(), v);
        let mut f = Map::new();
        f.insert(self.name.to_string(), Json::Object(c));
        Cond { wire: Json::Object(f), of: PhantomData }
    }
    /// Field equals `v`.
    pub fn eq(&self, v: impl Into<V>) -> Cond<T> {
        self.compare("eq", v.into().to_wire())
    }
    /// Field does not equal `v`.
    pub fn ne(&self, v: impl Into<V>) -> Cond<T> {
        self.compare("ne", v.into().to_wire())
    }
    /// Field is strictly greater than `v`.
    pub fn gt(&self, v: impl Into<V>) -> Cond<T> {
        self.compare("gt", v.into().to_wire())
    }
    /// Field is greater than or equal to `v`.
    pub fn ge(&self, v: impl Into<V>) -> Cond<T> {
        self.compare("ge", v.into().to_wire())
    }
    /// Field is strictly less than `v`.
    pub fn lt(&self, v: impl Into<V>) -> Cond<T> {
        self.compare("lt", v.into().to_wire())
    }
    /// Field is less than or equal to `v`.
    pub fn le(&self, v: impl Into<V>) -> Cond<T> {
        self.compare("le", v.into().to_wire())
    }
    /// Optional field has no stored value.
    pub fn is_absent(&self) -> Cond<T> {
        self.compare("eq", Json::Null)
    }
}

/// A key part of `T`: it names an index or a key, and no condition is on it.
pub struct KeyField<T, V> {
    pub(crate) name: &'static str,
    of: PhantomData<fn() -> (T, V)>,
}
impl<T, V> Clone for KeyField<T, V> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T, V> Copy for KeyField<T, V> {}
/// Nothing is one: the comparisons of a [`KeyField`] do not compile, and say why.
#[doc(hidden)]
#[diagnostic::on_unimplemented(message = "a condition is on fields, not on a key part: the address names the node")]
pub trait NotAKey {}

macro_rules! no_comparison {
    ($($op:ident),*) => {$(
        #[doc(hidden)]
        pub fn $op<K: NotAKey>(&self, _: K) -> Cond<T> {
            unreachable!()
        }
    )*};
}

impl<T, V> KeyField<T, V> {
    #[doc(hidden)]
    pub const fn new(name: &'static str) -> Self {
        KeyField { name, of: PhantomData }
    }
    no_comparison!(eq, ne, gt, ge, lt, le);
}

/// A condition on the fields of `T`, joined with `and`, `or`, `not`.
pub struct Cond<T> {
    pub(crate) wire: Json,
    of: PhantomData<fn() -> T>,
}
impl<T> Clone for Cond<T> {
    fn clone(&self) -> Self {
        Cond { wire: self.wire.clone(), of: PhantomData }
    }
}
impl<T> Cond<T> {
    fn join(op: &str, v: Json) -> Self {
        let mut m = Map::new();
        m.insert(op.to_string(), v);
        Cond { wire: Json::Object(m), of: PhantomData }
    }
    /// Combines this condition with `other` using logical AND.
    pub fn and(self, other: Cond<T>) -> Cond<T> {
        Cond::join("and", Json::Array(vec![self.wire, other.wire]))
    }
    /// Combines this condition with `other` using logical OR.
    pub fn or(self, other: Cond<T>) -> Cond<T> {
        Cond::join("or", Json::Array(vec![self.wire, other.wire]))
    }
    /// Negates this condition using logical NOT.
    #[allow(clippy::should_implement_trait)]
    pub fn not(self) -> Cond<T> {
        Cond::join("not", self.wire)
    }
}

/// A declared condition of `T`: `Account::FUNDS`.
pub struct Declared<T> {
    pub(crate) name: &'static str,
    /// Judged over the node as the whole transaction leaves it (`after`).
    pub(crate) after: bool,
    of: PhantomData<fn() -> T>,
}
impl<T> Clone for Declared<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Declared<T> {}
impl<T> Declared<T> {
    #[doc(hidden)]
    pub const fn new(name: &'static str, after: bool) -> Self {
        Declared { name, after, of: PhantomData }
    }
}

/// A child collection of `T`: `Customer::ORDERS`, named in a fetch plan.
pub struct Collection<T, C> {
    pub(crate) node: fn() -> Model,
    of: PhantomData<fn() -> (T, C)>,
}
impl<T, C> Clone for Collection<T, C> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T, C> Copy for Collection<T, C> {}
impl<T, C: Entity> Collection<T, C> {
    #[doc(hidden)]
    pub const fn new() -> Self {
        Collection { node: C::model, of: PhantomData }
    }
}
impl<T, C: Entity> Default for Collection<T, C> {
    fn default() -> Self {
        Self::new()
    }
}

/// The fields of an index, and values for them: one field, or a tuple.
pub trait IndexFields<T, Values, Marker> {
    #[doc(hidden)]
    fn names(&self) -> Vec<&'static str>;
    #[doc(hidden)]
    fn values(values: Values) -> Vec<Json>;
}
#[doc(hidden)]
pub struct All;
#[doc(hidden)]
pub struct Leading;

macro_rules! index_field {
    ($f:ident) => {
        impl<T, V: Value, X: Into<V>> IndexFields<T, X, All> for $f<T, V> {
            fn names(&self) -> Vec<&'static str> {
                vec![self.name]
            }
            fn values(v: X) -> Vec<Json> {
                vec![v.into().to_wire()]
            }
        }
        impl<T, V: Value> IndexFields<T, (), Leading> for $f<T, V> {
            fn names(&self) -> Vec<&'static str> {
                vec![self.name]
            }
            fn values(_: ()) -> Vec<Json> {
                vec![]
            }
        }
    };
}
index_field!(Field);
index_field!(KeyField);

/// A field or a key part, as a part of a tuple that names an index.
pub trait IndexPart<T> {
    /// Rust value type carried by this indexed field or key part.
    type Value: Value;
    #[doc(hidden)]
    fn name(&self) -> &'static str;
}
impl<T, V: Value> IndexPart<T> for Field<T, V> {
    type Value = V;
    fn name(&self) -> &'static str {
        self.name
    }
}
impl<T, V: Value> IndexPart<T> for KeyField<T, V> {
    type Value = V;
    fn name(&self) -> &'static str {
        self.name
    }
}
macro_rules! index_tuple {
    ($m:ident, ($($f:ident $i:tt),+), ($($x:ident $g:ident $j:tt),*)) => {
        impl<T, $($f: IndexPart<T>,)+ $($x: Into<$g::Value>,)*> IndexFields<T, ($($x,)*), $m> for ($($f,)+) {
            fn names(&self) -> Vec<&'static str> {
                vec![$(self.$i.name()),+]
            }
            #[allow(clippy::unused_unit)]
            fn values(_v: ($($x,)*)) -> Vec<Json> {
                vec![$(Into::<$g::Value>::into(_v.$j).to_wire()),*]
            }
        }
    };
}
index_tuple!(All, (A 0, B 1), (X A 0, Y B 1));
index_tuple!(Leading, (A 0, B 1), (X A 0));
index_tuple!(All, (A 0, B 1, C 2), (X A 0, Y B 1, Z C 2));
index_tuple!(Leading, (A 0, B 1, C 2), (X A 0, Y B 1));

// ---- what a struct says (2) ----

/// Each member of a `variant on` with the names of its fields.
pub(crate) type Cases = Vec<(String, Vec<String>)>;

/// What `#[olv(model)]` says of a type.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct Model {
    /// `Customer/Order`.
    pub path: String,
    pub keys: Vec<&'static str>,
    /// The fields that are no key, and whether each may have no value.
    pub fields: Vec<(&'static str, bool)>,
    /// Of a type with cases: the discriminator, and each member with the names of its fields.
    pub variant: Option<(&'static str, Cases)>,
}

impl Model {
    pub(crate) fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or("")
    }
}

/// A struct the model reads. Implemented by `#[derive(oliviadb::Node)]` with `#[olv(model)]` and
/// with `#[olv(projection = Type)]`; not by hand.
pub trait Entity: Sized + Send + Sync + 'static {
    /// What [`EntityDb::reference`] takes: the key's type, a tuple for a key of several parts.
    type Key: KeyArgs;
    /// The type whose node this shows: `Self`, or what a projection is of.
    type Source: Entity;
    #[doc(hidden)]
    fn model() -> Model;
    #[doc(hidden)]
    fn decode(d: &mut Decoder<'_>) -> Result<Self>;
    /// The wire values of the fields that are no key, and of the key parts.
    #[doc(hidden)]
    fn encode(&self, out: &mut BTreeMap<&'static str, Json>);
    /// Takes the collections of `old`, which a write's answer does not hold.
    #[doc(hidden)]
    fn adopt(&mut self, _old: Self) {}
}

#[doc(hidden)]
pub use serde_json::Value as Json;
#[doc(hidden)]
pub fn __string(s: &str) -> Json {
    Json::String(s.to_string())
}

/// A struct the model writes: every one but a projection.
#[diagnostic::on_unimplemented(message = "`{Self}` is not written: a projection is read only")]
pub trait Writable: Entity {}
/// An aggregate root.
#[diagnostic::on_unimplemented(message = "`{Self}` is not an aggregate root: a child is addressed from its parent")]
pub trait Root: Entity {}
/// A child, under [`Child::Parent`].
pub trait Child: Entity {
    /// Parent entity type directly above this child in the schema hierarchy.
    type Parent: Entity;
}

// ---- collections (8) ----

/// The children of one type that a fetch gave. Iterating one that was not fetched is
/// [`Error::NotLoaded`]; one that the fetch cut goes on with pages at the same version.
pub struct Children<T> {
    pub(crate) set: Option<Arc<db::ChildSet>>,
    of: PhantomData<fn() -> T>,
}
impl<T> Default for Children<T> {
    /// Not fetched: what an application puts in a struct it builds.
    fn default() -> Self {
        Children { set: None, of: PhantomData }
    }
}
impl<T> Clone for Children<T> {
    fn clone(&self) -> Self {
        Children { set: self.set.clone(), of: PhantomData }
    }
}
impl<T> fmt::Debug for Children<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.set.is_some() { "Children(..)" } else { "Children(not fetched)" })
    }
}
impl<T> PartialEq for Children<T> {
    /// Collections take no part in the comparison of two values.
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

// ---- what the SDK knows of a value it gave ----

/// A value the SDK read or wrote, with what it knows of its node: it derefs to `T`.
pub struct Loaded<T> {
    pub(crate) value: T,
    pub(crate) state: State,
}

#[derive(Clone)]
pub(crate) struct State {
    pub(crate) db: usize,
    pub(crate) path: String,
    /// The node's key, as the server shows it.
    pub(crate) key: Json,
    pub(crate) version: Option<Version>,
    /// The wire values at the load.
    pub(crate) loaded: BTreeMap<&'static str, Json>,
    pub(crate) stale: Arc<AtomicBool>,
    /// The attempt of a transaction that read it.
    pub(crate) run: Option<Arc<db::Mark>>,
}

impl<T> Loaded<T> {
    /// Where the node is.
    pub fn address(&self) -> Address<T> {
        Address::new(self.state.path.clone())
    }
    /// The version it was read at.
    pub fn version(&self) -> Option<Version> {
        self.state.version
    }
    /// The value alone, to keep without the SDK's knowledge of it.
    pub fn into_inner(self) -> T {
        self.value
    }
}
impl<T> std::ops::Deref for Loaded<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}
impl<T> std::ops::DerefMut for Loaded<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.value
    }
}
impl<T: Clone> Clone for Loaded<T> {
    fn clone(&self) -> Self {
        Loaded { value: self.value.clone(), state: self.state.clone() }
    }
}
impl<T: fmt::Debug> fmt::Debug for Loaded<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.value.fmt(f)
    }
}

/// One node of an answer, as the derive reads it.
#[doc(hidden)]
pub struct Decoder<'a> {
    pub(crate) node: &'a Json,
    pub(crate) path: &'a str,
    pub(crate) db: &'a EntityDb,
    pub(crate) run: Option<&'a Arc<db::Mark>>,
}

impl Decoder<'_> {
    fn read<V: Value>(&self, member: &str, name: &str) -> Result<V> {
        // No member at all: the profile does not show the field (1.2). A struct cannot say "not loaded".
        let Some(wire) = self.node.get(member).and_then(|m| m.get(name)) else {
            return Err(Error::SchemaMismatch(format!("{}: the answer does not give {name}, which the struct declares", self.path)));
        };
        if wire.is_null() && !V::OPTIONAL {
            return Err(Error::SchemaMismatch(format!("{}: {name} has no value in the answer, and the struct requires one", self.path)));
        }
        V::from_wire(wire).map_err(|e| Error::SchemaMismatch(format!("{}: {name}: {e}", self.path)))
    }
    /// Decodes key part `name` from the node's wire key.
    pub fn key<V: Value>(&mut self, name: &str) -> Result<V> {
        self.read("key", name)
    }
    /// Decodes field `name` from the node's wire fields.
    pub fn field<V: Value>(&mut self, name: &str) -> Result<V> {
        self.read("fields", name)
    }
    /// What a case that the enum does not know, or a field of it, is refused with.
    pub fn no_case(&self, member: &str) -> Error {
        Error::Decode(format!("{}: {member} is no case of the enum, and it has no #[olv(unknown)] variant", self.path))
    }
    /// Returns the node's snapshot version.
    pub fn version(&mut self) -> Result<Version> {
        Version::member(self.node, "version").map_err(|e| Error::Decode(format!("{}: version: {e}", self.path)))
    }
    /// Decodes a fetched child collection of type `C`, or returns an unloaded [`Children`] handle if not fetched.
    pub fn children<C: Entity>(&mut self) -> Result<Children<C>> {
        Ok(Children { set: self.db.child_set::<C>(self)?, of: PhantomData })
    }
}

// ---- refusals (6) ----

/// Why the server refused, for what the data are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RefusalKind {
    /// Target node or parent was not found (404).
    NotFound,
    /// A node with the same key already exists (409 `exists`).
    AlreadyExists,
    /// A unique index already holds the key (409 `unique-index`).
    UniqueIndex,
    /// A declared condition did not hold.
    Condition,
    /// A `check` did not hold.
    Check,
}

/// A refusal: [`Error::Refused`].
#[derive(Debug, Clone)]
pub struct Refusal {
    /// Classification of why the server refused the operation.
    pub kind: RefusalKind,
    /// The path of the node.
    pub path: Option<String>,
    /// The index of a `UniqueIndex`.
    pub index: Option<String>,
    /// The name of the condition that did not hold.
    pub condition: Option<String>,
    /// Underlying RFC 9457 problem returned by the server.
    pub cause: Problem,
}
/// The end of a `NotFound` of a type the profile has row rules on (sdk-model.md 1.4).
pub(crate) const HIDDEN: &str = "; the node may be hidden by the profile's row rules";

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self.kind {
            RefusalKind::NotFound => "not found",
            RefusalKind::AlreadyExists => "already exists",
            RefusalKind::UniqueIndex => "the unique index holds the key",
            RefusalKind::Condition => "condition not met",
            RefusalKind::Check => "check not met",
        };
        f.write_str(what)?;
        if let Some(c) = self.condition.as_ref().or(self.index.as_ref()) {
            write!(f, " ({c})")?;
        }
        if let Some(p) = &self.path {
            write!(f, ": {p}")?;
        }
        if self.cause.detail.ends_with(HIDDEN) {
            f.write_str(HIDDEN)?;
        }
        Ok(())
    }
}

/// What happened to a node.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Outcome {
    /// Node was newly inserted.
    Inserted,
    /// Existing node was updated.
    Updated,
    /// Node was deleted.
    Deleted,
    /// Precondition check succeeded without modifying the node.
    Checked,
    /// Node was read as part of the transaction.
    Read,
    /// Node was moved to a new path.
    Moved,
    /// Node was copied to a new path.
    Copied,
    /// Nothing was sent: nothing had changed.
    Unchanged,
    /// A word of a newer server.
    Other(String),
}

pub(crate) fn stale_flag() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}
