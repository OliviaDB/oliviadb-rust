// SPDX-License-Identifier: Apache-2.0
//! The handle, the reads, the writes and the transactions of the model (`sdk-model.md` 3-5).
//! Every request is made by one `async` engine over [`Conn`]: the blocking methods drive it, the
//! `*_async` methods await it.

use super::*;
use crate::dsl::{Conn, Path};
use crate::schema::Schema;
use serde_json::{json, Map, Value as Json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

const CAPABILITIES: [&str; 3] = ["txn.returning", "read.fetch", "txn.idempotency-lookup"];
pub(crate) const GET_ALL: usize = 100;

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

// ---- the handle ----

pub(crate) struct Core {
    pub(crate) conn: Conn,
    /// Node paths of the schema, with their declared conditions.
    nodes: Vec<String>,
    /// Types whose key does not name one node, so that the server's ordinal does, and whether they
    /// have a key at all.
    twins: Vec<(String, bool)>,
    /// (name, type path, field names, unique).
    indexes: Vec<(String, String, Vec<String>, bool)>,
    /// (type path, field, type text, optional) of the schema.
    fields: Vec<(String, String, String, bool)>,
    /// The fields that cases add, as `fields`: a node has those of its own case only.
    case_fields: Vec<(String, String, String, bool)>,
    /// Types whose layout was compared (native connections, at the first decoded node).
    checked: Mutex<HashSet<String>>,
    /// Until the server says the profile keeps no result for a key.
    keyed: AtomicBool,
    /// Type path to the type as the data catalog shows it to this key (sdk-model.md 1.4).
    types: Mutex<HashMap<String, Json>>,
    /// The structs checked against it: the type path and the fields the struct declares.
    rights: Mutex<HashSet<(String, Vec<&'static str>)>>,
}

/// Reads and writes the application's own structs. Cheap to clone: one per process.
///
/// ```no_run
/// use oliviadb::model::EntityDb;
/// use oliviadb::schema::Schema;
///
/// #[derive(oliviadb::Node)]
/// #[olv(aggregate, model)]
/// struct Customer {
///     #[olv(key, ty = "string(12)")]
///     id: String,
///     #[olv(field, ty = "string(80)")]
///     name: String,
/// }
///
/// # fn run(client: oliviadb::Client) -> oliviadb::Result<()> {
/// let db = EntityDb::open(client, &Schema::new("shop", 1).node::<Customer>())?;
/// let receipt = db.insert(&Customer { id: "C1".into(), name: "Ada".into() })?;
/// let addr = receipt.address();
/// let loaded = db.repository::<Customer>().get(&addr)?;
/// let _ = db.delete(&loaded)?;
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct EntityDb {
    pub(crate) core: Arc<Core>,
}

/// A wire decimal with the digits of its field's scale; none when it is not one or has them.
fn at_scale(ty: &str, v: &Json) -> Option<Json> {
    let args = ty.trim().strip_prefix("decimal(")?.strip_suffix(')')?;
    let scale: u32 = args.split(',').nth(1).map_or(Some(0), |s| s.trim().parse().ok())?;
    let d = Decimal::parse(v.as_str()?).ok()?;
    if d.scale() >= scale {
        return None; // more digits than the scale are sent as they are, for the server to refuse
    }
    Some(Json::String(d.try_scale_to(scale).ok()?.to_string()))
}

fn at_scale_or(core: &Core, ty: &str, name: &str, v: &Json) -> Json {
    let text = core.every_field().find(|f| f.0 == ty && f.1 == name).map(|f| f.2.as_str());
    text.and_then(|t| at_scale(t, v)).unwrap_or_else(|| v.clone())
}

impl Core {
    fn every_field(&self) -> impl Iterator<Item = &(String, String, String, bool)> {
        self.fields.iter().chain(&self.case_fields)
    }
}

pub(crate) fn outcome_of(op: &str) -> Outcome {
    match op {
        "insert" => Outcome::Inserted,
        "update" | "replace" => Outcome::Updated,
        "delete" => Outcome::Deleted,
        "check" | "unchanged" => Outcome::Checked,
        "read" => Outcome::Read,
        "move" => Outcome::Moved,
        "copy" => Outcome::Copied,
        "" => Outcome::Unchanged,
        other => Outcome::Other(other.to_string()),
    }
}

// ---- names ----

/// Where a node is: the chain of types and keys from the root.
pub struct Address<T> {
    path: Arc<str>,
    of: std::marker::PhantomData<fn() -> T>,
}
impl<T> Address<T> {
    pub(crate) fn new(path: impl Into<Arc<str>>) -> Self {
        Address { path: path.into(), of: std::marker::PhantomData }
    }
    /// Returns the slash-separated path string for this address.
    pub fn path(&self) -> &str {
        &self.path
    }
}
impl<T: Entity> Address<T> {
    /// The address of a child: `db.reference::<Customer>("C1").child::<Order>("o-1")`.
    pub fn child<C: Entity>(&self, key: impl Into<C::Key>) -> Address<C>
    where
        C::Source: Child<Parent = T>,
    {
        let m = C::model();
        let parts: Vec<String> = key.into().parts().iter().map(part_text).collect();
        Address::new(format!("{}/{}", self.path, level(m.name(), &parts, None)))
    }
}
impl<T> Clone for Address<T> {
    fn clone(&self) -> Self {
        Address { path: self.path.clone(), of: std::marker::PhantomData }
    }
}
impl<T> std::fmt::Debug for Address<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.path)
    }
}
impl<T> std::fmt::Display for Address<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.path)
    }
}
impl<T> PartialEq for Address<T> {
    fn eq(&self, o: &Self) -> bool {
        self.path == o.path
    }
}
impl<T> Eq for Address<T> {}

/// One level of a path: `Name/key`, `Name/key~ordinal`, `Name/~ordinal`, or `Name` alone for a node
/// without a key that is not inserted yet. The ordinal says which of the nodes with this key it is (a
/// child that is not `unique`, or has no key), as the server's paths write it.
fn level(name: &str, keys: &[String], twin: Option<&str>) -> String {
    // A key part with no text: `name/` keeps an empty level, which `sendable` refuses.
    if keys.iter().any(String::is_empty) {
        return format!("{name}/");
    }
    let mut key = keys.join(",");
    if let Some(t) = twin {
        key = format!("{key}~{t}");
    }
    match key.is_empty() {
        true => name.to_string(),
        false => format!("{name}/{key}"),
    }
}

/// A path with an empty level names no node (`Product/` is the listing of all products).
pub(crate) fn sendable(path: &str) -> Result<()> {
    match path.split('/').any(str::is_empty) {
        true => Err(Error::Config(crate::error::EMPTY_KEY.into())),
        false => Ok(()),
    }
}

fn key_text(key: &impl KeyArgs) -> String {
    key.parts().iter().map(part_text).collect::<Vec<_>>().join(",")
}

/// A node: an [`Address`], a stored [`Ref`] or a [`Loaded`] value.
pub trait Target<T: Entity> {
    #[doc(hidden)]
    fn path_of(&self) -> String;
    #[doc(hidden)]
    fn loaded(&self) -> Option<&Loaded<T>> {
        None
    }
}
impl<T: Entity> Target<T> for Address<T> {
    fn path_of(&self) -> String {
        self.path.to_string()
    }
}
impl<T: Entity> Target<T> for Ref<T> {
    fn path_of(&self) -> String {
        let path = T::model().path;
        let keys = self.keys().split('/');
        path.split('/').zip(keys).map(|(n, k)| format!("{n}/{k}")).collect::<Vec<_>>().join("/")
    }
}
impl<T: Entity> Target<T> for Loaded<T> {
    fn path_of(&self) -> String {
        self.state.path.clone()
    }
    fn loaded(&self) -> Option<&Loaded<T>> {
        Some(self)
    }
}

// ---- runs, children ----

const OPEN: u8 = 0;
const COMMITTED: u8 = 1;
const ABANDONED: u8 = 2;
/// The run is being committed: its operations are taken, and it takes no more.
const COMMITTING: u8 = 3;

/// One attempt of a transaction, as the values it read remember it.
pub(crate) struct Mark {
    status: AtomicU8,
    written: Mutex<HashSet<String>>,
}

pub(crate) struct ChildSet {
    pub(crate) db: EntityDb,
    pub(crate) parent: String,
    /// The nodes the answer held, and its version.
    pub(crate) nodes: Vec<Json>,
    pub(crate) version: String,
    /// Where the fetch cut the collection; empty: at its beginning.
    pub(crate) rest: Option<String>,
    pub(crate) run: Option<Arc<Mark>>,
}

// ---- receipts (3.1) ----

pub(crate) struct Filled {
    version: Option<Version>,
    outcome: Outcome,
    replayed: bool,
    /// The node as the write left it, when the server returned it whole.
    node: Option<Json>,
    /// Where an insert put the node, when that says more than the path that was written.
    path: Option<String>,
}

/// What a write answers. A receipt of a write in a transaction is filled when it commits.
///
/// ```no_run
/// use oliviadb::model::Receipt;
///
/// # fn inspect<T>(r: Receipt<T>) -> oliviadb::Result<()> {
/// let _addr = r.address();
/// let _ver = r.version()?;
/// let _outcome = r.outcome()?;
/// let _replayed = r.replayed()?;
/// # Ok(()) }
/// ```
pub struct Receipt<T> {
    db: EntityDb,
    path: String,
    slot: Arc<OnceLock<Filled>>,
    of: std::marker::PhantomData<fn() -> T>,
}

/// The type of the receipts of a [`TxnResult`]: ask their values with [`Receipt::value_as`].
pub enum Stored {}

