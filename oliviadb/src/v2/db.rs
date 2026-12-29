// SPDX-License-Identifier: Apache-2.0
//! The database handle of version 2 code (OliviaDB/oliviadb#565): [`Db`] sends generated keys, drafts, patches and
//! finds. Every write is one operation of `POST /v1/txn` (spec `native-protocol.md` 4.11), so conditions,
//! `returning` and the idempotency key are the same on a single write and in a transaction. A node is named by the
//! keys of its levels, root first: `db.get(Account::from_wire, &[&CustomerKey { id }, &AccountKey { number }])`.

use super::keytext::{decode_part, encode_part};
use super::listing::totals;
use super::{Find, FindAnswer, FindHit, Version};
use crate::dsl::{api, AnyModel, CanWatch, Conn, Path, Watch};
use crate::error::{Error, Result};
use serde_json::{Map, Value};
use std::marker::PhantomData;

/// One level of a node's path, implemented by every generated key.
pub trait NodeKey {
    /// The node type's path (`Customer/Account`); its last segment names the level.
    fn tpath(&self) -> &'static str;
    /// The `key` object (a twin's ordinal as `"~"`).
    fn to_wire(&self) -> Value;
    /// The wire names of the key parts, in order (a twin's `"~"` not among them). An answer's path is read back
    /// with them.
    fn names(&self) -> Vec<String> {
        match self.to_wire() {
            Value::Object(m) => m.keys().filter(|k| *k != "~").cloned().collect(),
            _ => vec![],
        }
    }
}

/// A node type's key without a value: its path and the wire names of its key parts. Generated keys have one
/// (`AccountKey::TYPE`); [`Db::insert_auto`] takes it for a type whose last key part the server assigns, and the
/// typed read of the answer takes the key from the answer's path. `K` is the generated key.
pub struct KeyType<K> {
    /// Slash-separated schema type path (for example `"Customer/Account"`).
    pub tpath: &'static str,
    /// Ordered wire names of this node type's own key parts.
    pub names: &'static [&'static str],
    key: std::marker::PhantomData<fn() -> K>,
}

impl<K> KeyType<K> {
    /// Used by generated code.
    pub const fn new(tpath: &'static str, names: &'static [&'static str]) -> Self {
        KeyType { tpath, names, key: std::marker::PhantomData }
    }

    /// The key of the node `path` names (the request form), whose types must be this type's. `read` is the
    /// generated key's `from_wire`.
    pub fn read(&self, path: &str, read: fn(&Value) -> std::result::Result<K, super::WireError>) -> Result<K> {
        if path.is_empty() {
            return Err(Error::Decode("the record has no path, so no key".into()));
        }
        let segments: Vec<&str> = path.split('/').collect();
        let types: Vec<&str> = segments.iter().step_by(2).copied().collect();
        if segments.len() % 2 == 1 || types.join("/") != self.tpath {
            return Err(Error::Decode(format!("the path {path:?} is not of a {} node", self.tpath)));
        }
        let names: Vec<String> = self.names.iter().map(|n| n.to_string()).collect();
        read(&key_of_path(&names, path)?).map_err(|e| Error::Decode(e.to_string()))
    }
}

impl<K> Clone for KeyType<K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K> Copy for KeyType<K> {}

impl<K> std::fmt::Debug for KeyType<K> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyType").field("tpath", &self.tpath).field("names", &self.names).finish()
    }
}

impl<K> NodeKey for KeyType<K> {
    fn tpath(&self) -> &'static str {
        self.tpath
    }
    fn to_wire(&self) -> Value {
        Value::Object(Map::new())
    }
    fn names(&self) -> Vec<String> {
        self.names.iter().map(|s| s.to_string()).collect()
    }
}

/// A generated draft or patch: the `fields` object of an insert or an update.
pub trait Fields {
    /// The `fields` object; a patch that clears a required field is refused here, before any send.
    fn to_fields(&self) -> std::result::Result<Map<String, Value>, super::WireError>;
    /// The `add` object of an update: the amounts to add to numeric fields (a generated patch of a type with
    /// numeric fields has it; the others add nothing).
    fn to_add(&self) -> Map<String, Value> {
        Map::new()
    }
}

/// The draft of an insert or a `put`: the fields of one new node. `Key` is the generated key of the node's type, so
/// a draft goes only to a node of its type.
pub trait Draft: Fields {
    /// Generated key type identifying the node type this draft creates.
    type Key: NodeKey;
}

/// A patch of an update, of the node type whose key is `Key`.
pub trait Patch: Fields {
    /// Generated key type identifying the node type this patch updates.
    type Key: NodeKey;
}

/// A key of a node type the code may insert. The generator implements it for the keys of the types its profile has
/// an `insert` grant on (every type for whole-schema code); the server still decides each write.
#[diagnostic::on_unimplemented(message = "the profile grants no insert of `{Self}`'s node type", label = "`insert` is not granted")]
pub trait CanInsert: NodeKey {}

/// A key of a node type the code may update (see [`CanInsert`]).
#[diagnostic::on_unimplemented(message = "the profile grants no update of `{Self}`'s node type", label = "`update` is not granted")]
pub trait CanUpdate: NodeKey {}

/// A key of a node type the code may delete, with what is under the node (see [`CanInsert`]).
#[diagnostic::on_unimplemented(message = "the profile grants no delete of `{Self}`'s node type", label = "`delete` is not granted")]
pub trait CanDelete: NodeKey {}

/// A key of a node type the code may `put`: it may insert it and update every field a new node sets.
#[diagnostic::on_unimplemented(
    message = "the profile grants no put (insert, and update of every field) of `{Self}`'s node type",
    label = "`put` is not granted"
)]
pub trait CanPut: NodeKey {}

/// The keys of a node's levels, root first, as a tuple: `(&customer,)`, `(&customer, &account)`. `Key` is the last
/// one, the node's own: what a write is allowed to do is a property of it.
pub trait Target {
    /// Leaf node key type at the end of this target path.
    type Key: NodeKey;
    /// Returns the level keys in order from aggregate root to target node.
    fn keys(&self) -> Vec<&dyn NodeKey>;
}

macro_rules! target {
    ($($parent:ident $i:tt),* ; $j:tt) => {
        impl<'a, $($parent: NodeKey,)* Last: NodeKey> Target for ($(&'a $parent,)* &'a Last,) {
            type Key = Last;
            fn keys(&self) -> Vec<&dyn NodeKey> {
                vec![$(self.$i as &dyn NodeKey,)* self.$j as &dyn NodeKey]
            }
        }
    };
}
target!(; 0);
target!(A 0; 1);
target!(A 0, B 1; 2);
target!(A 0, B 1, C 2; 3);
target!(A 0, B 1, C 2, D 3; 4);
target!(A 0, B 1, C 2, D 3, E 4; 5);
target!(A 0, B 1, C 2, D 3, E 4, F 5; 6);
target!(A 0, B 1, C 2, D 3, E 4, F 5, G 6; 7);
target!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7; 8);
target!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8; 9);
target!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9; 10);
target!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10; 11);

/// A watch of API 2, made by the generated `watch_..` functions (spec `sdk-dsl.md` 3.8); [`Db::changes`]
/// takes it. `C` is the sum of the read types of one watched type.
#[derive(Debug, Clone)]
pub struct Watching<C> {
    path: Path,
    change: PhantomData<fn() -> C>,
}

impl<C: AnyModel> CanWatch for Watching<C> {
    type Change = C;

    fn watch_path(&self) -> Path {
        self.path.clone()
    }
}

/// Used by the generated `watch_..` functions: the path of the levels, root first (a level's type name and
/// its key, `None` for any node of the level).
pub fn watching<C: AnyModel>(levels: &[(&str, Option<&dyn NodeKey>)]) -> Watching<C> {
    let mut out: Vec<String> = vec![];
    let mut refused = None;
    for (leaf, key) in levels {
        match key {
            None => out.push(format!("{}/*", encode_part(leaf))),
            Some(k) => match node_path(&[*k]) {
                Ok(p) => out.push(p),
                Err(e) => refused = Some(e.to_string()),
            },
        }
    }
    let path = match refused {
        Some(why) => Path::refusal(why),
        None => Path::from_text(&out.join("/")),
    };
    Watching { path, change: PhantomData }
}

/// A key of the node a `ref` field typed [`Ref<T>`](super::Ref) names. Generated code implements it
/// for the key of every node type the profile reads.
pub trait RefTo<T>: NodeKey {}

impl<T> super::Ref<T> {
    /// The value of a `ref` field: the keys of the levels the field stores, root first, as a tuple
    /// (`(&customer,)`, `(&customer, &account)`; a reference relative to the node, `ref ../Account`,
    /// stores only the levels below it).
    ///
    /// ```
    /// use oliviadb::v2::db::{NodeKey, RefTo};
    /// use oliviadb::v2::Ref;
    ///
    /// // Generated by `oliviadb codegen --lang rust --api 2`:
    /// struct Customer;
    /// struct CustomerKey { id: String }
    /// impl NodeKey for CustomerKey {
    ///     fn tpath(&self) -> &'static str { "Customer" }
    ///     fn to_wire(&self) -> serde_json::Value { serde_json::json!({ "id": self.id }) }
    /// }
    /// impl RefTo<Customer> for CustomerKey {}
    ///
    /// let owner = Ref::<Customer>::to((&CustomerKey { id: "C 1".into() },))?;
    /// assert_eq!(owner.key(), ["C 1"]);
    /// # Ok::<(), oliviadb::Error>(())
    /// ```
    ///
    /// The key of another node type does not compile:
    ///
    /// ```compile_fail
    /// use oliviadb::v2::db::{NodeKey, RefTo};
    /// use oliviadb::v2::Ref;
    ///
    /// struct Customer;
    /// struct AccountKey;
    /// impl NodeKey for AccountKey {
    ///     fn tpath(&self) -> &'static str { "Account" }
    ///     fn to_wire(&self) -> serde_json::Value { serde_json::json!({}) }
    /// }
    /// let owner = Ref::<Customer>::to((&AccountKey,));
    /// ```
    pub fn to<A: Target>(at: A) -> Result<super::Ref<T>>
    where
        A::Key: RefTo<T>,
    {
        // The reference is the path without the type names: every second segment.
        let path = node_path(&at.keys())?;
        let mut segments = path.split('/');
        let mut keys = vec![];
        while let (Some(_), Some(key)) = (segments.next(), segments.next()) {
            keys.push(key);
        }
        super::Wire::from_wire(&Value::String(keys.join("/"))).map_err(|e: super::WireError| Error::Config(e.0))
    }
}