impl<T> Clone for Receipt<T> {
    fn clone(&self) -> Self {
        Receipt { db: self.db.clone(), path: self.path.clone(), slot: self.slot.clone(), of: std::marker::PhantomData }
    }
}
impl<T> std::fmt::Debug for Receipt<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Receipt({})", self.path)
    }
}
impl<T> Receipt<T> {
    fn filled(&self) -> Result<&Filled> {
        self.slot.get().ok_or_else(|| Error::NotLoaded("the transaction of this write has not committed".into()))
    }
    /// Returns the target node [`Address`] of this write. Of an insert of a node that shares its key
    /// with others, or has none, it names the node only once the write has committed.
    pub fn address(&self) -> Address<T> {
        Address::new(self.path().to_string())
    }
    fn path(&self) -> &str {
        self.slot.get().and_then(|f| f.path.as_deref()).unwrap_or(&self.path)
    }
    /// Returns the commit version assigned to this write, or an error before the transaction commits.
    pub fn version(&self) -> Result<Option<Version>> {
        Ok(self.filled()?.version)
    }
    /// Returns the server write outcome (`Inserted`, `Updated`, `Deleted`, ...), or an error before commit.
    pub fn outcome(&self) -> Result<Outcome> {
        Ok(self.filled()?.outcome.clone())
    }
    /// Returns `true` when the server replayed an earlier committed idempotent write; errors before commit.
    pub fn replayed(&self) -> Result<bool> {
        Ok(self.filled()?.replayed)
    }
    /// The node as the write left it, read as `U`; none when the server did not return it whole.
    ///
    /// # Errors
    ///
    /// A returned node that cannot be read as `U` (an enum value it does not have, a value that does
    /// not fit) is the error a read of the node gives ([`Error::Decode`] or
    /// [`Error::SchemaMismatch`]), here and not at the commit: the change is committed and must not
    /// be repeated, as the error's text says.
    pub fn value_as<U: Entity>(&self) -> Result<Option<Loaded<U>>> {
        let f = self.filled()?;
        let Some(n) = &f.node else { return Ok(None) };
        let read = || {
            let mut n = n.clone();
            n["key"] = EntityDb::key_of::<U>(self.path())?;
            self.db.build::<U>(self.path(), &n, None)
        };
        read().map(Some).map_err(|e| match f.outcome {
            Outcome::Unchanged => e,
            _ => committed_unreadable(f.version, e),
        })
    }
}

/// The error of a committed write whose returned node cannot be read: it must not look like a
/// failure of the write, which a caller would send again.
fn committed_unreadable(version: Option<Version>, why: Error) -> Error {
    let at = version.map(|v| format!(" at version {v}")).unwrap_or_default();
    let text = |why: &str| format!("the change is committed{at} and must not be repeated; its returned value cannot be read: {why}");
    match why {
        Error::Decode(why) => Error::Decode(text(&why)),
        Error::SchemaMismatch(why) => Error::SchemaMismatch(text(&why)),
        other => Error::Decode(text(&other.to_string())),
    }
}
impl<T: Entity> Receipt<T> {
    /// Returns the decoded returned entity if `returning` was requested, or `None`; errors before commit.
    pub fn value(&self) -> Result<Option<Loaded<T>>> {
        self.value_as::<T>()
    }
}

/// The stored result of a write made under an idempotency key (5.5): one receipt for each stored
/// write, in order.
#[derive(Debug, Clone)]
pub struct TxnResult {
    /// Store version at which the idempotent transaction committed, if reported.
    pub version: Option<Version>,
    /// Per-write receipts in transaction order.
    pub receipts: Vec<Receipt<Stored>>,
}

/// One queued write or condition.
struct Write {
    wire: Json,
    path: String,
    slot: Arc<OnceLock<Filled>>,
    /// The value the write replaces: stale after it.
    old: Option<Arc<AtomicBool>>,
    by_field: bool,
    /// `require` of an `after` condition: judged when every write is in.
    last: bool,
    /// The name of a `check`.
    check_name: Option<String>,
}

impl Write {
    fn new(wire: Json, path: &str) -> Write {
        Write { wire, path: path.to_string(), slot: Arc::default(), old: None, by_field: false, last: false, check_name: None }
    }
    fn op(&self) -> &str {
        self.wire["op"].as_str().unwrap_or("")
    }
}

fn node_type(path: &str) -> String {
    path.split('/').step_by(2).collect::<Vec<_>>().join("/")
}

fn kind_of(t: &str) -> String {
    let t = t.trim();
    if t.starts_with('{') {
        let v: Json = serde_json::from_str(t).unwrap_or(Json::Null);
        return if v.get("ref").is_some() {
            "ref".into()
        } else if v.get("enum").is_some() {
            "enum".into()
        } else {
            String::new()
        };
    }
    t.split(['(', ' ', '{']).next().unwrap_or("").to_string()
}