/// The path of the node the keys name, root first (`Customer/C1/Account/A1`).
pub fn node_path(keys: &[&dyn NodeKey]) -> Result<String> {
    if keys.is_empty() {
        return Err(Error::Config("a node is named by at least one key".into()));
    }
    let mut out: Vec<String> = vec![];
    for k in keys {
        let Value::Object(mut wire) = k.to_wire() else {
            return Err(Error::Config("a key's wire form is an object".into()));
        };
        let twin = wire.remove("~");
        if wire.values().any(|v| v.as_str() == Some("")) {
            return Err(Error::Config(crate::error::EMPTY_KEY.into()));
        }
        // In the order the key declares its parts; a JSON object of `serde_json` is sorted by name.
        let mut level = k
            .names()
            .iter()
            .filter_map(|n| wire.get(n))
            .map(|p| {
                encode_part(&match p {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
            })
            .collect::<Vec<_>>()
            .join(",");
        if let Some(Value::String(t)) = twin {
            level.push('~');
            level.push_str(&encode_part(&t));
        }
        let t = k.tpath();
        out.push(encode_part(t.rsplit('/').next().unwrap_or(t)));
        if !level.is_empty() {
            out.push(level);
        }
    }
    Ok(out.join("/"))
}

/// A comparison in a condition: any of `eq`, `ne`, `gt`, `ge`, `lt`, `le` (at least one).
#[derive(Debug, Clone, PartialEq)]
pub struct Cmp<T> {
    /// Field must equal this value.
    pub eq: Option<T>,
    /// Field must not equal this value.
    pub ne: Option<T>,
    /// Field must be strictly greater than this value.
    pub gt: Option<T>,
    /// Field must be greater than or equal to this value.
    pub ge: Option<T>,
    /// Field must be strictly less than this value.
    pub lt: Option<T>,
    /// Field must be less than or equal to this value.
    pub le: Option<T>,
}

impl<T> Default for Cmp<T> {
    fn default() -> Self {
        Cmp { eq: None, ne: None, gt: None, ge: None, lt: None, le: None }
    }
}

impl<T> Cmp<T> {
    /// Equal to `v`.
    pub fn eq(v: T) -> Self {
        Cmp { eq: Some(v), ..Default::default() }
    }
    /// At least `v`.
    pub fn ge(v: T) -> Self {
        Cmp { ge: Some(v), ..Default::default() }
    }
    /// Greater than `v`.
    pub fn gt(v: T) -> Self {
        Cmp { gt: Some(v), ..Default::default() }
    }
    /// At most `v`.
    pub fn le(v: T) -> Self {
        Cmp { le: Some(v), ..Default::default() }
    }
    /// Less than `v`.
    pub fn lt(v: T) -> Self {
        Cmp { lt: Some(v), ..Default::default() }
    }
}

impl<T: super::Wire> Cmp<T> {
    /// The comparison on the wire: the object of its members.
    pub fn to_wire(&self) -> Value {
        let mut m = Map::new();
        for (k, v) in [("eq", &self.eq), ("ne", &self.ne), ("gt", &self.gt), ("ge", &self.ge), ("lt", &self.lt), ("le", &self.le)] {
            if let Some(v) = v {
                m.insert(k.into(), v.to_wire());
            }
        }
        Value::Object(m)
    }
}

/// A generated condition on a node type (`AccountCond`): the fields the profile shows, each a [`Cmp`] or none.
pub trait Cond {
    /// Serializes this typed condition into its wire field-predicate map.
    fn to_cond(&self) -> Map<String, Value>;
}

impl Condition {
    /// The condition of a generated `...Cond` object, with a name a refusal reports.
    pub fn of(name: Option<&str>, c: &dyn Cond) -> Result<Condition> {
        let cond = c.to_cond();
        if cond.is_empty() || cond.values().any(|v| v.as_object().is_some_and(|o| o.is_empty())) {
            return Err(Error::Config("a condition has at least one field, and a comparison at least one of eq, ne, gt, ge, lt, le".into()));
        }
        Ok(Condition { name: name.map(String::from), cond })
    }
}

/// One condition of `where` or `after` (4.11): the node's field values (a value, or a comparison such as
/// `{"ge": "0"}`), with a name a refusal reports as `condition_name`.
#[derive(Debug, Clone, PartialEq)]
pub struct Condition {
    /// Optional caller-assigned name reported in `condition_name` on refusal.
    pub name: Option<String>,
    /// Wire field comparison object evaluated by the server.
    pub cond: Map<String, Value>,
}

impl Condition {
    pub(crate) fn wire(&self) -> Value {
        let mut o = Map::new();
        if let Some(n) = &self.name {
            o.insert("name".into(), n.clone().into());
        }
        o.insert("cond".into(), Value::Object(self.cond.clone()));
        Value::Object(o)
    }
}

/// The conditions a write states in the same transaction.
#[derive(Debug, Clone, Default)]
pub struct Guards {
    /// Pre-write conditions that must hold on the node before the write runs.
    pub where_: Vec<Condition>,
    /// Post-write conditions that must hold on the node after an update runs.
    pub after: Vec<Condition>,
    /// Require the node to remain unchanged since this store version (412 otherwise).
    pub if_version: Option<Version>,
    /// With `if_version`: nothing below the node changed either.
    pub aggregate: bool,
    /// Answer the node's values after the update.
    pub returning: bool,
    /// Answer these fields only (wire names).
    pub returning_fields: Vec<String>,
    /// A delete of a node that is missing deletes nothing.
    pub if_exists: bool,
    /// Conditions the schema declares on the node's type ([`Guards::require`]).
    pub require: Vec<(&'static str, &'static str)>,
}

impl Guards {
    /// A condition the schema declares on the node's type must hold (`spec/native-protocol.md` 4.11,
    /// capability `txn.require`); the client refuses one of another type before sending anything.
    pub fn require<C: crate::dsl::DeclaredCondition>(mut self, c: C) -> Guards {
        self.require.push((C::TPATH, c.name()));
        self
    }

    fn put_into(&self, op: &mut Map<String, Value>, update: bool) -> Result<()> {
        if !self.require.is_empty() {
            let node = crate::dsl::type_of(op.get("path").and_then(Value::as_str).unwrap_or(""));
            if let Some((tpath, name)) = self.require.iter().find(|(t, _)| *t != node) {
                return Err(Error::Config(format!("require: {name} is a condition of {tpath}, not of {node}")));
            }
            op.insert("require".into(), self.require.iter().map(|(_, n)| Value::from(*n)).collect());
        }
        if !self.where_.is_empty() {
            op.insert("where".into(), self.where_.iter().map(Condition::wire).collect());
        }
        match (&self.if_version, self.aggregate) {
            (Some(v), a) => {
                op.insert("if_version".into(), v.to_string().into());
                if a {
                    op.insert("scope".into(), "aggregate".into());
                }
            }
            (None, true) => return Err(Error::Config("aggregate: give if_version too".into())),
            _ => {}
        }
        if !update {
            if !self.after.is_empty() || self.returning || !self.returning_fields.is_empty() {
                return Err(Error::Config("a delete has no after or returning".into()));
            }
            if self.if_exists {
                op.insert("if_exists".into(), true.into());
            }
            return Ok(());
        }
        if !self.after.is_empty() {
            op.insert("after".into(), self.after.iter().map(Condition::wire).collect());
        }
        if !self.returning_fields.is_empty() {
            op.insert("returning".into(), self.returning_fields.iter().cloned().collect());
        } else if self.returning {
            op.insert("returning".into(), true.into());
        }
        Ok(())
    }
}

/// What one operation of a write did.
#[derive(Debug, Clone, PartialEq)]
pub struct OpResult {
    /// Operation name reported by the server (`insert`, `update`, `delete`, ...).
    pub op: String,
    /// Canonical path of the affected node, if applicable.
    pub path: Option<String>,
    /// The values `returning` asked for.
    pub values: Option<Value>,
}

impl OpResult {
    /// What happened to the node (`sdk-dsl.md` 3.10).
    pub fn outcome(&self) -> crate::model::Outcome {
        crate::model::db::outcome_of(&self.op)
    }

    /// The typed key of the node (`sdk-dsl.md` 3.10): its own key parts, also the one the server assigned,
    /// and a twin's identity. `w.results[step].node_key(NoteKey::TYPE, NoteKey::from_wire)`.
    pub fn node_key<K>(&self, ty: KeyType<K>, read: fn(&Value) -> std::result::Result<K, super::WireError>) -> Result<K> {
        ty.read(self.path.as_deref().unwrap_or(""), read)
    }
}

/// A write's answer: the version it was committed at, one result per operation, and `replayed`.
#[derive(Debug, Clone, PartialEq)]
pub struct Written {
    /// Store version at which the transaction committed.
    pub version: Version,
    /// Per-operation commit results in transaction order.
    pub results: Vec<OpResult>,
    /// A transaction sent under an idempotency key that answered the stored result; `None` without a key.
    pub replayed: Option<bool>,
}

impl Written {
    fn from_wire(v: &Value) -> Result<Written> {
        let version = Version::member(v, "version").map_err(|e| Error::Decode(e.to_string()))?;
        let results = v["results"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|r| OpResult {
                        op: r["op"].as_str().unwrap_or("").to_string(),
                        path: r["path"].as_str().map(String::from),
                        values: r.get("values").filter(|x| !x.is_null()).cloned(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Written { version, results, replayed: v["replayed"].as_bool() })
    }

    /// The node an operation answered (`returning`), as the generated read type the handle names.
    pub fn get<T>(&self, h: &Handle<T>) -> Result<T> {
        let values = self
            .results
            .get(h.index)
            .and_then(|r| r.values.clone())
            .ok_or_else(|| Error::Decode(format!("operation {} answered no values (ask for returning)", h.index)))?;
        let key = match self.results[h.index].path.as_deref() {
            Some(p) => key_of_path(&h.names, p)?,
            None => h.key.clone(),
        };
        let node = serde_json::json!({ "key": key, "fields": values });
        (h.read)(&node).map_err(|e| Error::Decode(e.0))
    }
}

/// The key object of the node an answer's `path` names: the last level's parts in the order of `names`, and
/// `~ordinal` of a twin. An auto-key insert learns its key this way.
fn key_of_path(names: &[String], path: &str) -> Result<Value> {
    let last = path.rsplit('/').next().unwrap_or("");
    let (text, twin) = match last.split_once('~') {
        Some((a, b)) => (a, Some(b)),
        None => (last, None),
    };
    let parts: Vec<&str> = if names.is_empty() && text.is_empty() { Vec::new() } else { text.split(',').collect() };
    if parts.len() != names.len() {
        return Err(Error::Decode(format!("the answer's path {path:?} has {} key parts, {} expected", parts.len(), names.len())));
    }
    let mut m = Map::new();
    for (n, p) in names.iter().zip(parts) {
        m.insert(n.clone(), decode_part(p).map_err(|e| Error::Decode(e.to_string()))?.into());
    }
    if let Some(t) = twin {
        m.insert("~".into(), decode_part(t).map_err(|e| Error::Decode(e.to_string()))?.into());
    }
    Ok(Value::Object(m))
}

/// An operation of a transaction whose `returning` values are read as `T` after the commit.
pub struct Handle<T> {
    index: usize,
    read: fn(&Value) -> std::result::Result<T, super::WireError>,
    key: Value,
    names: Vec<String>,
}

/// The operations of one transaction.
#[derive(Default)]
pub struct Txn<'a> {
    ops: Vec<Value>,
    /// Set when the transaction is sent: a later operation would reach nobody.
    sealed: std::sync::atomic::AtomicBool,
    idempotency_key: Option<String>,
    handle: Option<String>,
    /// The handle reads go through; `None` in a `Txn` made with `Txn::default`.
    db: Option<&'a Db>,
    attempt: usize,
    /// The (path, version) pairs this run read itself: only such a version makes a run repeatable.
    seen: Vec<(String, String)>,
    bound: Vec<String>,
}

impl std::fmt::Debug for Txn<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Txn").field("ops", &self.ops).field("attempt", &self.attempt).finish_non_exhaustive()
    }
}

/// A value bound by [`Txn::update_as`]: a later [`Txn::insert_bound`] uses it as a key part, and the
/// answer holds it ([`BoundValue::value_in`]).
#[derive(Debug, Clone)]
pub struct BoundValue {
    name: String,
    op: usize,
    field: String,
}

impl BoundValue {
    /// The new value of the field, as the server sent it.
    pub fn value_in<'w>(&self, w: &'w Written) -> Option<&'w Value> {
        w.results.get(self.op)?.values.as_ref()?.get(&self.field)
    }
}