fn text_of(v: &Json) -> String {
    match v {
        Json::String(s) => s.clone(),
        Json::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn refused(kind: RefusalKind, path: &str, index: Option<&str>, condition: Option<&str>, cause: Problem) -> Error {
    Error::Refused(Box::new(Refusal { kind, path: Some(path.into()), index: index.map(Into::into), condition: condition.map(Into::into), cause }))
}

fn changed(path: &str) -> Problem {
    let body = json!({"type": "https://olivia-db.com/problems/precondition-failed", "reason": "changed", "path": path,
                      "detail": format!("{path}: changed after it was read")});
    Problem::from_response(412, &body.to_string())
}

fn random_key() -> Result<String> {
    let mut raw = [0u8; 16];
    getrandom::fill(&mut raw).map_err(|e| Error::Config(format!("no random source: {e}")))?;
    Ok(raw.iter().map(|b| format!("{b:02x}")).collect())
}

/// Said once at open, never an error.
fn warn(why: &str) {
    #[cfg(feature = "tracing")]
    tracing::warn!(target: "oliviadb", "EntityDb::open: {why}");
    #[cfg(not(feature = "tracing"))]
    eprintln!("oliviadb: EntityDb::open: {why}");
}

/// The pause before the next attempt: jittered, growing.
fn pause(attempt: usize) -> Duration {
    let cap = 20u64.saturating_mul(1 << attempt.saturating_sub(1).min(10)).min(1000);
    let mut raw = [0u8; 8];
    let _ = getrandom::fill(&mut raw);
    Duration::from_millis(u64::from_le_bytes(raw) % cap)
}

impl EntityDb {
    /// Checks the schema against the deployed one and the server's capabilities, and reads what the
    /// key's profile reads and writes. A struct with a field that the profile neither reads nor
    /// writes, or one that cannot hold the mask the profile shows, is an [`Error::SchemaMismatch`]
    /// when the handle first uses it (a projection of the same node is checked by its own fields).
    pub fn open(client: impl Into<Conn>, schema: &Schema) -> Result<EntityDb> {
        let db = EntityDb::unchecked(client.into(), schema);
        db.drive(db.check_deployed())?;
        Ok(db)
    }

    /// [`EntityDb::open`] over a native connection on tokio.
    #[cfg(feature = "async")]
    pub async fn open_async(client: impl Into<Conn>, schema: &Schema) -> Result<EntityDb> {
        let db = EntityDb::unchecked(client.into(), schema);
        db.core.conn.require_async()?;
        db.check_deployed().await?;
        Ok(db)
    }

    fn unchecked(conn: Conn, schema: &Schema) -> EntityDb {
        let nodes: Vec<String> = schema.nodes().iter().map(crate::schema::NodeDesc::path).collect();
        let fields = schema.nodes().iter().flat_map(|n| n.fields.iter().map(move |f| (n.path(), f.name.clone(), f.ty.clone(), f.optional))).collect();
        let mut fields: Vec<(String, String, String, bool)> = fields;
        let mut case_fields = vec![];
        for n in schema.nodes() {
            let path = n.path();
            let Some(v) = schema.variant_of(&path) else { continue };
            fields.push((path.clone(), v.discriminator.clone(), v.enum_type(), false));
            for f in v.cases.iter().flat_map(|c| &c.fields) {
                if !case_fields.iter().any(|x: &(String, String, String, bool)| x.0 == path && x.1 == f.name) {
                    case_fields.push((path.clone(), f.name.clone(), f.ty.clone(), f.optional));
                }
            }
        }
        let indexes = schema
            .indexes()
            .iter()
            .map(|i| {
                let (name, on, f, unique) = i.parts();
                (name.to_string(), on.to_string(), f.iter().map(|p| p.split_whitespace().next().unwrap_or("").to_string()).collect(), unique)
            })
            .collect();
        let twins = schema
            .nodes()
            .iter()
            .filter(|n| n.keys.is_empty() || if n.parent.is_none() { n.duplicate } else { !n.unique })
            .map(|n| (n.path(), !n.keys.is_empty()))
            .collect();
        EntityDb {
            core: Arc::new(Core {
                conn,
                nodes,
                twins,
                indexes,
                fields,
                case_fields,
                checked: Mutex::default(),
                keyed: AtomicBool::new(true),
                types: Mutex::default(),
                rights: Mutex::default(),
            }),
        }
    }

    fn drive<T>(&self, f: impl std::future::Future<Output = Result<T>>) -> Result<T> {
        self.core.conn.drive(f)
    }

    async fn check_deployed(&self) -> Result<()> {
        match &self.core.conn {
            Conn::Http(_) => {}
            Conn::Native(n) => {
                let ready = n.ready()?;
                if !ready.catalog_native {
                    warn("the structs are not checked against the data catalog: the server has no capability catalog.native");
                    return Ok(());
                }
                return self.take_catalog(n.catalog().map(|a| a.1), ready.catalog_fields).map(drop);
            }
            #[cfg(feature = "async")]
            Conn::Async(a) => {
                let ready = a.native().ready().await?;
                if !ready.catalog_native {
                    warn("the structs are not checked against the data catalog: the server has no capability catalog.native");
                    return Ok(());
                }
                return self.take_catalog(a.native().catalog().await.map(|a| a.1), ready.catalog_fields).map(drop);
            }
        }
        let http = |path: &str| self.core.conn.http("GET", path, None);
        let caps = http("/v1/capabilities")?;
        let has = |c: &str| caps["features"].as_array().is_some_and(|f| f.iter().any(|x| x == c));
        let missing: Vec<&str> = CAPABILITIES.into_iter().filter(|c| !has(c)).collect();
        if !missing.is_empty() {
            return Err(Error::NotSupported(format!("the model needs {}", missing.join(", "))));
        }
        let Some(catalog) = self.take_catalog(http("/v1/data/catalog"), has("catalog.fields"))? else { return Ok(()) };
        let mut wrong = vec![];
        for a in catalog["aggregates"].as_array().into_iter().flatten() {
            for t in a["types"].as_array().into_iter().flatten() {
                let (agg, name) = (text_of(&a["name"]), text_of(&t["name"]));
                let Some(path) = self.core.nodes.iter().find(|p| p.split('/').next() == Some(&agg) && p.rsplit('/').next() == Some(&name)) else {
                    continue;
                };
                // The layout of a type the profile only writes is not the key's to read.
                if has("catalog.fields") && t.get("fields").is_none() {
                    continue;
                }
                let layout = match http(&format!("/v1/layouts/{}", crate::typed::enc(&text_of(&t["layout"])))) {
                    Ok(l) => l,
                    Err(e) if e.is_not_found() => continue,
                    Err(e) => return Err(e),
                };
                let there = crate::dsl::layout_fields_json(&layout);
                self.compare(path, &there, &mut wrong);
            }
        }
        if wrong.is_empty() {
            Ok(())
        } else {
            Err(Error::SchemaMismatch(wrong.join("; ")))
        }
    }

    /// The data catalog as the server answered it: what it says of the profile is kept. None when
    /// the key may not read it.
    fn take_catalog(&self, answer: Result<Json>, says_fields: bool) -> Result<Option<Json>> {
        let catalog = match answer {
            Ok(c) => c,
            Err(Error::Api(p)) if p.status == 403 => {
                warn(&format!("the structs are not checked: the key may not read the data catalog ({})", p.detail));
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        if !says_fields {
            warn("the fields are not checked against the key's profile: the server has no capability catalog.fields");
            return Ok(Some(catalog));
        }
        self.core.keyed.store(catalog.get("idempotency_keep").is_some(), Ordering::Relaxed);
        let mut types = lock(&self.core.types);
        for a in catalog["aggregates"].as_array().into_iter().flatten() {
            for t in a["types"].as_array().into_iter().flatten() {
                let (agg, name) = (text_of(&a["name"]), text_of(&t["name"]));
                if let Some(path) = self.core.nodes.iter().find(|p| p.split('/').next() == Some(&agg) && p.rsplit('/').next() == Some(&name)) {
                    types.insert(path.clone(), t.clone());
                }
            }
        }
        drop(types);
        Ok(Some(catalog))
    }

    /// What the key's profile reads and writes of the struct `T` (sdk-model.md 1.4), once.
    fn check_rights<T: Entity>(&self, m: &Model) -> Result<()> {
        let Some(entry) = lock(&self.core.types).get(&m.path).cloned() else { return Ok(()) };
        // A type the profile only writes: the server refuses what no grant names.
        let Some(shown) = entry.get("fields") else { return Ok(()) };
        let names: Vec<&'static str> = m.fields.iter().map(|f| f.0).collect();
        let seen = (m.path.clone(), names.clone());
        if lock(&self.core.rights).contains(&seen) {
            return Ok(());
        }
        let has = |list: &Json, name: &str| list.as_array().is_some_and(|l| l.iter().any(|x| x == name));
        let of = std::any::type_name::<T>().rsplit("::").next().unwrap_or_default();
        let mut wrong: Vec<String> = names
            .iter()
            .filter(|f| !has(shown, f) && !has(&entry["writable"], f))
            .map(|f| format!("{of}.{f}: this key's profile does not show it, or the schema does not have it"))
            .collect();
        if wrong.is_empty() {
            for (path, name, ty, _) in self.core.every_field() {
                if *path == m.path && names.contains(&name.as_str()) && has(&entry["masked"], name) && !ty.trim().starts_with("string") {
                    wrong.push(format!("{of}.{name}: this key's profile shows it masked and {ty} cannot hold the mask"));
                }
            }
        }
        if !wrong.is_empty() {
            return Err(Error::SchemaMismatch(wrong.join("; ")));
        }
        lock(&self.core.rights).insert(seen);
        Ok(())
    }

    /// No node at `path`; under `rows` rules the profile may be what hides it.
    pub(crate) fn missing(&self, path: &str) -> Error {
        let hidden = lock(&self.core.types).get(&node_type(path)).is_some_and(|t| t["rows"] == true);
        let note = if hidden { super::HIDDEN } else { "" };
        let body = json!({"type": "https://olivia-db.com/problems/not-found", "detail": format!("{path}: not found{note}")});
        refused(RefusalKind::NotFound, path, None, None, Problem::from_response(404, &body.to_string()))
    }

    fn compare(&self, path: &str, there: &[(u32, String, String)], wrong: &mut Vec<String>) {
        for (p, name, ty, _) in &self.core.fields {
            if p != path {
                continue;
            }
            match there.iter().find(|f| &f.1 == name) {
                // The server names no field that the profile does not show.
                None if there.iter().any(|f| f.1.is_empty()) => {}
                None => wrong.push(format!("{path}.{name} is not in the deployed schema")),
                Some(f) if kind_of(&f.2) != kind_of(ty) => wrong.push(format!("{path}.{name} is {} on the server, {ty} in the struct", f.2)),
                Some(_) => {}
            }
        }
    }

    /// The layout of a type over a native connection, at its first decoded node.
    fn check_layout(&self, path: &str, node: &Json) -> Result<()> {
        let Conn::Native(n) = &self.core.conn else { return Ok(()) };
        let Some(id) = node.get("layout").map(text_of).filter(|s| !s.is_empty()) else { return Ok(()) };
        let ty = node_type(path);
        if lock(&self.core.checked).contains(&ty) {
            return Ok(());
        }
        if let Some(fields) = n.layout_fields(&id) {
            let there: Vec<(u32, String, String)> = fields.iter().map(|f| (f.0, f.1.clone(), f.2.clone())).collect();
            let mut wrong = vec![];
            self.compare(&ty, &there, &mut wrong);
            if !wrong.is_empty() {
                return Err(Error::SchemaMismatch(wrong.join("; ")));
            }
        }
        lock(&self.core.checked).insert(ty);
        Ok(())
    }

    fn known<T: Entity>(&self) -> Result<Model> {
        let m = T::model();
        if self.core.nodes.contains(&m.path) {
            self.check_rights::<T>(&m)?;
            Ok(m)
        } else {
            Err(Error::Config(format!("{} is not a type of this handle's schema", m.path)))
        }
    }

    /// The address of a root.
    /// Builds the [`Address`] of a root node of type `T` with `key`.
    pub fn reference<T: Entity>(&self, key: impl Into<T::Key>) -> Address<T>
    where
        T::Source: Root,
    {
        let m = T::model();
        Address::new(format!("{}/{}", m.path, key_text(&key.into())))
    }

    /// Returns a typed [`Repository`] for reading and listing entities of type `T`.
    pub fn repository<T: Entity>(&self) -> Repository<T> {
        Repository { db: self.clone(), of: std::marker::PhantomData }
    }

    // ---- building ----

    /// The struct of one node of an answer, tracked.
    pub(crate) fn build<T: Entity>(&self, path: &str, node: &Json, run: Option<&Arc<Mark>>) -> Result<Loaded<T>> {
        let m = self.known::<T>()?;
        self.check_layout(path, node)?;
        let value = T::decode(&mut Decoder { node, path, db: self, run })?;
        let mut loaded = BTreeMap::new();
        value.encode(&mut loaded);
        loaded.retain(|k, _| !m.keys.contains(k));
        Ok(Loaded {
            value,
            state: State {
                db: Arc::as_ptr(&self.core) as usize,
                path: path.to_string(),
                key: node["key"].clone(),
                version: node.get("version").and_then(|v| Version::from_json(v).ok()),
                loaded,
                stale: stale_flag(),
                run: run.cloned(),
            },
        })
    }

    pub(crate) fn child_set<C: Entity>(&self, d: &Decoder<'_>) -> Result<Option<Arc<ChildSet>>> {
        let name = C::model().name().to_string();
        let Some(nodes) = d.node.get("children").and_then(|c| c.get(&name)).and_then(Json::as_array) else { return Ok(None) };
        let rest = d.node.get("next").and_then(|n| n.get(format!("{}/{name}", d.path))).map(text_of);
        let set = ChildSet {
            db: self.clone(),
            parent: d.path.to_string(),
            nodes: nodes.clone(),
            version: d.node.get("version").map(text_of).unwrap_or_default(),
            rest,
            run: d.run.cloned(),
        };
        // A value that cannot be read fails the read, not the iteration.
        for n in &set.nodes {
            let mut n = n.clone();
            n["version"] = json!(set.version);
            self.build::<C>(&self.path_under::<C>(Some(d.path), &n)?, &n, d.run)?;
        }
        Ok(Some(Arc::new(set)))
    }

    /// The path of a node of an answer: its parent's path, its type and its key.
    pub(crate) fn path_under<T: Entity>(&self, parent: Option<&str>, node: &Json) -> Result<String> {
        let m = T::model();
        let mut parts = vec![];
        for k in &m.keys {
            let v = node["key"].get(*k).ok_or_else(|| Error::Decode(format!("{}: a node without its key part {k}", m.path)))?;
            parts.push(part_text(v));
        }
        let own = level(m.name(), &parts, node["key"]["~"].as_str());
        Ok(match parent {
            Some(p) => format!("{p}/{own}"),
            None => own,
        })
    }

    // ---- reading ----

    /// The node at `path` with what `plan` fetches; none when there is no such node.
    async fn read_node(&self, path: &str, plan: &str) -> Result<Option<Json>> {
        sendable(path)?;
        let params: Vec<(&str, String)> = if plan.is_empty() { vec![] } else { vec![("fetch", plan.to_string())] };
        let answer = match &self.core.conn {
            // Over the native protocol a fetch answers one JSON document, not rows (native-protocol.md 4.14).
            Conn::Native(n) if !plan.is_empty() => n.count(false, path, &[("fetch", plan)]),
            #[cfg(feature = "async")]
            Conn::Async(a) if !plan.is_empty() => a.native().count(false, path, &[("fetch", plan)]).await,
            conn => conn.read(&Path::from_text(path), &params, false).await,
        };
        match answer {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.is_not_found() => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Up to [`GET_ALL`] nodes at one version: a node or none for each, and the version.
    pub(crate) async fn batch(&self, paths: &[String], as_of: Option<&str>) -> Result<(Vec<Option<Json>>, String)> {
        paths.iter().try_for_each(|p| sendable(p))?;
        let mut body = json!({"paths": paths});
        if let Some(v) = as_of {
            body["as_of"] = json!(v);
        }
        let mut answer = self.core.conn.batch_get(&body).await?;
        let version = text_of(&answer["version"]);
        let results = answer["results"].as_array_mut().map(std::mem::take).unwrap_or_default();
        if results.len() != paths.len() {
            return Err(Error::Decode(format!("batchGet: {} results for {} paths", results.len(), paths.len())));
        }
        let mut out = vec![];
        for mut r in results {
            match r["status"].as_u64() {
                Some(200) => out.push(Some(r["node"].take())),
                Some(404) => out.push(None),
                s => return Err(crate::dsl::api(s.unwrap_or(0) as u16, &r["error"])),
            }
        }
        Ok((out, version))
    }

    async fn read_one<T: Entity>(&self, path: &str, plan: &str) -> Result<Option<Loaded<T>>> {
        self.known::<T>()?;
        match self.read_node(path, plan).await? {
            Some(n) => self.build(path, &n, None).map(Some),
            None => Ok(None),
        }
    }

    async fn read_all<T: Entity>(&self, paths: Vec<String>) -> Result<Vec<Loaded<T>>> {
        self.known::<T>()?;
        let mut out = vec![];
        for chunk in paths.chunks(GET_ALL) {
            let (nodes, version) = self.batch(chunk, None).await?;
            for (path, mut node) in chunk.iter().zip(nodes) {
                let Some(node) = node.as_mut() else { return Err(self.missing(path)) };
                node["version"] = json!(version);
                out.push(self.build(path, node, None)?);
            }
        }
        Ok(out)
    }

    pub(crate) fn index_on(&self, path: &str, names: &[&str]) -> Result<(String, bool)> {
        self.core
            .indexes
            .iter()
            .find(|i| i.1 == path && i.2.iter().map(String::as_str).eq(names.iter().copied()))
            .map(|i| (i.0.clone(), i.3))
            .ok_or_else(|| Error::Config(format!("{path} has no index on ({})", names.join(", "))))
    }

    // ---- writing ----

    /// The state of a value this handle read, when it may be written by `run`.
    fn tracked<'a, T: Entity>(&self, v: &'a Loaded<T>, run: Option<&Arc<Mark>>) -> Result<&'a State> {
        let s = &v.state;
        if s.db != Arc::as_ptr(&self.core) as usize {
            return Err(Error::StaleEntity(format!("{}: another handle read this value", s.path)));
        }
        let mut stale = s.stale.load(Ordering::SeqCst);
        if let Some(mark) = &s.run {
            match mark.status.load(Ordering::SeqCst) {
                ABANDONED => stale = true,
                COMMITTED => stale |= lock(&mark.written).contains(&s.path),
                _ if !run.is_some_and(|r| Arc::ptr_eq(r, mark)) => {
                    return Err(Error::StaleEntity(format!("{}: read by a transaction that has not committed", s.path)))
                }
                _ => {}
            }
        }
        if stale {
            return Err(Error::StaleEntity(format!("{}: this value is stale, read it again", s.path)));
        }
        Ok(s)
    }

    /// The wire values of `value`, decimals at their scale.
    fn wire_of<T: Entity>(&self, m: &Model, value: &T) -> BTreeMap<&'static str, Json> {
        let mut out = BTreeMap::new();
        value.encode(&mut out);
        for (name, v) in &mut out {
            let ty = self.core.every_field().find(|f| f.0 == m.path && f.1 == *name).map(|f| f.2.as_str());
            if let Some(scaled) = ty.and_then(|t| at_scale(t, v)) {
                *v = scaled;
            }
        }
        out
    }

    /// A child's path names each node above it: one that may share its key, or has none, by the
    /// ordinal the server gave it, which an insert not yet committed does not have.
    fn need_ordinals(&self, path: &str) -> Result<()> {
        let mut levels = path.split('/').peekable();
        let mut of = String::new();
        while let Some(name) = levels.next() {
            of = if of.is_empty() { name.to_string() } else { format!("{of}/{name}") };
            let twins = self.core.twins.iter().find(|t| t.0 == of);
            let keyed = twins.is_none_or(|t| t.1);
            let level = if keyed || levels.peek().is_some_and(|l| l.starts_with('~')) { levels.next() } else { None };
            if twins.is_none() || level.is_some_and(|l| l.contains('~')) {
                continue;
            }
            let cure = if keyed { format!("mark {name} unique if its key identifies it, or ") } else { String::new() };
            return Err(Error::Config(format!(
                "{path}: {name} is not unique, so which {name} this is, is known only from the server: a child cannot be inserted below one inserted in the same transaction; {cure}insert the child after the transaction has committed"
            )));
        }
        Ok(())
    }

    fn insert_write<T: Writable>(&self, parent: Option<&str>, value: &T) -> Result<Write> {
        let m = self.known::<T>()?;
        if let Some(p) = parent {
            self.need_ordinals(p)?;
        }
        let mut wire = self.wire_of(&m, value);
        if let Some((disc, cases)) = &m.variant {
            let member = wire.get(disc).and_then(Json::as_str).unwrap_or_default();
            if !cases.iter().any(|c| c.0 == member) {
                return Err(Error::Config(format!("{}: a new node is of a case the enum knows, not {member}", m.path)));
            }
        }
        let mut parts = vec![];
        for k in &m.keys {
            let v = wire.remove(k).filter(|v| !v.is_null()).ok_or_else(|| Error::Config(format!("{}: the key part {k} has no value", m.path)))?;
            parts.push(part_text(&v));
        }
        let own = level(m.name(), &parts, None);
        let path = match parent {
            Some(p) => format!("{p}/{own}"),
            None => own,
        };
        let fields: Map<String, Json> = wire.into_iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.to_string(), v)).collect();
        Ok(Write::new(json!({"op": "insert", "path": path, "fields": fields, "returning": true}), &path))
    }

    /// The checks and the update of the difference; none when nothing changed.
    fn update_write<T: Writable>(&self, state: &State, after: &T, by_field: bool) -> Result<(Vec<Write>, Option<Write>)> {
        let m = self.known::<T>()?;
        let wire = self.wire_of(&m, after);
        let path = &state.path;
        // A change of case (1.5) sends the discriminator and every field of the new case, whatever it was.
        let mut new_case: &[String] = &[];
        if let Some((disc, cases)) = &m.variant {
            let (was, is) = (state.loaded.get(disc).and_then(Json::as_str), wire.get(disc).and_then(Json::as_str));
            if was != is {
                let known = |x: Option<&str>| cases.iter().find(|c| Some(c.0.as_str()) == x);
                let (Some(_), Some(to)) = (known(was), known(is)) else {
                    return Err(Error::Config(format!("{path}: the case cannot be changed from or to one the enum does not know")));
                };
                new_case = &to.1;
            }
        }
        let mut changed = Map::new();
        for (name, v) in wire {
            if m.keys.contains(&name) {
                if state.key.get(name).map(part_text) != Some(part_text(&v)) {
                    return Err(Error::Config(format!("{path}: the key part {name} cannot be changed")));
                }
            } else if new_case.iter().any(|f| f == name) || state.loaded.get(name).map(|l| at_scale_or(&self.core, &m.path, name, l)) != Some(v.clone()) {
                changed.insert(name.to_string(), v);
            }
        }
        if changed.is_empty() {
            return Ok((vec![], None));
        }
        let mut checks = vec![];
        if by_field {
            let mut by_value = Map::new();
            // A field of the new case was not there to be checked.
            for name in changed.keys().filter(|n| !new_case.contains(n) || state.loaded.contains_key(n.as_str())) {
                let was = state.loaded.get(name.as_str()).ok_or_else(|| Error::StaleEntity(format!("{path}: {name} was not read, so it cannot be checked")))?;
                by_value.insert(name.clone(), json!({"eq": was}));
            }
            let mut c = Write::new(json!({"op": "check", "path": path, "where": by_value}), path);
            c.by_field = true;
            checks.push(c);
        }
        let mut w = Write::new(json!({"op": "update", "path": path, "fields": changed, "returning": true}), path);
        w.by_field = by_field;
        Ok((checks, Some(w)))
    }

    // ---- committing ----

    /// Sends one request; an answer of the profile that keeps no result for a key sends it again
    /// without one (5.5).
    async fn submit(&self, checks: &[Json], writes: &[Write], key: Option<&str>) -> Result<Json> {
        writes.iter().try_for_each(|w| sendable(&w.path))?;
        let alone = checks.is_empty() && writes.len() == 1 && matches!(writes[0].op(), "insert" | "delete");
        if alone {
            let w = &writes[0];
            let (method, body) = if w.op() == "insert" { ("POST", json!({"fields": w.wire["fields"], "returning": true})) } else { ("DELETE", json!({})) };
            let mut answer = self.core.conn.write(method, &Path::from_text(&w.path), &body, key, None).await?;
            answer["results"] = json!([{"op": w.op(), "values": answer["values"], "path": answer["path"]}]);
            return Ok(answer);
        }
        let ops: Vec<&Json> = checks.iter().chain(writes.iter().map(|w| &w.wire)).collect();
        let mut body = json!({"ops": ops});
        if let Some(k) = key {
            body["idempotency_key"] = json!(k);
        }
        self.core.conn.txn(&body).await
    }

    async fn commit(&self, checks: &[Json], writes: &[Write], key: Option<String>) -> Result<()> {
        let mut key = match key {
            Some(k) => Some(k),
            None if self.core.keyed.load(Ordering::Relaxed) => Some(random_key()?),
            None => None,
        };
        let answer = loop {
            match self.submit(checks, writes, key.as_deref()).await {
                Ok(a) => break a,
                // 0.7.1 names it by `reason`; 0.7.0 only in the detail.
                Err(Error::Api(p))
                    if key.is_some() && p.status == 422 && (p.reason() == Some("idempotency-not-kept") || p.detail.starts_with("idempotency_key:")) =>
                {
                    // The profile keeps no result for a key: nothing was done.
                    self.core.keyed.store(false, Ordering::Relaxed);
                    key = None;
                }
                Err(e) if e.outcome_unknown() => {
                    for w in writes {
                        if let Some(old) = &w.old {
                            old.store(true, Ordering::SeqCst);
                        }
                    }
                    return Err(Error::OutcomeUnknown { key, cause: Box::new(e) });
                }
                Err(e) => return Err(self.refusal(e, checks, writes)),
            }
        };
        self.committed(&answer, checks.len(), writes);
        Ok(())
    }

    /// What a refusal becomes (6).
    fn refusal(&self, e: Error, checks: &[Json], writes: &[Write]) -> Error {
        let Error::Api(p) = e else { return e };
        let i = p.op_index().or((checks.is_empty() && writes.len() == 1).then_some(0));
        let changed = (p.status == 412 && p.reason() == Some("changed")) || p.status == 410;
        let Some(i) = i else { return Error::Api(p) };
        if i < checks.len() {
            return if changed && checks[i]["op"] == "unchanged" { Error::ConcurrentUpdate(Box::new(p)) } else { Error::Api(p) };
        }
        let Some(w) = writes.get(i - checks.len()) else { return Error::Api(p) };
        let path = w.path.clone();
        match (p.status, p.reason()) {
            (412, _) if w.by_field => Error::ConcurrentUpdate(Box::new(p)),
            (412, _) if w.op() == "check" => {
                let name = w.check_name.clone().or_else(|| p.condition_name().map(Into::into));
                refused(RefusalKind::Check, &path, None, name.as_deref(), p)
            }
            (404, _) => refused(RefusalKind::NotFound, &path, None, None, p),
            (409, Some("exists")) => refused(RefusalKind::AlreadyExists, &path, None, None, p),
            (409, Some("unique-index")) => {
                let index = p.index().map(String::from);
                refused(RefusalKind::UniqueIndex, &path, index.as_deref(), None, p)
            }
            (412, _) if p.condition_name().is_some() => {
                let name = p.condition_name().map(String::from);
                refused(RefusalKind::Condition, &path, None, name.as_deref(), p)
            }
            _ => Error::Api(p),
        }
    }

    fn committed(&self, answer: &Json, skip: usize, writes: &[Write]) {
        let version = answer.get("version").and_then(|v| Version::from_json(v).ok());
        let replayed = answer["replayed"].as_bool().unwrap_or(false);
        for (n, w) in writes.iter().enumerate() {
            let result = &answer["results"][skip + n];
            if let Some(old) = &w.old {
                old.store(true, Ordering::SeqCst);
            }
            let op = result["op"].as_str().unwrap_or(w.op());
            let node = self.written_node(&w.path, &result["values"], answer.get("version"));
            // An inserted node's path says which of the nodes with its key it is.
            let twin = |p: &&str| w.op() == "insert" && p.rsplit('/').next().is_some_and(|l| l.contains('~'));
            let path = result["path"].as_str().filter(twin).map(String::from);
            let _ = w.slot.set(Filled { version, outcome: outcome_of(op), replayed, node: node.filter(|_| !matches!(w.op(), "delete" | "check")), path });
        }
    }

    /// The node a write left, when the answer holds every field of it.
    fn written_node(&self, path: &str, values: &Json, version: Option<&Json>) -> Option<Json> {
        let values = values.as_object()?;
        let ty = node_type(path);
        // A field the answer does not have is one the profile does not show (1.2): not the whole node.
        if !self.core.fields.iter().filter(|f| f.0 == ty).all(|f| values.get(&f.1).is_some_and(|v| f.3 || !v.is_null())) {
            return None;
        }
        Some(json!({"fields": values, "version": version}))
    }

    /// The key object of a path's last level, from the struct's key parts.
    fn key_of<T: Entity>(path: &str) -> Result<Json> {
        let m = T::model();
        let text = path.rsplit('/').next().unwrap_or("");
        let (text, twin) = match text.split_once('~') {
            Some((key, twin)) => (key, Some(twin)),
            None => (text, None),
        };
        let parts = match m.keys.is_empty() {
            true => vec![],
            false => crate::v2::keytext::parse(text).map_err(|e| Error::Decode(format!("{path}: {e:?}")))?.into_iter().next().unwrap_or_default(),
        };
        let mut key: Map<String, Json> = m.keys.iter().zip(parts).map(|(k, v)| (k.to_string(), Json::String(v))).collect();
        if let Some(t) = twin {
            key.insert("~".into(), json!(t));
        }
        Ok(Json::Object(key))
    }
}

// ---- repositories and writes outside a transaction (3, 4) ----

/// The reads of one type. The application's repository holds one.
///
/// ```no_run
/// use oliviadb::model::{Address, Entity, EntityDb, Snapshot};
///
/// # fn run<T: Entity>(db: &EntityDb, at: &Address<T>) -> oliviadb::Result<()> {
/// let repo = db.repository::<T>();
/// let _maybe = repo.find(at)?;
/// let page = repo.list().limit(25).snapshot(Snapshot::Required).page()?;
/// let _ = page.items.len();
/// # Ok(()) }
/// ```
pub struct Repository<T> {
    db: EntityDb,
    of: std::marker::PhantomData<fn() -> T>,
}
impl<T> Clone for Repository<T> {
    fn clone(&self) -> Self {
        Repository { db: self.db.clone(), of: std::marker::PhantomData }
    }
}

fn plan<T: Entity>(fetch: &[Collection<T, impl Entity>]) -> String {
    fetch.iter().map(|c| (c.node)().name().to_string()).collect::<Vec<_>>().join(",")
}

/// Writes `$name` (blocking) and `$name_async` over one `async` body.
macro_rules! both {
    ($(#[$doc:meta])* fn $name:ident / $aname:ident <$($g:ident : $b:path),*> ($self:ident, $($arg:ident : $ty:ty),*) -> $out:ty = $db:expr; $body:expr) => {
        $(#[$doc])*
        pub fn $name<$($g: $b),*>(&$self, $($arg: $ty),*) -> Result<$out> {
            $db.drive($body)
        }
        $(#[$doc])*
        #[cfg(feature = "async")]
        pub async fn $aname<$($g: $b),*>(&$self, $($arg: $ty),*) -> Result<$out> {
            $db.core.conn.require_async()?;
            $body.await
        }
    };
}

impl<T: Entity> Repository<T> {
    both! {
        /// Reads the node at `at`, returning `Ok(None)` when absent.
        fn find / find_async <> (self, at: &impl Target<T>) -> Option<Loaded<T>> = self.db; self.db.read_one(&at.path_of(), "")
    }
    both! {
        /// Reads the node at `at`, returning [`Error::Refused`] (`RefusalKind::NotFound`) when absent.
        fn get / get_async <> (self, at: &impl Target<T>) -> Loaded<T> = self.db;
    async {
        let path = at.path_of();
        self.db.read_one(&path, "").await?.ok_or_else(|| self.db.missing(&path))
    } }
    both! {
        /// The node and the collections of `fetch`, at one version.
        fn get_with / get_with_async <C: Entity> (self, at: &impl Target<T>, fetch: &[Collection<T, C>]) -> Loaded<T> = self.db;
        async {
            let path = at.path_of();
            self.db.read_one(&path, &plan(fetch)).await?.ok_or_else(|| self.db.missing(&path))
        }
    }
    both! {
        /// Reads every node in `at` in one batch request, returning them in order.
        fn get_all / get_all_async <A: Target<T>> (self, at: &[A]) -> Vec<Loaded<T>> = self.db;
    self.db.read_all(at.iter().map(Target::path_of).collect()) }

    /// The roots, in key order.
    pub fn list(&self) -> Listing<T> {
        Listing::new(self.db.clone(), None, None)
    }
    /// The children of one node.
    pub fn list_of<P: Entity>(&self, parent: &impl Target<P>) -> Listing<T>
    where
        T::Source: Child<Parent = P>,
    {
        Listing::new(self.db.clone(), Some(parent.path_of()), None)
    }

    /// By a unique index, named by its fields in order, and all its values.
    pub fn find_by<V, M, F: IndexFields<T, V, M>>(&self, fields: F, values: V) -> Result<Option<Loaded<T>>> {
        self.db.drive(listing::find_by(&self.db, &fields.names(), F::values(values), None))
    }
    #[cfg(feature = "async")]
    /// Asynchronously looks up one entity by unique index matching `fields` against `values`.
    pub async fn find_by_async<V, M, F: IndexFields<T, V, M>>(&self, fields: F, values: V) -> Result<Option<Loaded<T>>> {
        self.db.core.conn.require_async()?;
        listing::find_by(&self.db, &fields.names(), F::values(values), None).await
    }
    /// By an index that is not unique: equal values for all its parts, or for all but the last.
    pub fn list_by<V, M, F: IndexFields<T, V, M>>(&self, fields: F, values: V) -> Result<Listing<T>> {
        listing::list_by(&self.db, &fields.names(), F::values(values), None)
    }
}

/// What a write of one node of its own gives.
async fn write_alone<T: Entity>(db: &EntityDb, checks: Vec<Json>, writes: Vec<Write>) -> Result<Receipt<T>> {
    db.commit(&checks, &writes, None).await?;
    let w = writes.last().expect("one write");
    Ok(db.receipt(w))
}

impl EntityDb {
    fn receipt<T>(&self, w: &Write) -> Receipt<T> {
        Receipt { db: self.clone(), path: w.path.clone(), slot: w.slot.clone(), of: std::marker::PhantomData }
    }

    fn done<T>(&self, path: &str, filled: Filled) -> Receipt<T> {
        let slot = OnceLock::new();
        let _ = slot.set(filled);
        Receipt { db: self.clone(), path: path.to_string(), slot: Arc::new(slot), of: std::marker::PhantomData }
    }

    fn unchanged<T: Entity>(&self, state: &State) -> Receipt<T> {
        let mut fields = Map::new();
        for (k, v) in &state.loaded {
            fields.insert((*k).to_string(), v.clone());
        }
        let node = json!({"fields": fields, "version": state.version.map(|v| v.to_string())});
        self.done(&state.path, Filled { version: state.version, outcome: Outcome::Unchanged, replayed: false, node: Some(node), path: None })
    }

    async fn insert_at<T: Writable>(&self, parent: Option<String>, value: &T) -> Result<Receipt<T>> {
        let w = self.insert_write(parent.as_deref(), value)?;
        write_alone(self, vec![], vec![w]).await
    }

    async fn update_at<T: Writable>(&self, state: &State, after: &T, by_field: bool, given: Option<Version>) -> Result<Receipt<T>> {
        let (mut checks, write) = self.update_write(state, after, by_field)?;
        let mut guards: Vec<Json> = given.map(|v| since(&state.path, v)).into_iter().collect();
        let Some(mut write) = write else {
            if !guards.is_empty() {
                self.commit(&guards, &[], None).await?;
            }
            return Ok(self.unchanged(state));
        };
        write.old = Some(state.stale.clone());
        if by_field {
            checks.push(write);
            write_alone(self, guards, checks).await
        } else {
            let loaded = state.version.map(|v| v.to_string()).unwrap_or_default();
            guards.insert(0, json!({"op": "unchanged", "path": state.path, "since": loaded}));
            write_alone(self, guards, vec![write]).await
        }
    }

    async fn save_at<T: Writable>(&self, value: &mut Loaded<T>, by_field: bool, given: Option<Version>) -> Result<Receipt<T>> {
        let state = self.tracked(value, None)?.clone();
        let receipt = self.update_at(&state, &value.value, by_field, given).await?;
        if receipt.outcome()? == Outcome::Unchanged {
            return Ok(receipt);
        }
        // Refreshed in place when the server returned the node whole and it can be read; stale
        // otherwise. The write is committed: nothing here fails it ([`Receipt::value`] says why).
        if let Ok(Some(mut fresh)) = receipt.value() {
            fresh.state.key = state.key;
            let old = std::mem::replace(&mut value.value, fresh.value);
            value.value.adopt(old);
            value.state = fresh.state;
        }
        Ok(receipt)
    }

    async fn delete_at<T: Writable>(&self, path: String, loaded: Option<&Loaded<T>>, given: Option<Version>) -> Result<Receipt<T>> {
        self.known::<T>()?;
        let mut checks = vec![];
        let mut w = Write::new(json!({"op": "delete", "path": path}), &path);
        if let Some(v) = loaded {
            let state = self.tracked(v, None)?;
            checks.push(json!({"op": "unchanged", "path": path, "since": state.version.map(|v| v.to_string()).unwrap_or_default()}));
            w.old = Some(state.stale.clone());
        }
        checks.extend(given.map(|v| since(&path, v)));
        write_alone(self, checks, vec![w]).await
    }

    /// Inserts root entity `value` in a single-operation transaction.
    pub fn insert<T: Writable + Root>(&self, value: &T) -> Result<Receipt<T>> {
        self.drive(self.insert_at(None, value))
    }
    /// Asynchronously inserts root entity `value` in a single-operation transaction.
    #[cfg(feature = "async")]
    pub async fn insert_async<T: Writable + Root>(&self, value: &T) -> Result<Receipt<T>> {
        self.core.conn.require_async()?;
        self.insert_at(None, value).await
    }
    /// Inserts child entity `value` under `parent` in a single-operation transaction.
    pub fn insert_under<C: Writable + Child>(&self, parent: &impl Target<C::Parent>, value: &C) -> Result<Receipt<C>> {
        self.drive(self.insert_at(Some(parent.path_of()), value))
    }
    /// Asynchronously inserts child entity `value` under `parent` in a single-operation transaction.
    #[cfg(feature = "async")]
    pub async fn insert_under_async<C: Writable + Child>(&self, parent: &impl Target<C::Parent>, value: &C) -> Result<Receipt<C>> {
        self.core.conn.require_async()?;
        self.insert_at(Some(parent.path_of()), value).await
    }
    both! {
        /// Saves modified fields of `value`, guarded against concurrent changes to the whole node.
        fn save / save_async <T: Writable> (self, value: &mut Loaded<T>) -> Receipt<T> = self; self.save_at(value, false, None)
    }
    both! {
        /// Saves modified fields of `value`, guarded per changed field rather than on the whole node version.
        fn save_by_field / save_by_field_async <T: Writable> (self, value: &mut Loaded<T>) -> Receipt<T> = self; self.save_at(value, true, None)
    }
    both! {
        /// Writes fields changed between `before` and `after`, guarded against concurrent changes to the whole node.
        fn update / update_async <T: Writable> (self, before: &Loaded<T>, after: &T) -> Receipt<T> = self;
    async {
        let state = self.tracked(before, None)?;
        self.update_at(state, after, false, None).await
    } }
    both! {
        /// Writes fields changed between `before` and `after`, guarded per changed field rather than on the whole node version.
        fn update_by_field / update_by_field_async <T: Writable> (self, before: &Loaded<T>, after: &T) -> Receipt<T> = self;
    async {
        let state = self.tracked(before, None)?;
        self.update_at(state, after, true, None).await
    } }
    both! {
        /// Deletes `target` (and its subtree), guarding against concurrent changes when `target` is a [`Loaded`] handle.
        fn delete / delete_async <T: Writable> (self, target: &impl Target<T>) -> Receipt<T> = self;
    self.delete_at(target.path_of(), target.loaded(), None) }
    both! {
        /// As [`EntityDb::save`], and only if the node was not written since `version`, one the caller
        /// read earlier such as the `ETag` of a former request ([`Version::parse`]). A node written
        /// since either version is [`Error::ConcurrentUpdate`].
        fn save_if_version / save_if_version_async <T: Writable> (self, value: &mut Loaded<T>, version: Version) -> Receipt<T> = self;
        self.save_at(value, false, Some(version))
    }
    both! {
        /// As [`EntityDb::update`], with the `version` of [`EntityDb::save_if_version`].
        fn update_if_version / update_if_version_async <T: Writable> (self, before: &Loaded<T>, after: &T, version: Version) -> Receipt<T> = self;
    async {
        let state = self.tracked(before, None)?;
        self.update_at(state, after, false, Some(version)).await
    } }
    both! {
        /// As [`EntityDb::delete`], and only if the node was not written since `version`
        /// (see [`EntityDb::save_if_version`]).
        fn delete_if_version / delete_if_version_async <T: Writable> (self, target: &impl Target<T>, version: Version) -> Receipt<T> = self;
    self.delete_at(target.path_of(), target.loaded(), Some(version)) }

    // ---- stored results (5.5) ----

    async fn lookup_result(&self, key: &str) -> Result<Option<TxnResult>> {
        let Some(answer) = self.core.conn.stored(&json!({"lookup": true, "idempotency_key": key})).await? else { return Ok(None) };
        let version = answer.get("version").and_then(|v| Version::from_json(v).ok());
        let mut receipts = vec![];
        for r in answer["results"].as_array().into_iter().flatten() {
            let op = r["op"].as_str().unwrap_or("");
            // A `require` is stored as an `update` and stays: it advances the node's version.
            if matches!(op, "unchanged" | "check" | "read") {
                continue;
            }
            let path = r["path"].as_str().ok_or_else(|| Error::Decode("txn_result: a result without a path".into()))?;
            let node = self.written_node(path, &r["values"], answer.get("version"));
            receipts.push(self.done(path, Filled { version, outcome: outcome_of(op), replayed: true, node, path: None }));
        }
        Ok(Some(TxnResult { version, receipts }))
    }

    both! {
        /// The stored result of the write under this idempotency key; none when the server keeps none.
        fn txn_result / txn_result_async <> (self, key: &str) -> Option<TxnResult> = self; self.lookup_result(key)
    }
}

/// The guard of an `if_version`: the node has not been written since the version.
fn since(path: &str, version: Version) -> Json {
    json!({"op": "unchanged", "path": path, "since": version.to_string()})
}

// ---- transactions (5) ----

/// How a transaction runs.
///
/// ```
/// use oliviadb::model::TxnOptions;
///
/// let _opts = TxnOptions::new().key("order:7").max_attempts(2);
/// ```
#[derive(Debug, Clone, Default)]
pub struct TxnOptions {
    key: Option<String>,
    max_attempts: Option<usize>,
}
impl TxnOptions {
    /// Creates default transaction options (no idempotency key, up to 4 conflict-retry attempts).
    pub fn new() -> Self {
        TxnOptions::default()
    }
    /// A durable key of the application: the work of a key that has committed is not run again.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }
    /// Sets the maximum number of attempts for [`EntityDb::run_txn_with`].
    pub fn max_attempts(mut self, n: usize) -> Self {
        self.max_attempts = Some(n);
        self
    }
}

struct Dependency {
    path: String,
    version: String,
    /// As read; none: the node was not there.
    node: Option<Json>,
    subtree: bool,
}

#[derive(Default)]
struct Run {
    deps: Vec<Dependency>,
    /// Point reads of this run: the node and the version it was read at.
    cache: HashMap<String, (Option<Json>, String)>,
    writes: Vec<Write>,
    /// The guards of the caller's `if_version`.
    given: Vec<Json>,
    written: HashSet<String>,
    /// An operation failed: the run cannot commit.
    failed: Option<String>,
}

impl Run {
    fn dep(&self, path: &str) -> Option<usize> {
        self.deps.iter().position(|d| d.path == path)
    }
    fn depend(&mut self, path: &str, version: &str, node: Option<Json>, subtree: bool) {
        match self.dep(path) {
            Some(i) => self.deps[i].subtree |= subtree,
            None => self.deps.push(Dependency { path: path.into(), version: version.into(), node, subtree }),
        }
    }
}

/// One attempt of a transaction: first read, then write.
///
/// ```no_run
/// use oliviadb::model::{Address, EntityDb, TxnOptions, Writable};
///
/// # fn run<T: Writable>(db: &EntityDb, at: &Address<T>) -> oliviadb::Result<()> {
/// let opts = TxnOptions::new().key("update:1").max_attempts(3);
/// db.run_txn_with(opts, |tx| -> oliviadb::Result<()> {
///     let cur = tx.get(at)?;
///     tx.save(&cur)?;
///     Ok(())
/// })?;
/// # Ok(()) }
/// ```
pub struct Tx {
    db: EntityDb,
    run: Arc<Mutex<Run>>,
    mark: Arc<Mark>,
}

/// What a listing of a transaction needs of it.
#[derive(Clone)]
pub(crate) struct InRun {
    run: Arc<Mutex<Run>>,
    pub(crate) mark: Arc<Mark>,
}
impl InRun {
    pub(crate) fn open(&self) -> Result<()> {
        if self.mark.status.load(Ordering::SeqCst) != OPEN {
            return Err(Error::Config("this transaction has ended".into()));
        }
        Ok(())
    }
    pub(crate) fn may_read(&self) -> Result<()> {
        self.open()?;
        if !lock(&self.run).writes.is_empty() {
            return Err(Error::ReadAfterWrite("read first, then write: this run has queued a write".into()));
        }
        Ok(())
    }
    /// `list(parent)` depends on the parent and everything under it.
    pub(crate) fn listed(&self, parent: &str, version: &str) {
        lock(&self.run).depend(parent, version, Some(Json::Null), true);
    }
}

enum Attempt<R> {
    Done(R),
    /// A dependency changed: the work may run again.
    Again(Error),
}

impl Tx {
    fn new(db: &EntityDb) -> Tx {
        Tx { db: db.clone(), run: Arc::default(), mark: Arc::new(Mark { status: AtomicU8::new(OPEN), written: Mutex::default() }) }
    }

    #[cfg(feature = "async")]
    fn handle(&self) -> Tx {
        Tx { db: self.db.clone(), run: self.run.clone(), mark: self.mark.clone() }
    }

    fn in_run(&self) -> InRun {
        InRun { run: self.run.clone(), mark: self.mark.clone() }
    }

    /// Keeps that an operation failed, so that a work that goes on cannot commit.
    fn keep<R>(&self, r: Result<R>) -> Result<R> {
        if let Err(e) = &r {
            lock(&self.run).failed.get_or_insert_with(|| e.to_string());
        }
        r
    }

    /// Builds the [`Address`] of a root node of type `T` with `key`.
    pub fn reference<T: Entity>(&self, key: impl Into<T::Key>) -> Address<T>
    where
        T::Source: Root,
    {
        self.db.reference(key)
    }

    /// Point reads by `batchGet`, with the ancestors that are not known to be there.
    async fn points(&self, paths: &[String]) -> Result<Vec<Option<(Json, String)>>> {
        self.in_run().may_read()?;
        let mut wanted: Vec<String> = vec![];
        {
            let run = lock(&self.run);
            for path in paths {
                if run.cache.contains_key(path) {
                    continue;
                }
                let levels: Vec<&str> = path.split('/').collect();
                for end in (2..=levels.len()).step_by(2) {
                    let p = levels[..end].join("/");
                    let there = run.cache.get(&p).is_some_and(|c| c.0.is_some());
                    if (p == *path || !there) && !wanted.contains(&p) {
                        wanted.push(p);
                    }
                }
            }
        }
        let mut nodes: HashMap<String, (Option<Json>, String)> = HashMap::new();
        for chunk in wanted.chunks(GET_ALL) {
            let (got, version) = self.db.batch(chunk, None).await?;
            for (p, n) in chunk.iter().zip(got) {
                nodes.insert(p.clone(), (n, version.clone()));
            }
        }
        let mut run = lock(&self.run);
        let mut out = vec![];
        for path in paths {
            if !run.cache.contains_key(path) {
                let (node, version) = nodes[path].clone();
                match &node {
                    None => {
                        // The highest absent node is the guard: nothing under it can appear without it.
                        let mut top = path.as_str();
                        while let Some((up, _)) = top.rsplit_once('/').and_then(|(a, _)| a.rsplit_once('/')) {
                            if nodes.get(up).is_some_and(|n| n.0.is_none()) {
                                top = up;
                            } else {
                                break;
                            }
                        }
                        let at = nodes[top].1.clone();
                        run.depend(top, &at, None, false);
                    }
                    Some(n) => run.depend(path, &version, Some(n.clone()), false),
                }
                run.cache.insert(path.clone(), (node, version));
            }
            let (node, version) = run.cache[path].clone();
            out.push(node.map(|mut n| {
                n["version"] = json!(version);
                (n, version)
            }));
        }
        Ok(out)
    }

    async fn point<T: Entity>(&self, path: String) -> Result<Option<Loaded<T>>> {
        self.db.known::<T>()?;
        match self.points(std::slice::from_ref(&path)).await?.pop().flatten() {
            Some((n, _)) => self.db.build(&path, &n, Some(&self.mark)).map(Some),
            None => Ok(None),
        }
    }

    async fn fetched<T: Entity>(&self, path: String, plan: String) -> Result<Loaded<T>> {
        self.db.known::<T>()?;
        self.in_run().may_read()?;
        if plan.is_empty() {
            return self.point(path.clone()).await?.ok_or_else(|| self.db.missing(&path));
        }
        let Some(node) = self.db.read_node(&path, &plan).await? else {
            // The absence is guarded as that of any point read.
            self.points(std::slice::from_ref(&path)).await?;
            return Err(self.db.missing(&path));
        };
        let value = self.db.build::<T>(&path, &node, Some(&self.mark))?;
        let version = node.get("version").map(text_of).unwrap_or_default();
        let mut run = lock(&self.run);
        run.depend(&path, &version, Some(Json::Null), true);
        run.cache.entry(path).or_insert((Some(node), version));
        Ok(value)
    }

    async fn all<T: Entity>(&self, paths: Vec<String>) -> Result<Vec<Loaded<T>>> {
        self.db.known::<T>()?;
        let found = self.points(&paths).await?;
        let mut out = vec![];
        for (path, n) in paths.iter().zip(found) {
            let (n, _) = n.ok_or_else(|| self.db.missing(path))?;
            out.push(self.db.build(path, &n, Some(&self.mark))?);
        }
        Ok(out)
    }

    async fn peeked<T: Entity>(&self, path: String) -> Result<Loaded<T>> {
        self.db.known::<T>()?;
        self.in_run().may_read()?;
        let node = self.db.read_node(&path, "").await?.ok_or_else(|| self.db.missing(&path))?;
        self.db.build(&path, &node, Some(&self.mark))
    }
}

macro_rules! tx_read {
    ($(#[$doc:meta])* fn $name:ident / $aname:ident <$($g:ident : $b:path),*> ($self:ident, $($arg:ident : $ty:ty),*) -> $out:ty; $body:expr) => {
        $(#[$doc])*
        pub fn $name<$($g: $b),*>(&mut $self, $($arg: $ty),*) -> Result<$out> {
            let r = $self.db.drive($body);
            $self.keep(r)
        }
        $(#[$doc])*
        #[cfg(feature = "async")]
        pub async fn $aname<$($g: $b),*>(&mut $self, $($arg: $ty),*) -> Result<$out> {
            $self.db.core.conn.require_async()?;
            let r = $body.await;
            $self.keep(r)
        }
    };
}

impl Tx {
    tx_read! {
        /// Reads the node at `at` inside this transaction, recording a read dependency if present.
        fn find / find_async <T: Entity> (self, at: &impl Target<T>) -> Option<Loaded<T>>; self.point(at.path_of())
    }
    tx_read! {
        /// Reads the node at `at` inside this transaction and records a commit-time version dependency.
        fn get / get_async <T: Entity> (self, at: &impl Target<T>) -> Loaded<T>; self.fetched(at.path_of(), String::new())
    }
    tx_read! {
        /// Reads the node at `at` together with `fetch` child collections, recording a commit-time dependency.
        fn get_with / get_with_async <T: Entity, C: Entity> (self, at: &impl Target<T>, fetch: &[Collection<T, C>]) -> Loaded<T>;
    self.fetched(at.path_of(), plan(fetch)) }
    tx_read! {
        /// Reads every node in `at` in one batch inside this transaction, recording commit-time dependencies.
        fn get_all / get_all_async <T: Entity, A: Target<T>> (self, at: &[A]) -> Vec<Loaded<T>>;
    self.all(at.iter().map(Target::path_of).collect()) }
    tx_read! {
        /// Reads at once, like `get`, and adds no dependency.
        fn peek / peek_async <T: Entity> (self, at: &impl Target<T>) -> Loaded<T>; self.peeked(at.path_of())
    }

    /// The children of a node; the run depends on the whole node.
    pub fn list<C: Child>(&mut self, parent: &impl Target<C::Parent>) -> Listing<C> {
        Listing::new(self.db.clone(), Some(parent.path_of()), Some(self.in_run()))
    }
    /// The roots, with no dependency.
    pub fn list_unguarded<T: Root>(&mut self) -> Listing<T> {
        Listing::new(self.db.clone(), None, None).reading_first(self.in_run())
    }
    /// Looks up one entity by unique index without adding a commit-time dependency guard.
    pub fn find_by_unguarded<T: Entity, V, M, F: IndexFields<T, V, M>>(&mut self, fields: F, values: V) -> Result<Option<Loaded<T>>> {
        let r = self.db.drive(listing::find_by(&self.db, &fields.names(), F::values(values), Some(self.in_run())));
        self.keep(r)
    }
    /// Asynchronously looks up one entity by unique index without adding a commit-time dependency guard.
    #[cfg(feature = "async")]
    pub async fn find_by_unguarded_async<T: Entity, V, M, F: IndexFields<T, V, M>>(&mut self, fields: F, values: V) -> Result<Option<Loaded<T>>> {
        self.db.core.conn.require_async()?;
        let r = listing::find_by(&self.db, &fields.names(), F::values(values), Some(self.in_run())).await;
        self.keep(r)
    }
    /// Lists entities through an index without adding a commit-time dependency guard.
    pub fn list_by_unguarded<T: Entity, V, M, F: IndexFields<T, V, M>>(&mut self, fields: F, values: V) -> Result<Listing<T>> {
        let r = listing::list_by(&self.db, &fields.names(), F::values(values), Some(self.in_run()));
        self.keep(r)
    }

    // ---- queued writes ----

    /// Queues a write; a handle kept beyond its run queues nothing.
    fn push<T>(&mut self, w: Write) -> Result<Receipt<T>> {
        let receipt = self.db.receipt(&w);
        {
            // Checked under the run's lock: `end` takes the writes and closes the run under it.
            let mut run = lock(&self.run);
            self.in_run().open()?;
            run.writes.push(w);
        }
        Ok(receipt)
    }

    /// Queues an insert of root entity `value` in this transaction.
    pub fn insert<T: Writable + Root>(&mut self, value: &T) -> Result<Receipt<T>> {
        let w = self.db.insert_write(None, value);
        let w = self.keep(w)?;
        self.push(w)
    }
    /// Queues an insert of child entity `value` under `parent` in this transaction.
    pub fn insert_under<C: Writable + Child>(&mut self, parent: &impl Target<C::Parent>, value: &C) -> Result<Receipt<C>> {
        let w = self.db.insert_write(Some(&parent.path_of()), value);
        let w = self.keep(w)?;
        self.push(w)
    }

    /// The state of a value this run read.
    fn mine<'a, T: Entity>(&self, v: &'a Loaded<T>) -> Result<&'a State> {
        let s = self.db.tracked(v, Some(&self.mark))?;
        if !s.run.as_ref().is_some_and(|r| Arc::ptr_eq(r, &self.mark)) {
            return Err(Error::StaleEntity(format!("{}: a transaction writes only values its own run read", s.path)));
        }
        Ok(s)
    }

    fn once(&self, path: &str) -> Result<()> {
        if !lock(&self.run).written.insert(path.to_string()) {
            return Err(Error::DuplicateWrite(format!("{path}: written twice in one run")));
        }
        Ok(())
    }

    /// A value from `peek` or an unguarded read gets a guard.
    fn guard(&self, s: &State) {
        let version = s.version.map(|v| v.to_string()).unwrap_or_default();
        lock(&self.run).depend(&s.path, &version, Some(Json::Null), false);
    }

    fn change<T: Writable>(&mut self, before: &Loaded<T>, after: &T, by_field: bool) -> Result<Receipt<T>> {
        let state = self.mine(before)?;
        let (checks, write) = self.db.update_write(state, after, by_field)?;
        let Some(write) = write else { return Ok(self.db.unchanged(state)) };
        self.once(&state.path)?;
        if by_field {
            for c in checks {
                self.push::<T>(c)?;
            }
        } else {
            self.guard(state);
        }
        self.push(write)
    }

    /// Queues an update for mutated fields of `value` guarded by its loaded version.
    pub fn save<T: Writable>(&mut self, value: &Loaded<T>) -> Result<Receipt<T>> {
        let r = self.change(value, &value.value, false);
        self.keep(r)
    }
    /// Queues an update for differences between `before` and `after` guarded by `before`'s loaded version.
    pub fn update<T: Writable>(&mut self, before: &Loaded<T>, after: &T) -> Result<Receipt<T>> {
        let r = self.change(before, after, false);
        self.keep(r)
    }
    /// Queues an update for mutated fields of `value` guarded per changed field rather than whole-node version.
    pub fn save_by_field<T: Writable>(&mut self, value: &Loaded<T>) -> Result<Receipt<T>> {
        let r = self.change(value, &value.value, true);
        self.keep(r)
    }
    /// Queues an update for differences between `before` and `after` guarded per changed field.
    pub fn update_by_field<T: Writable>(&mut self, before: &Loaded<T>, after: &T) -> Result<Receipt<T>> {
        let r = self.change(before, after, true);
        self.keep(r)
    }

    fn since(&mut self, path: &str, version: Version) {
        lock(&self.run).given.push(since(path, version));
    }

    /// As [`Tx::save`], with the `version` of [`EntityDb::save_if_version`]; a run it refuses is not
    /// repeated.
    pub fn save_if_version<T: Writable>(&mut self, value: &Loaded<T>, version: Version) -> Result<Receipt<T>> {
        let receipt = self.save(value)?;
        self.since(&value.path_of(), version);
        Ok(receipt)
    }
    /// As [`Tx::update`], with the `version` of [`EntityDb::save_if_version`].
    pub fn update_if_version<T: Writable>(&mut self, before: &Loaded<T>, after: &T, version: Version) -> Result<Receipt<T>> {
        let receipt = self.update(before, after)?;
        self.since(&before.path_of(), version);
        Ok(receipt)
    }
    /// As [`Tx::delete`], only if the node was not written since `version`.
    pub fn delete_if_version<T: Writable>(&mut self, target: &impl Target<T>, version: Version) -> Result<Receipt<T>> {
        let receipt = self.delete(target)?;
        self.since(&target.path_of(), version);
        Ok(receipt)
    }

    /// Queues a delete of `target` (guarded by loaded version when `target` is a [`Loaded`] entity).
    pub fn delete<T: Writable>(&mut self, target: &impl Target<T>) -> Result<Receipt<T>> {
        let path = target.path_of();
        let known = self.db.known::<T>().and_then(|_| {
            if let Some(v) = target.loaded() {
                let s = self.mine(v)?;
                self.guard(s);
            }
            Ok(())
        });
        self.keep(known)?;
        let w = Write::new(json!({"op": "delete", "path": path}), &path);
        self.push(w)
    }

    fn field_write<T: Writable>(&mut self, target: &impl Target<T>, member: &str, name: &str, value: Json) -> Result<Receipt<T>> {
        let m = self.db.known::<T>();
        let m = self.keep(m)?;
        let path = target.path_of();
        let value = at_scale_or(&self.db.core, &m.path, name, &value);
        let mut one = Map::new();
        one.insert(name.to_string(), value);
        let mut wire = json!({"op": "update", "path": path, "returning": true});
        wire[member] = Json::Object(one);
        self.push(Write::new(wire, &path))
    }

    /// Adds to a number on the server: no read, no conflict.
    pub fn increment<T: Writable, V: Numeric>(&mut self, target: &impl Target<T>, field: Field<T, V>, amount: V::Amount) -> Result<Receipt<T>> {
        self.field_write(target, "add", field.name, amount.to_wire())
    }
    /// Queues a single-field update setting `field` to `value` on `target`.
    pub fn set<T: Writable, V: Value>(&mut self, target: &impl Target<T>, field: Field<T, V>, value: impl Into<V>) -> Result<Receipt<T>> {
        self.field_write(target, "fields", field.name, value.into().to_wire())
    }

    fn check_write<T: Entity>(&mut self, target: &impl Target<T>, condition: Cond<T>, name: Option<&str>) -> Result<()> {
        let k = self.db.known::<T>();
        self.keep(k)?;
        let path = target.path_of();
        let mut w = Write::new(json!({"op": "check", "path": path, "where": condition.wire}), &path);
        w.check_name = name.map(Into::into);
        self.push::<T>(w).map(drop)
    }
    /// The transaction commits only when the condition holds.
    pub fn check<T: Entity>(&mut self, target: &impl Target<T>, condition: Cond<T>) -> Result<()> {
        self.check_write(target, condition, None)
    }
    /// [`Tx::check`] whose refusal carries `name`.
    pub fn check_named<T: Entity>(&mut self, target: &impl Target<T>, condition: Cond<T>, name: &str) -> Result<()> {
        self.check_write(target, condition, Some(name))
    }
    /// The transaction commits only when the declared condition holds.
    pub fn require<T: Writable>(&mut self, target: &impl Target<T>, condition: Declared<T>) -> Result<()> {
        let k = self.db.known::<T>();
        self.keep(k)?;
        let path = target.path_of();
        let mut w = Write::new(json!({"op": "update", "path": path, "fields": {}, "require": [condition.name]}), &path);
        w.last = condition.after;
        self.push::<T>(w).map(drop)
    }

    // ---- the end ----

    fn abandon(&self) {
        self.mark.status.store(ABANDONED, Ordering::SeqCst);
    }

    fn release(&self, writes: &[Write]) {
        lock(&self.mark.written).extend(writes.iter().filter(|w| w.op() != "check").map(|w| w.path.clone()));
        self.mark.status.store(COMMITTED, Ordering::SeqCst);
    }

    /// A run that only read nodes is confirmed by one snapshot that shows them as read.
    async fn confirm(&self, deps: &[Dependency]) -> Result<Option<Error>> {
        let paths: Vec<String> = deps.iter().map(|d| d.path.clone()).collect();
        let (nodes, _) = self.db.batch(&paths, None).await?;
        for (d, now) in deps.iter().zip(nodes) {
            let same = match (&d.node, now) {
                (None, None) => true,
                (Some(was), Some(now)) => ["layout", "fields"].iter().all(|m| was.get(m) == now.get(m)),
                _ => false,
            };
            if !same {
                return Ok(Some(Error::ConcurrentUpdate(Box::new(changed(&d.path)))));
            }
        }
        Ok(None)
    }

    async fn end(&self, key: Option<String>) -> Result<Option<Error>> {
        let (deps, mut writes, given, failed) = {
            let mut run = lock(&self.run);
            self.mark.status.store(COMMITTING, Ordering::SeqCst);
            (std::mem::take(&mut run.deps), std::mem::take(&mut run.writes), std::mem::take(&mut run.given), run.failed.take())
        };
        if let Some(why) = failed {
            return Err(Error::Config(format!("an operation of this run failed, so it cannot commit: {why}")));
        }
        let mut checks: Vec<Json> = deps
            .iter()
            .map(|d| {
                let mut op = json!({"op": "unchanged", "path": d.path, "since": d.version});
                if d.subtree {
                    op["scope"] = json!("aggregate");
                }
                op
            })
            .collect();
        let dependencies = checks.len();
        let guarded = !given.is_empty();
        checks.extend(given);
        // Sent in this order, so a refusal's `op_index` names the write at the same place.
        writes.sort_by_key(|w| w.last);
        if writes.is_empty() {
            if checks.is_empty() {
                self.release(&writes);
                return Ok(None);
            }
            if !guarded && checks.len() <= GET_ALL && !deps.iter().any(|d| d.subtree) {
                let again = self.confirm(&deps).await?;
                if again.is_none() {
                    self.release(&writes);
                }
                return Ok(again);
            }
        }
        match self.db.commit(&checks, &writes, key).await {
            Ok(()) => {
                self.release(&writes);
                Ok(None)
            }
            // Only a dependency's refusal is run again: a write's own guard is the caller's.
            Err(Error::ConcurrentUpdate(p)) if p.op_index().is_some_and(|i| i < dependencies) => Ok(Some(Error::ConcurrentUpdate(p))),
            Err(e) => Err(e),
        }
    }

    async fn finish<R, E: From<Error>>(self, outcome: std::result::Result<R, E>, key: Option<String>) -> std::result::Result<Attempt<R>, E> {
        match outcome {
            Ok(r) => match self.end(key).await {
                Ok(None) => Ok(Attempt::Done(r)),
                Ok(Some(e)) => {
                    self.abandon();
                    Ok(Attempt::Again(e))
                }
                Err(e) => {
                    self.abandon();
                    Err(e.into())
                }
            },
            Err(e) => {
                self.abandon();
                Err(e)
            }
        }
    }
}

const TXN_ATTEMPTS: usize = 1 + crate::dsl::TXN_RETRIES;

impl EntityDb {
    async fn not_committed(&self, key: Option<&str>) -> Result<()> {
        if let Some(k) = key {
            if let Some(result) = self.lookup_result(k).await? {
                return Err(Error::AlreadyCommitted { key: k.to_string(), result: Box::new(result) });
            }
        }
        Ok(())
    }

    /// Runs `work` and commits it, again when a node it read changed. `work` may run more than once:
    /// mail and payments that must happen once go after the commit.
    pub fn run_txn<R, E: From<Error>>(&self, work: impl FnMut(&mut Tx) -> std::result::Result<R, E>) -> std::result::Result<R, E> {
        self.run_txn_with(TxnOptions::new(), work)
    }

    /// [`EntityDb::run_txn`] that runs `work` once.
    pub fn transaction<R, E: From<Error>>(&self, work: impl FnMut(&mut Tx) -> std::result::Result<R, E>) -> std::result::Result<R, E> {
        self.run_txn_with(TxnOptions::new().max_attempts(1), work)
    }

    /// Runs `work` with explicit [`TxnOptions`] (such as an idempotency key and retry attempt limit).
    pub fn run_txn_with<R, E: From<Error>>(
        &self,
        options: TxnOptions,
        mut work: impl FnMut(&mut Tx) -> std::result::Result<R, E>,
    ) -> std::result::Result<R, E> {
        self.drive(self.not_committed(options.key.as_deref()))?;
        let attempts = options.max_attempts.unwrap_or(TXN_ATTEMPTS).max(1);
        let mut attempt = 1;
        loop {
            let mut tx = Tx::new(self);
            let outcome = work(&mut tx);
            // The end of a run is one future of the engine: its own error type goes around `drive`.
            let mut ended = None;
            self.drive(async {
                ended = Some(tx.finish(outcome, options.key.clone()).await);
                Ok(())
            })?;
            match ended.expect("the run has ended")? {
                Attempt::Done(r) => return Ok(r),
                Attempt::Again(e) if attempt >= attempts => return Err(e.into()),
                Attempt::Again(_) => {}
            }
            self.drive(async {
                self.core.conn.pause(pause(attempt)).await;
                Ok(())
            })?;
            attempt += 1;
        }
    }

    /// [`EntityDb::run_txn_with`] over a native connection on tokio: `work` gets the run's handle by
    /// value and uses its `*_async` methods (`|mut tx| async move { .. }`), so that the future is
    /// `Send` where the work's is.
    #[cfg(feature = "async")]
    pub async fn run_txn_async<R, E, F>(&self, options: TxnOptions, mut work: impl FnMut(Tx) -> F) -> std::result::Result<R, E>
    where
        E: From<Error>,
        F: std::future::Future<Output = std::result::Result<R, E>>,
    {
        self.core.conn.require_async()?;
        self.not_committed(options.key.as_deref()).await?;
        let attempts = options.max_attempts.unwrap_or(TXN_ATTEMPTS).max(1);
        let mut attempt = 1;
        loop {
            let tx = Tx::new(self);
            let outcome = work(tx.handle()).await;
            match tx.finish(outcome, options.key.clone()).await? {
                Attempt::Done(r) => return Ok(r),
                Attempt::Again(e) if attempt >= attempts => return Err(e.into()),
                Attempt::Again(_) => {}
            }
            self.core.conn.pause(pause(attempt)).await;
            attempt += 1;
        }
    }
}