impl Txn<'_> {
    fn add(&mut self, op: Value) -> Result<()> {
        if *self.sealed.get_mut() {
            return Err(Error::Config("the transaction was already sent: an operation added now would never reach the server".into()));
        }
        self.ops.push(op);
        Ok(())
    }

    /// No operation is taken from here on.
    #[cfg(feature = "async")]
    pub(super) fn seal(&self) {
        self.sealed.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// What `send` sends of this transaction, without the handle it reads with.
    #[cfg(feature = "async")]
    pub(super) fn detached(&self) -> Txn<'static> {
        Txn { ops: self.ops.clone(), idempotency_key: self.idempotency_key.clone(), handle: self.handle.clone(), ..Txn::default() }
    }

    /// The number of the run of the closure in [`Db::run_txn`] (1, then 2, ... after each 412): a
    /// closure that is run again sees it, and must not repeat side effects.
    pub fn attempt(&self) -> usize {
        self.attempt
    }

    /// Read a node now, with its version. The read is **not part of the transaction**: the commit does
    /// not depend on it unless the version is given to [`Txn::unchanged_since`] or `if_version`. For a read the
    /// commit checks use [`Txn::read`].
    pub fn peek<T>(&mut self, read: fn(&Value) -> std::result::Result<T, super::WireError>, keys: &[&dyn NodeKey]) -> Result<Versioned<T>> {
        let db = self.db.ok_or_else(|| Error::Config("this Txn has no handle to read with: use Db::transaction or Db::run_txn".into()))?;
        let v = db.get_versioned(read, keys)?;
        self.seen.push((node_path(keys)?, v.version.to_string()));
        Ok(v)
    }

    /// [`Txn::peek`] whose node is part of the transaction: the commit fails with a 412 when the node
    /// changed after this read (spec `sdk-dsl.md` 3), and [`Db::run_txn`] then runs the closure again.
    /// What is under the node is not covered: [`Txn::unchanged_since_aggregate`] covers it.
    pub fn read<T>(&mut self, read: fn(&Value) -> std::result::Result<T, super::WireError>, keys: &[&dyn NodeKey]) -> Result<Versioned<T>> {
        let v = self.peek(read, keys)?;
        self.unchanged_since(keys, v.version)?;
        Ok(v)
    }

    /// The number of the step just made: the place of its result in [`Written::results`].
    pub fn last_step(&self) -> Result<usize> {
        self.ops.len().checked_sub(1).ok_or_else(|| Error::Decode("the transaction has no step yet".into()))
    }

    /// The transaction applies only if the node is as it was at `version` (412 otherwise).
    pub fn unchanged_since(&mut self, keys: &[&dyn NodeKey], version: Version) -> Result<()> {
        let mut o = Self::op("unchanged", keys)?;
        o.insert("since".into(), version.to_string().into());
        self.add(Value::Object(o))?;
        Ok(())
    }

    /// The transaction applies only if the node **and everything under it** is as it was at `version`:
    /// a child added, changed or removed since is a change (412). The server refuses it under a profile
    /// with `rows` rules in the aggregate and above 100,000 nodes.
    pub fn unchanged_since_aggregate(&mut self, keys: &[&dyn NodeKey], version: Version) -> Result<()> {
        let mut o = Self::op("unchanged", keys)?;
        o.insert("since".into(), version.to_string().into());
        o.insert("scope".into(), "aggregate".into());
        self.add(Value::Object(o))?;
        Ok(())
    }

    /// Read the node, give its model to `f`, and write the patch `f` returns on the condition that the
    /// node is unchanged since the read. `None` writes nothing, and the transaction still depends on the read.
    pub fn update_checked<T, P, K>(
        &mut self,
        read: fn(&Value) -> std::result::Result<T, super::WireError>,
        at: K,
        f: impl FnOnce(&T) -> Option<P>,
    ) -> Result<()>
    where
        P: Patch,
        K: Target<Key = P::Key>,
        K::Key: CanUpdate,
    {
        let keys = &at.keys()[..];
        let v = self.peek(read, keys)?;
        match f(&v.model) {
            None => self.unchanged_since(keys, v.version),
            Some(patch) => {
                let g = Guards { if_version: Some(v.version), ..Guards::default() };
                self.update_at(&patch, keys, &g)
            }
        }
    }

    /// A precondition on field values (`t.check(&[&key], &LedgerCond { .. })`): the transaction fails
    /// with 412, and [`Db::run_txn`] does not run it again, when a field differs. Changes of other
    /// fields do not count.
    pub fn check(&mut self, keys: &[&dyn NodeKey], cond: &dyn Cond) -> Result<()> {
        let c = Condition::of(None, cond)?;
        let mut o = Self::op("check", keys)?;
        o.insert("where".into(), Value::Object(c.cond));
        self.add(Value::Object(o))?;
        Ok(())
    }

    /// An update whose `add` of `field` (the wire name) is bound to `name` (letters, digits, `_`): a
    /// later [`Txn::insert_bound`] of this transaction uses the new value as its key, without a read.
    pub fn update_as<P: Patch, K: Target<Key = P::Key>>(&mut self, patch: &P, at: K, name: &str, field: &str) -> Result<BoundValue>
    where
        K::Key: CanUpdate,
    {
        if !patch.to_add().contains_key(field) {
            return Err(Error::Config(format!("update_as: the patch has no add of {field}")));
        }
        self.update_at(patch, &at.keys(), &Guards::default())?;
        let Some(Value::Object(o)) = self.ops.last_mut() else { unreachable!("an operation was just pushed") };
        o.insert("as".into(), serde_json::json!({ name: field }));
        self.bound.push(name.to_string());
        Ok(BoundValue { name: name.to_string(), op: self.ops.len() - 1, field: field.to_string() })
    }

    /// `draft` as a new node whose last key part (one integer or decimal) is the value bound by
    /// [`Txn::update_as`] earlier in this transaction. `ty` and `parents` as for [`Txn::insert_auto`].
    pub fn insert_bound<D: Draft>(&mut self, draft: &D, bound: &BoundValue, ty: &KeyType<D::Key>, parents: &[&dyn NodeKey]) -> Result<()>
    where
        D::Key: CanInsert,
    {
        if !self.bound.contains(&bound.name) {
            return Err(Error::Config(format!("${} is not bound in this transaction", bound.name)));
        }
        let mut op = Self::auto_op(draft, ty, parents)?;
        let path = op["path"].as_str().and_then(|p| p.strip_suffix('+')).expect("an auto path ends in +");
        op["path"] = format!("{path}${}", bound.name).into();
        self.add(op)?;
        Ok(())
    }

    /// Whether another run can succeed: the version the refused operation states was read by this run.
    /// A version the caller gave is the same in every run (OliviaDB/oliviadb#351).
    fn may_run_again(&self, op_index: Option<usize>) -> bool {
        let guards: Vec<Option<(&str, &str)>> =
            self.ops.iter().map(|op| Some((op["path"].as_str()?, op.get("since").or_else(|| op.get("if_version"))?.as_str()?))).collect();
        let read = |g: &(&str, &str)| self.seen.iter().any(|s| s.0 == g.0 && s.1 == g.1);
        match op_index.filter(|i| *i < guards.len()) {
            Some(i) => guards[i].as_ref().is_some_and(read),
            None => guards.iter().any(Option::is_some) && guards.iter().flatten().all(read),
        }
    }

    /// Send the transaction under this transaction handle ([`crate::new_txn_id`], stored by the caller),
    /// so that [`Db::outcome`] can be asked about it (capability `txn.id`).
    pub fn txn_id(&mut self, txn_id: impl Into<String>) {
        self.handle = Some(txn_id.into());
    }

    /// Send the transaction under this idempotency key (1 to 255 characters).
    pub fn idempotency_key(&mut self, key: &str) -> Result<()> {
        let n = key.chars().count();
        if !(1..=255).contains(&n) {
            return Err(Error::Config("idempotency key: 1 to 255 characters".into()));
        }
        self.idempotency_key = Some(key.to_string());
        Ok(())
    }

    fn op(kind: &str, keys: &[&dyn NodeKey]) -> Result<Map<String, Value>> {
        let mut o = Map::new();
        o.insert("op".into(), kind.into());
        o.insert("path".into(), node_path(keys)?.into());
        Ok(o)
    }

    /// The operations collected, for a caller that sends them in several transactions.
    pub(super) fn into_ops(self) -> Vec<Value> {
        self.ops
    }

    /// An insert of `draft` at the node the keys name (the last key is the new node's).
    pub fn insert<D: Draft, T: Target<Key = D::Key>>(&mut self, draft: &D, at: T) -> Result<()>
    where
        T::Key: CanInsert,
    {
        self.insert_at(draft, &at.keys())
    }

    fn insert_at(&mut self, draft: &dyn Fields, keys: &[&dyn NodeKey]) -> Result<()> {
        let mut o = Self::op("insert", keys)?;
        o.insert("fields".into(), Value::Object(draft.to_fields().map_err(|e| Error::Config(e.0))?));
        self.add(Value::Object(o))?;
        Ok(())
    }

    /// An update with conditions.
    pub fn update<P: Patch, T: Target<Key = P::Key>>(&mut self, patch: &P, at: T, g: &Guards) -> Result<()>
    where
        T::Key: CanUpdate,
    {
        self.update_at(patch, &at.keys(), g)
    }

    fn update_at(&mut self, patch: &dyn Fields, keys: &[&dyn NodeKey], g: &Guards) -> Result<()> {
        let fields = patch.to_fields().map_err(|e| Error::Config(e.0))?;
        let add = patch.to_add();
        if fields.is_empty() && add.is_empty() {
            return Err(Error::Config("the patch sets and adds no field (a member left out stays)".into()));
        }
        let mut o = Self::op("update", keys)?;
        if !fields.is_empty() || add.is_empty() {
            o.insert("fields".into(), Value::Object(fields));
        }
        if !add.is_empty() {
            o.insert("add".into(), Value::Object(add));
        }
        g.put_into(&mut o, true)?;
        self.add(Value::Object(o))?;
        Ok(())
    }

    /// An update whose node comes back as the type `read` builds (`Account::from_wire`).
    pub fn update_returning<P: Patch, K: Target<Key = P::Key>, T>(
        &mut self,
        patch: &P,
        at: K,
        g: &Guards,
        read: fn(&Value) -> std::result::Result<T, super::WireError>,
    ) -> Result<Handle<T>>
    where
        K::Key: CanUpdate,
    {
        let keys = &at.keys()[..];
        let mut g = g.clone();
        if g.returning_fields.is_empty() {
            g.returning = true;
        }
        self.update_at(patch, keys, &g)?;
        let last = keys.last().expect("node_path refused an empty list");
        Ok(Handle { index: self.ops.len() - 1, read, key: last.to_wire(), names: last.names() })
    }

    /// An insert whose node comes back as the type `read` builds (`returning`).
    pub fn insert_returning<D: Draft, K: Target<Key = D::Key>, T>(
        &mut self,
        draft: &D,
        at: K,
        read: fn(&Value) -> std::result::Result<T, super::WireError>,
    ) -> Result<Handle<T>>
    where
        K::Key: CanInsert,
    {
        let keys = &at.keys()[..];
        self.insert_at(draft, keys)?;
        self.returning_last(keys, read)
    }

    fn returning_last<T>(&mut self, keys: &[&dyn NodeKey], read: fn(&Value) -> std::result::Result<T, super::WireError>) -> Result<Handle<T>> {
        let Some(Value::Object(o)) = self.ops.last_mut() else { unreachable!("an operation was just pushed") };
        o.insert("returning".into(), true.into());
        let last = keys.last().expect("node_path refused an empty list");
        Ok(Handle { index: self.ops.len() - 1, read, key: last.to_wire(), names: last.names() })
    }

    fn auto_op<K>(draft: &dyn Fields, ty: &KeyType<K>, parents: &[&dyn NodeKey]) -> Result<Value> {
        let above = if parents.is_empty() { String::new() } else { format!("{}/", node_path(parents)?) };
        let t = ty.tpath;
        let mut o = Map::new();
        o.insert("op".into(), "insert".into());
        o.insert("path".into(), format!("{above}{}/+", encode_part(t.rsplit('/').next().unwrap_or(t))).into());
        o.insert("fields".into(), Value::Object(draft.to_fields().map_err(|e| Error::Config(e.0))?));
        Ok(Value::Object(o))
    }

    /// An insert of a node whose last key part the server assigns (`auto per_parent`): the operation goes to
    /// `.../Type/+`. The new node's path is in the answer ([`OpResult::path`]).
    pub fn insert_auto<D: Draft>(&mut self, draft: &D, ty: &KeyType<D::Key>, parents: &[&dyn NodeKey]) -> Result<()>
    where
        D::Key: CanInsert,
    {
        self.add(Self::auto_op(draft, ty, parents)?)?;
        Ok(())
    }

    /// [`Txn::insert_auto`] whose node comes back as the type `read` builds; its key is taken from the answer's path.
    pub fn insert_auto_returning<D: Draft, T>(
        &mut self,
        draft: &D,
        ty: &KeyType<D::Key>,
        parents: &[&dyn NodeKey],
        read: fn(&Value) -> std::result::Result<T, super::WireError>,
    ) -> Result<Handle<T>>
    where
        D::Key: CanInsert,
    {
        self.insert_auto(draft, ty, parents)?;
        self.returning_last(&[ty], read)
    }

    /// A `put`: `draft` as the node the keys name, updating it when it is there and inserting it when it is not
    /// (native-protocol.md 4.11); the answer's op says which.
    pub fn put<D: Draft, T: Target<Key = D::Key>>(&mut self, draft: &D, at: T, g: &Guards) -> Result<()>
    where
        T::Key: CanPut,
    {
        self.put_at(draft, &at.keys(), g)
    }

    fn put_at(&mut self, draft: &dyn Fields, keys: &[&dyn NodeKey], g: &Guards) -> Result<()> {
        let mut o = Self::op("put", keys)?;
        o.insert("fields".into(), Value::Object(draft.to_fields().map_err(|e| Error::Config(e.0))?));
        g.put_into(&mut o, true)?;
        self.add(Value::Object(o))?;
        Ok(())
    }

    /// [`Txn::put`] whose node comes back as the type `read` builds.
    pub fn put_returning<D: Draft, K: Target<Key = D::Key>, T>(
        &mut self,
        draft: &D,
        at: K,
        g: &Guards,
        read: fn(&Value) -> std::result::Result<T, super::WireError>,
    ) -> Result<Handle<T>>
    where
        K::Key: CanPut,
    {
        let keys = &at.keys()[..];
        let mut g = g.clone();
        if g.returning_fields.is_empty() {
            g.returning = true;
        }
        self.put_at(draft, keys, &g)?;
        let last = keys.last().expect("node_path refused an empty list");
        Ok(Handle { index: self.ops.len() - 1, read, key: last.to_wire(), names: last.names() })
    }

    /// A delete.
    pub fn delete<T: Target>(&mut self, at: T, g: &Guards) -> Result<()>
    where
        T::Key: CanDelete,
    {
        let keys = &at.keys()[..];
        let mut o = Self::op("delete", keys)?;
        g.put_into(&mut o, false)?;
        self.add(Value::Object(o))?;
        Ok(())
    }
}

/// Puts on a `condition-failed` refusal the condition of the request it is about ([`Error::failed`]):
/// the server names the operation (`op_index`), the list (`phase`) and the place in it (`condition`).
fn name_condition(mut e: Error, ops: &[Value]) -> Error {
    if let Error::Api(p) = &mut e {
        if p.short_kind() == "condition-failed" {
            if let Some(m) = p.members.as_deref_mut() {
                m.failed = m
                    .op_index
                    .and_then(|i| ops.get(usize::try_from(i).ok()?))
                    .and_then(|op| op[m.phase.as_deref()?].get(usize::try_from(m.condition_index?).ok()?))
                    .cloned();
            }
        }
    }
    e
}

/// A key of a transaction that is sent again safely (OliviaDB/oliviadb#322): the operation it is for
/// (a member of an enum, `Post`) and the value that tells one such operation from another. The wire
/// key is `post:r1` in every SDK: the member's name in lower case without underscores, `:`, the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdempotencyKey(String);

impl IdempotencyKey {
    /// Builds an idempotency key scoped by `scope` and application identifier `value`.
    pub fn new(scope: impl std::fmt::Debug, value: &str) -> IdempotencyKey {
        let name = format!("{scope:?}").replace('_', "").to_lowercase();
        IdempotencyKey(format!("{name}:{value}"))
    }
}

impl std::ops::Deref for IdempotencyKey {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

/// What a read is as of: a version (of a write or a read before) or a moment.
#[derive(Debug, Clone, PartialEq)]
pub enum AsOf {
    /// Read at an exact historical store version.
    Version(Version),
    /// Read at the state effective at this wall-clock UTC instant.
    Time(std::time::SystemTime),
}

impl AsOf {
    /// As the request's `as_of` gives it.
    pub(super) fn text(self) -> String {
        match self {
            AsOf::Version(v) => v.to_string(),
            AsOf::Time(t) => crate::dsl::rfc3339_utc(t),
        }
    }
}

impl From<Version> for AsOf {
    fn from(v: Version) -> AsOf {
        AsOf::Version(v)
    }
}

impl From<std::time::SystemTime> for AsOf {
    fn from(t: std::time::SystemTime) -> AsOf {
        AsOf::Time(t)
    }
}

/// One path of [`Db::get_many`].
pub struct BatchItem<T> {
    /// The path asked for.
    pub path: String,
    /// The node, or this path's own refusal (403 not granted, 404 not there).
    pub value: Result<T>,
}

/// The answer of [`Db::get_many`]: one item per path, in the order asked, read at one version.
pub struct BatchAnswer<T> {
    /// Results in the exact order of the requested paths.
    pub items: Vec<BatchItem<T>>,
    /// Store version at which the batch snapshot was read.
    pub version: Version,
}

/// One hit of a search, the best first.
#[derive(Debug, Clone, PartialEq)]
pub struct Scored<T> {
    /// Relevance or similarity score returned by the server.
    pub score: f64,
    /// Decoded matched node value.
    pub value: T,
}

/// What [`Db::vector_search`] looks near: a text the server embeds with the index's model, or a vector.
#[derive(Debug, Clone, Copy)]
pub enum Near<'a> {
    /// Query text embedded on the server with the index's configured model.
    Text(&'a str),
    /// Precomputed dense query vector.
    Vector(&'a [f32]),
}

impl<'a> From<&'a str> for Near<'a> {
    fn from(t: &'a str) -> Near<'a> {
        Near::Text(t)
    }
}

impl<'a> From<&'a [f32]> for Near<'a> {
    fn from(v: &'a [f32]) -> Near<'a> {
        Near::Vector(v)
    }
}

/// A node and what is under it, read from one state ([`Db::get_tree`], spec `sdk-dsl.md` 3.6).
#[derive(Debug, Clone)]
pub struct Tree<T> {
    /// Decoded root node of the fetched subtree (including its loaded children).
    pub value: T,
    /// The version of the state the whole tree was read from.
    pub version: Version,
    /// The listings the server cut (`each`, or more than 1000 nodes): the listing's path and where it goes on.
    pub cuts: std::collections::BTreeMap<String, String>,
}

impl<T> Tree<T> {
    /// Returns `true` when the server returned the entire subtree with no truncated child listings.
    pub fn complete(&self) -> bool {
        self.cuts.is_empty()
    }

    /// What the tree left out of `listing` (a generated `list_..` under a node of the tree), as a listing that
    /// starts behind the last node the tree holds; `None` when the tree holds all of it. It is read at the
    /// tree's state; without `as_of allowed` as the data are now, and its page says so.
    pub fn rest<M, B: super::listing::Bound, C: Cond>(&self, listing: super::Listing<M, B, C>) -> Option<super::Listing<M, B, C>> {
        listing.rest(&self.cuts, self.version)
    }
}

/// The nodes of the type `leaf` under `node` of a tree answer (generated subtree types).
pub fn under<T>(node: &Value, leaf: &str, read: fn(&Value) -> std::result::Result<T, super::WireError>) -> std::result::Result<Vec<T>, super::WireError> {
    node["children"][leaf].as_array().into_iter().flatten().map(read).collect()
}

/// Sends version 2 keys, drafts, patches and finds over an HTTP or native connection.
pub struct Db {
    #[allow(deprecated)] // v2::Db delegates transport internally to dsl::Db
    db: crate::dsl::Db,
}

/// A node and the version it was read at; [`Guards::if_version`] takes it.
#[derive(Debug, Clone)]
pub struct Versioned<T> {
    /// Decoded node value.
    pub model: T,
    /// Store version at which [`model`](Self::model) was read.
    pub version: Version,
}

impl Db {
    /// Creates a typed v2 database handle over HTTP or native connection `c`.
    #[allow(deprecated)] // v2::Db delegates transport internally to dsl::Db
    pub fn new(c: impl Into<Conn>) -> Db {
        Db { db: crate::dsl::Db::new(c.into()) }
    }

    /// The changes under the paths (spec `sdk-dsl.md` 8): `db.changes(w).from(position).stream()`
    /// is the same stream as [`crate::dsl::Watch::stream`], on HTTP and the native protocol.
    pub fn changes<W: CanWatch>(&self, w: W) -> Watch<'_, W::Change> {
        self.db.watch(w)
    }

    /// The node the keys name, as the generated read type (`Account::from_wire`) shows it.
    pub fn get<T>(&self, read: fn(&Value) -> std::result::Result<T, super::WireError>, keys: &[&dyn NodeKey]) -> Result<T> {
        self.get_at(read, &node_path(keys)?, None)
    }

    pub(super) fn get_at<T>(&self, read: fn(&Value) -> std::result::Result<T, super::WireError>, path: &str, as_of: Option<String>) -> Result<T> {
        let v = self.db.conn().v2_read(path, as_of)?;
        read(&v).map_err(|e| Error::Decode(e.0))
    }

    /// [`Db::get`] and the version the node was read at: `if_version` of a later write refuses it (412)
    /// when the node changed since (spec native-protocol.md 4.11).
    pub fn get_versioned<T>(&self, read: fn(&Value) -> std::result::Result<T, super::WireError>, keys: &[&dyn NodeKey]) -> Result<Versioned<T>> {
        self.versioned_at(read, &node_path(keys)?)
    }

    pub(super) fn versioned_at<T>(&self, read: fn(&Value) -> std::result::Result<T, super::WireError>, path: &str) -> Result<Versioned<T>> {
        let v = self.db.conn().v2_read(path, None)?;
        let model = read(&v).map_err(|e| Error::Decode(e.0))?;
        Ok(Versioned { model, version: Version::member(&v, "version").map_err(|e| Error::Decode(e.to_string()))? })
    }

    /// [`Db::get`] of the state at a version or a moment (`get_as_of(.., SystemTime::now(), ..)`,
    /// `get_as_of(.., written.version, ..)`): a time reads the newest state at or before it (spec
    /// native-protocol.md 4.10; the profile must say `as_of allowed`; OliviaDB/oliviadb#325).
    pub fn get_as_of<T>(&self, read: fn(&Value) -> std::result::Result<T, super::WireError>, keys: &[&dyn NodeKey], as_of: impl Into<AsOf>) -> Result<T> {
        self.get_at(read, &node_path(keys)?, Some(as_of.into().text()))
    }

    /// The node the keys name with what is under it, as the generated subtree type holds it, from one state
    /// (`?tree=true`; the profile must `get` the node's `**`). `each` keeps the first children of every listing
    /// under the node; what is left out is in [`Tree::cuts`] ([`Tree::rest`]).
    pub fn get_tree<T>(&self, read: fn(&Value) -> std::result::Result<T, super::WireError>, keys: &[&dyn NodeKey], each: Option<u32>) -> Result<Tree<T>> {
        self.tree_at(read, &node_path(keys)?, each, None)
    }

    /// [`Db::get_tree`] of the state at a version or a moment.
    pub fn get_tree_as_of<T>(
        &self,
        read: fn(&Value) -> std::result::Result<T, super::WireError>,
        keys: &[&dyn NodeKey],
        each: Option<u32>,
        as_of: impl Into<AsOf>,
    ) -> Result<Tree<T>> {
        self.tree_at(read, &node_path(keys)?, each, Some(as_of.into().text()))
    }

    pub(super) fn tree_at<T>(
        &self,
        read: fn(&Value) -> std::result::Result<T, super::WireError>,
        path: &str,
        each: Option<u32>,
        as_of: Option<String>,
    ) -> Result<Tree<T>> {
        let mut q: Vec<(&'static str, String)> = vec![("tree", "true".into())];
        q.extend(each.map(|n| ("each", n.to_string())));
        q.extend(as_of.map(|v| ("as_of", v)));
        let v = self.db.conn().v2_tree(path, &q)?;
        let value = read(&v).map_err(|e| Error::Decode(e.0))?;
        let version = Version::member(&v, "version").map_err(|e| Error::Decode(e.to_string()))?;
        let next = v["next"].as_object().into_iter().flatten();
        let cuts = next.filter_map(|(k, n)| Some((k.clone(), n.as_str()?.to_string()))).collect();
        Ok(Tree { value, version, cuts })
    }

    /// One page of a listing (the generated `list_..` functions).
    pub fn list<T, B, C>(&self, listing: &super::Listing<T, B, C>) -> Result<super::Page<T>> {
        super::listing::page(self.db.conn(), listing)
    }

    /// The page after `page`, or `None` after the last.
    pub fn next<T>(&self, page: &super::Page<T>) -> Result<Option<super::Page<T>>> {
        super::listing::next(self.db.conn(), page)
    }

    /// Every item of the listing, a page at a time. It reads to the end: a page that cannot be read is the
    /// last item, an error.
    pub fn all<T, B, C>(&self, listing: &super::Listing<T, B, C>) -> super::listing::All<'_, T> {
        super::listing::all(self.db.conn(), listing)
    }

    /// The nodes the field of `include` names in the items of `page`, each read once
    /// (`POST /v1/aggregates:batchGet`, 100 in a request), at the page's version when the profile says
    /// `as_of allowed` (spec `sdk-dsl.md` 3.7).
    pub fn include<'p, T, R>(&self, page: &'p super::Page<T>, include: super::Include<T, R>) -> Result<super::Included<'p, T, R>> {
        super::listing::include(self.db.conn(), page, &include)
    }

    /// How many items the listing has (spec `sdk-dsl.md` 3.5).
    pub fn count<T, B, C>(&self, listing: &super::Listing<T, B, C>) -> Result<u64> {
        totals::count(self.db.conn(), listing)
    }

    /// The exact sum of an integer (`i128`) or decimal field, `None` for no value.
    pub fn sum<T, B, C, V: totals::Summable>(&self, listing: &super::Listing<T, B, C>, field: totals::SumField<T, V>) -> Result<Option<V::Sum>> {
        totals::sum(self.db.conn(), listing, &field)
    }

    /// The sum divided by the number of values, at `scale` places; `None` for no value.
    pub fn avg<T, B, C, V: totals::Summable>(
        &self,
        listing: &super::Listing<T, B, C>,
        field: totals::SumField<T, V>,
        scale: u32,
        rounding: super::Rounding,
    ) -> Result<Option<super::Decimal>> {
        totals::avg(self.db.conn(), listing, &field, scale, rounding)
    }

    /// The least value of a field, `None` for no value.
    pub fn min<T, B, C, V: super::Wire + PartialOrd, K: totals::Orderable>(
        &self,
        listing: &super::Listing<T, B, C>,
        field: totals::Field<T, V, K>,
    ) -> Result<Option<V>> {
        totals::extreme(self.db.conn(), listing, &field, "min")
    }

    /// The greatest value of a field, `None` for no value.
    pub fn max<T, B, C, V: super::Wire + PartialOrd, K: totals::Orderable>(
        &self,
        listing: &super::Listing<T, B, C>,
        field: totals::Field<T, V, K>,
    ) -> Result<Option<V>> {
        totals::extreme(self.db.conn(), listing, &field, "max")
    }

    /// One group per distinct value of one to four keys (fields, or `year`, `month`, `day` of one), with
    /// its count, in the order the server gave the groups first.
    pub fn group_by<T, B, C>(&self, listing: &super::Listing<T, B, C>, keys: &[&dyn totals::Key<T>]) -> Result<Vec<totals::Group<T>>> {
        totals::groups::<T, B, C, i128>(self.db.conn(), listing, &totals::names(keys), None).map(|g| g.into_iter().map(totals::Group::without_sum).collect())
    }

    /// [`Db::group_by`] with the exact sum of a field in each group.
    pub fn group_by_sum<T, B, C, V: totals::Summable>(
        &self,
        listing: &super::Listing<T, B, C>,
        keys: &[&dyn totals::Key<T>],
        field: totals::SumField<T, V>,
    ) -> Result<Vec<totals::Group<T, V::Sum>>> {
        totals::groups(self.db.conn(), listing, &totals::names(keys), Some(totals::Key::name(&field)))
    }

    #[cfg(feature = "async")]
    pub(super) fn conn(&self) -> &Conn {
        self.db.conn()
    }

    /// One `POST /v1/txn` of a body made elsewhere in this module.
    pub(super) fn send_body(&self, body: &Value) -> Result<Written> {
        Written::from_wire(&self.db.conn().v2_txn(body)?)
    }

    /// Commit the operations of `txn` as one transaction.
    pub fn send(&self, txn: &Txn) -> Result<Written> {
        txn.sealed.store(true, std::sync::atomic::Ordering::SeqCst);
        if txn.ops.is_empty() {
            return Err(Error::Config("a transaction has no operation to send".into()));
        }
        let mut body = Map::new();
        body.insert("ops".into(), Value::Array(txn.ops.clone()));
        if let Some(k) = &txn.idempotency_key {
            body.insert("idempotency_key".into(), k.clone().into());
        }
        if let Some(h) = &txn.handle {
            body.insert("txn_id".into(), h.clone().into());
        }
        let body = Value::Object(body);
        match self.db.conn().v2_txn(&body) {
            Ok(v) => Written::from_wire(&v),
            Err(e) => Err(name_condition(e, &txn.ops)),
        }
    }

    /// What became of the write with this transaction handle: `state` `committed`, `refused` or `never`.
    /// `never` closes the handle. A retryable conflict (`in-progress`), a 503 or a 504 is no outcome.
    pub fn outcome(&self, txn_id: &str) -> Result<Value> {
        self.db.conn().v2_txn(&serde_json::json!({"lookup": true, "txn_id": txn_id}))
    }

    /// The stored result of the transaction sent under the idempotency key `key`, without writing
    /// (spec `schema.md` 6.4): `None` when no request with the key has committed, so sending it is
    /// safe; 409 `in-progress` (retryable) while one is running. Ask before building a transaction
    /// from data you read. Needs a server of 0.7 or later: an older one is
    /// [`Error::NotSupported`].
    pub fn txn_result(&self, key: &str) -> Result<Option<Written>> {
        let body = crate::dsl::lookup_body(key)?;
        self.db.conn().v2_stored(&body)?.map(|v| Written::from_wire(&v)).transpose()
    }

    /// `build` collects operations on a new [`Txn`]; they are sent once, as one transaction.
    pub fn transaction<F: FnOnce(&mut Txn) -> Result<()>>(&self, build: F) -> Result<Written> {
        let mut t = Txn { db: Some(self), attempt: 1, ..Txn::default() };
        build(&mut t)?;
        self.send(&t)
    }

    /// [`Db::transaction`] that runs `f` again after a 412 for a version this run read itself
    /// (`t.read`, `t.update_checked`, or `t.peek` with its version given to `t.unchanged_since`), at most
    /// three times. A stale version the caller gave, or one read outside `t`, and a failed `check` or
    /// condition are returned at once.
    ///
    /// **`f` may run more than once**, each time with a new `Txn` ([`Txn::attempt`] is the number of the
    /// run): it must not do anything that cannot be repeated.
    pub fn run_txn<F: FnMut(&mut Txn) -> Result<()>>(&self, f: F) -> Result<Written> {
        self.run_txn_with(crate::dsl::TXN_RETRIES, f)
    }

    /// [`Db::run_txn`] with `retries` runs of `f` after a 412 (0: one run, never again). A transaction
    /// with a `txn_id` runs once: a handle names one request.
    pub fn run_txn_with<F: FnMut(&mut Txn) -> Result<()>>(&self, retries: usize, mut f: F) -> Result<Written> {
        let mut last = None;
        let mut refused: Vec<Value> = vec![];
        for attempt in 1..=retries + 1 {
            if attempt > 1 {
                std::thread::sleep(crate::dsl::rerun_pause(attempt - 1));
            }
            let mut t = Txn { db: Some(self), attempt, ..Txn::default() };
            f(&mut t)?;
            if last.is_some() && t.ops == refused {
                // The same operations as the refused run: they cannot succeed.
                break;
            }
            match self.send(&t) {
                Err(Error::Api(p))
                    if p.status == 412
                        && p.field().is_none()
                        && p.short_kind() != "condition-failed"
                        && t.handle.is_none()
                        && t.may_run_again(p.op_index()) =>
                {
                    last = Some(Error::Api(p));
                    refused = t.ops;
                }
                done => return done,
            }
        }
        Err(last.expect("a run is left out only after a refusal"))
    }

    /// One update whose node comes back as the type `read` builds.
    pub fn update_returning<P: Patch, K: Target<Key = P::Key>, T>(
        &self,
        patch: &P,
        at: K,
        g: &Guards,
        read: fn(&Value) -> std::result::Result<T, super::WireError>,
    ) -> Result<(Written, T)>
    where
        K::Key: CanUpdate,
    {
        self.one(|t| t.update_returning(patch, at, g, read))
    }

    fn one<T>(&self, build: impl FnOnce(&mut Txn) -> Result<Handle<T>>) -> Result<(Written, T)> {
        let mut h = None;
        let w = self.transaction(|t| {
            h = Some(build(t)?);
            Ok(())
        })?;
        let v = w.get(h.as_ref().expect("set by the closure"))?;
        Ok((w, v))
    }

    /// One insert whose node comes back as the type `read` builds.
    pub fn insert_returning<D: Draft, K: Target<Key = D::Key>, T>(
        &self,
        draft: &D,
        at: K,
        read: fn(&Value) -> std::result::Result<T, super::WireError>,
    ) -> Result<(Written, T)>
    where
        K::Key: CanInsert,
    {
        self.one(|t| t.insert_returning(draft, at, read))
    }

    /// One insert of a node whose last key part the server assigns ([`Txn::insert_auto`]); the new node's path is
    /// `written.results[0].path`.
    pub fn insert_auto<D: Draft>(&self, draft: &D, ty: &KeyType<D::Key>, parents: &[&dyn NodeKey]) -> Result<Written>
    where
        D::Key: CanInsert,
    {
        self.transaction(|t| t.insert_auto(draft, ty, parents))
    }

    /// [`Db::insert_auto`] with the node as the type `read` builds; its key comes from the answer's path.
    pub fn insert_auto_returning<D: Draft, T>(
        &self,
        draft: &D,
        ty: &KeyType<D::Key>,
        parents: &[&dyn NodeKey],
        read: fn(&Value) -> std::result::Result<T, super::WireError>,
    ) -> Result<(Written, T)>
    where
        D::Key: CanInsert,
    {
        self.one(|t| t.insert_auto_returning(draft, ty, parents, read))
    }

    /// One `put` ([`Txn::put`]).
    pub fn put<D: Draft, T: Target<Key = D::Key>>(&self, draft: &D, at: T, g: &Guards) -> Result<Written>
    where
        T::Key: CanPut,
    {
        self.transaction(|t| t.put(draft, at, g))
    }

    /// One `put` whose node comes back as the type `read` builds.
    pub fn put_returning<D: Draft, K: Target<Key = D::Key>, T>(
        &self,
        draft: &D,
        at: K,
        g: &Guards,
        read: fn(&Value) -> std::result::Result<T, super::WireError>,
    ) -> Result<(Written, T)>
    where
        K::Key: CanPut,
    {
        self.one(|t| t.put_returning(draft, at, g, read))
    }

    /// One insert ([`Txn::insert`]).
    pub fn insert<D: Draft, T: Target<Key = D::Key>>(&self, draft: &D, at: T) -> Result<Written>
    where
        T::Key: CanInsert,
    {
        self.transaction(|t| t.insert(draft, at))
    }

    /// One update ([`Txn::update`]).
    pub fn update<P: Patch, T: Target<Key = P::Key>>(&self, patch: &P, at: T, g: &Guards) -> Result<Written>
    where
        T::Key: CanUpdate,
    {
        self.transaction(|t| t.update(patch, at, g))
    }

    /// One delete ([`Txn::delete`]).
    pub fn delete<T: Target>(&self, at: T, g: &Guards) -> Result<Written>
    where
        T::Key: CanDelete,
    {
        self.transaction(|t| t.delete(at, g))
    }

    /// Several nodes in one request and one snapshot (`POST /v1/aggregates:batchGet`), at most 100: each node is
    /// named by its keys, and one that is not there or not granted fails alone.
    pub fn get_many<T>(&self, read: fn(&Value) -> std::result::Result<T, super::WireError>, nodes: &[&[&dyn NodeKey]]) -> Result<BatchAnswer<T>> {
        self.many_at(read, nodes.iter().map(|k| node_path(k)).collect::<Result<Vec<_>>>()?)
    }

    pub(super) fn many_at<T>(&self, read: fn(&Value) -> std::result::Result<T, super::WireError>, paths: Vec<String>) -> Result<BatchAnswer<T>> {
        let v = self.db.conn().v2_batch_get(&serde_json::json!({ "paths": paths }))?;
        let results = v["results"].as_array().filter(|r| r.len() == paths.len());
        let results = results.ok_or_else(|| Error::Decode(format!("batchGet: {v} for {} paths", paths.len())))?;
        let items = paths
            .into_iter()
            .zip(results)
            .map(|(path, r)| {
                let value = match r["status"].as_u64() {
                    Some(200) => read(&r["node"]).map_err(|e| Error::Decode(e.0)),
                    s => Err(api(s.unwrap_or(0) as u16, &r["error"])),
                };
                BatchItem { path, value }
            })
            .collect();
        let version = Version::member(&v, "version").map_err(|e| Error::Decode(e.to_string()))?;
        Ok(BatchAnswer { items, version })
    }

    /// Every hit of an index's key (`GET /v1/lookup/{index}`; the pages are followed to the end): `key` has the
    /// text of each key value, not encoded. [`Db::find`] asks by the fields and lets the server choose the index.
    pub fn lookup<T>(&self, read: fn(&Value) -> std::result::Result<T, super::WireError>, index: &str, key: &[&str]) -> Result<Vec<FindHit<T>>> {
        let key = key.iter().map(|k| encode_part(k)).collect::<Vec<_>>().join(",");
        self.db
            .conn()
            .v2_lookup(index, &key)?
            .into_iter()
            .map(|(path, record, root)| {
                let root = root.map(|r| read(&r)).transpose().map_err(|e| Error::Decode(e.0))?;
                Ok(FindHit { path, record, root })
            })
            .collect()
    }

    /// Ranked text search over an aggregate (`POST /v1/search/{aggregate}`): at most `limit` roots, within
    /// `budget` tokens.
    pub fn search<T>(
        &self,
        read: fn(&Value) -> std::result::Result<T, super::WireError>,
        aggregate: &str,
        query: &str,
        limit: Option<u32>,
        budget: Option<u32>,
    ) -> Result<Vec<Scored<T>>> {
        let mut body = Map::from_iter([("query".to_string(), Value::from(query))]);
        if let Some(l) = limit {
            body.insert("limit".into(), l.into());
        }
        if let Some(b) = budget {
            body.insert("budget".into(), b.into());
        }
        self.db
            .conn()
            .v2_search(aggregate, &Value::Object(body))?
            .into_iter()
            .map(|(node, score)| Ok(Scored { score, value: read(&node).map_err(|e| Error::Decode(e.0))? }))
            .collect()
    }

    /// The nodes of a vector index nearest to a text or a vector (`POST /v1/vector-search/{index}`), at most
    /// `limit` (the server's default is 10).
    pub fn vector_search<'a, T>(
        &self,
        read: fn(&Value) -> std::result::Result<T, super::WireError>,
        index: &str,
        near: impl Into<Near<'a>>,
        limit: Option<u32>,
    ) -> Result<Vec<Scored<T>>> {
        let mut body = Map::new();
        match near.into() {
            Near::Text(t) => body.insert("query".into(), t.into()),
            Near::Vector(v) => body.insert("vector".into(), v.to_vec().into()),
        };
        if let Some(l) = limit {
            body.insert("limit".into(), l.into());
        }
        let v = self.db.conn().v2_vector_search(index, &Value::Object(body))?;
        let results = v["results"].as_array().ok_or_else(|| Error::Decode("vector search: no results".into()))?;
        results.iter().map(|h| Ok(Scored { score: h["score"].as_f64().unwrap_or(0.0), value: read(h).map_err(|e| Error::Decode(e.0))? })).collect()
    }

    /// One page of a find (`GET /v1/find/{type}`).
    pub fn find<T>(&self, f: &Find<T>, limit: Option<u32>, after: Option<&str>) -> Result<FindAnswer<T>> {
        let mut params: Vec<(&str, String)> = vec![];
        if let Some(l) = limit {
            params.push(("limit", l.to_string()));
        }
        if let Some(a) = after {
            params.push(("after", a.to_string()));
        }
        let key: Vec<&str> = f.key().iter().map(String::as_str).collect();
        let v = self.db.conn().v2_find(f.type_path(), f.by(), &key, &params)?;
        f.answer(&v).map_err(|e| Error::Decode(e.0))
    }
}
