// SPDX-License-Identifier: Apache-2.0
//! Listings of version 2 code (spec `sdk-dsl.md` 3.2, OliviaDB/oliviadb#353): the generated `list_..` function of
//! a `list`, `range` or `lookup` grant gives a [`Listing`]; [`Db::list`](super::db::Db::list) reads one page of it,
//! [`Db::next`](super::db::Db::next) the following one and [`Db::all`](super::db::Db::all) every item.

use super::db::{AsOf, Cond, NodeKey};
use super::keytext::encode_part;
use super::{FindHit, Version, Wire, WireError};
pub use crate::dsl::Snapshot;
pub(crate) mod totals;
use crate::cursor::{self, Identity};
use crate::error::{Error, Result, NOT_A_CURSOR};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

/// What `from` and `to` of a listing take: the key of the listed type (or the generated `...Bound` of a key of
/// several parts), or the last part of an index.
pub trait Bound {
    /// The bound as the request carries it.
    fn text(&self) -> Result<String>;
}

/// A listing of a type without a key has no `from` and `to`.
impl Bound for std::convert::Infallible {
    fn text(&self) -> Result<String> {
        match *self {}
    }
}

impl Cond for std::convert::Infallible {
    fn to_cond(&self) -> serde_json::Map<String, Value> {
        match *self {}
    }
}

impl<W: Wire> Bound for W {
    fn text(&self) -> Result<String> {
        Ok(part(&self.to_wire()))
    }
}

fn part(v: &Value) -> String {
    match v {
        Value::String(s) => encode_part(s),
        other => encode_part(&other.to_string()),
    }
}

/// The text of a bound of a key: the leading parts of `wire` that are given, in the order of `names`.
pub fn key_bound(wire: &Value, names: &[&str]) -> Result<String> {
    let given = |n: &str| wire.get(n).filter(|v| !v.is_null());
    let mut parts = vec![];
    for (i, n) in names.iter().enumerate() {
        let Some(v) = given(n) else {
            if let Some(later) = names[i + 1..].iter().find(|m| given(m).is_some()) {
                return Err(Error::Config(format!("a bound names the leading parts of the key: {later} is given without {n}")));
            }
            break;
        };
        parts.push(part(v));
    }
    if parts.is_empty() {
        return Err(Error::Config("a bound names at least the first part of the key".into()));
    }
    Ok(parts.join(","))
}

/// The path of the nodes of the type `leaf` under the nodes the keys name (`Customer/C1/Account`).
pub fn child_path(parents: &[&dyn NodeKey], leaf: &str) -> Result<String> {
    if parents.is_empty() {
        return Ok(encode_part(leaf));
    }
    Ok(format!("{}/{}", super::db::node_path(parents)?, encode_part(leaf)))
}

/// Where a listing goes on: opaque text, to be stored and given back to [`Listing::after`].
///
/// ```
/// use oliviadb::v2::Cursor;
///
/// let c = Cursor::new("opaque-token");
/// assert_eq!(c.to_string(), "opaque-token");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor(String);

impl Cursor {
    /// A cursor read back from its text.
    pub fn new(text: impl Into<String>) -> Cursor {
        Cursor(text.into())
    }

    pub(crate) fn text(&self) -> &str {
        &self.0
    }

    fn of(listing: &Identity, state: &str, after: &str) -> Cursor {
        Cursor(cursor::write(listing, state, after))
    }

    /// `[listing, order, state, next]` of a cursor of a 0.7.0 client: hex of a JSON array, no checksum.
    fn older(&self) -> Option<[String; 4]> {
        let t = self.0.as_str();
        if t.len() & 1 == 1 {
            return None;
        }
        let bytes = (0..t.len()).step_by(2).map(|i| t.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok()));
        serde_json::from_slice(&bytes.collect::<Option<Vec<u8>>>()?).ok()
    }
}

impl fmt::Display for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

type Node<T> = Arc<dyn Fn(&Value) -> std::result::Result<T, WireError> + Send + Sync>;
type Hit<T> = Arc<dyn Fn(String, String, Option<Value>) -> std::result::Result<T, WireError> + Send + Sync>;

enum Source<T> {
    Nodes(Node<T>),
    Index { name: &'static str, key: String, hit: Hit<T> },
}

impl<T> Clone for Source<T> {
    fn clone(&self) -> Self {
        match self {
            Source::Nodes(f) => Source::Nodes(f.clone()),
            Source::Index { name, key, hit } => Source::Index { name, key: key.clone(), hit: hit.clone() },
        }
    }
}

/// What a listing asks for, without the types of its options.
pub(super) struct Query<T> {
    path: String,
    source: Source<T>,
    state_allowed: bool,
    from: Option<String>,
    to: Option<String>,
    after: Option<Cursor>,
    limit: Option<u32>,
    desc: bool,
    where_: Option<String>,
    as_of: Option<String>,
    snapshot: Option<Snapshot>,
    /// The most nodes one request may examine: the grant's `limit`.
    grant_limit: Option<u32>,
    /// What an option could not be built from; the request fails with it.
    refused: Option<String>,
}

impl<T> Clone for Query<T> {
    fn clone(&self) -> Self {
        Query {
            path: self.path.clone(),
            source: self.source.clone(),
            state_allowed: self.state_allowed,
            from: self.from.clone(),
            to: self.to.clone(),
            after: self.after.clone(),
            limit: self.limit,
            desc: self.desc,
            where_: self.where_.clone(),
            as_of: self.as_of.clone(),
            snapshot: self.snapshot,
            grant_limit: self.grant_limit,
            refused: self.refused.clone(),
        }
    }
}

/// One listing a profile grants. `B` is what [`from`](Listing::from) and [`to`](Listing::to) take, `C` the
/// condition [`where_`](Listing::where_) takes.
pub struct Listing<T, B, C> {
    q: Query<T>,
    types: PhantomData<fn(B, C)>,
}

impl<T, B, C> Clone for Listing<T, B, C> {
    fn clone(&self) -> Self {
        Listing { q: self.q.clone(), types: PhantomData }
    }
}

impl<T> Query<T> {
    fn new(path: String, source: Source<T>, state_allowed: bool) -> Query<T> {
        Query {
            path,
            source,
            state_allowed,
            from: None,
            to: None,
            after: None,
            limit: None,
            desc: false,
            where_: None,
            as_of: None,
            snapshot: None,
            grant_limit: None,
            refused: None,
        }
    }

    /// What a cursor is bound to.
    fn identity(&self) -> Identity<'_> {
        let (index, key) = match &self.source {
            Source::Index { name, key, .. } => (Some(*name), Some(key.as_str())),
            Source::Nodes(_) => (None, None),
        };
        let order = if self.desc { "desc" } else { "asc" };
        [Some(&self.path), index, key, self.from.as_deref(), self.to.as_deref(), Some(order), self.where_.as_deref()]
    }

    /// What a cursor names: the path, or the index and its leading parts.
    fn id(&self) -> String {
        match &self.source {
            Source::Nodes(_) => self.path.clone(),
            Source::Index { name, key, .. } => format!("index:{name}:{key}"),
        }
    }
}

impl<T, B: Bound, C: Cond> Listing<T, B, C> {
    /// Used by generated code: the nodes under a collection path.
    pub fn nodes(path: Result<String>, read: fn(&Value) -> std::result::Result<T, WireError>, state_allowed: bool) -> Self
    where
        T: 'static,
    {
        let (path, refused) = match path {
            Ok(p) => (p, None),
            Err(e) => (String::new(), Some(e.to_string())),
        };
        let mut q = Query::new(path, Source::Nodes(Arc::new(read)), state_allowed);
        q.refused = refused;
        Listing { q, types: PhantomData }
    }

    /// The listing behind the last node a tree holds ([`Tree::rest`](super::db::Tree::rest)).
    pub(super) fn rest(self, cuts: &std::collections::BTreeMap<String, String>, version: Version) -> Option<Self> {
        if matches!(self.q.source, Source::Index { .. }) {
            return None;
        }
        let after = cuts.get(&self.q.path)?;
        let version = if self.q.state_allowed { version.to_string() } else { String::new() };
        let cursor = Cursor::of(&self.q.identity(), &version, after);
        Some(self.after(cursor))
    }

    fn with(mut self, f: impl FnOnce(&mut Query<T>)) -> Self {
        f(&mut self.q);
        self
    }

    fn bound(self, b: &B, set: impl FnOnce(&mut Query<T>, String)) -> Self {
        let text = b.text();
        self.with(|q| match text {
            Ok(t) => set(q, t),
            Err(e) => q.refused = Some(e.to_string()),
        })
    }

    /// Starts at these leading key parts (inclusive): the lower end, in either order.
    #[allow(clippy::should_implement_trait, clippy::wrong_self_convention)]
    pub fn from(self, bound: B) -> Self {
        self.bound(&bound, |q, t| q.from = Some(t))
    }
    /// Ends at these leading key parts (inclusive).
    pub fn to(self, bound: B) -> Self {
        self.bound(&bound, |q, t| q.to = Some(t))
    }
    /// Goes on behind a page's cursor.
    pub fn after(self, cursor: Cursor) -> Self {
        self.with(|q| q.after = Some(cursor))
    }
    /// The most items of one page.
    pub fn limit(self, n: u32) -> Self {
        self.with(|q| q.limit = Some(n))
    }
    /// Reverse key order (not of an index listing).
    pub fn descending(self) -> Self {
        self.with(|q| {
            q.desc = true;
            if matches!(q.source, Source::Index { .. }) {
                q.refused = Some("an index listing has no descending order".into());
            }
        })
    }
    /// Only the items the condition holds for (the generated `...Cond`).
    pub fn where_(self, condition: C) -> Self {
        let text = Value::Object(condition.to_cond()).to_string();
        self.with(|q| q.where_ = Some(text))
    }
    /// The state at a version or a moment (the profile must say `as_of allowed`).
    pub fn as_of(self, as_of: impl Into<AsOf>) -> Self {
        let text = match as_of.into() {
            AsOf::Version(v) => v.to_string(),
            AsOf::Time(t) => crate::dsl::rfc3339_utc(t),
        };
        self.with(|q| q.as_of = Some(text))
    }
    /// [`Snapshot::Required`]: every page from one state, or the server's refusal (the profile does not say
    /// `as_of allowed`). [`Snapshot::Any`]: such a profile is read over the data as they change. Without it
    /// a page read is `Any` and a total ([`Db::sum`](super::db::Db::sum), ...) is `Required`.
    pub fn snapshot(self, snapshot: Snapshot) -> Self {
        self.with(|q| q.snapshot = Some(snapshot))
    }
    /// Used by generated code: the grant's `limit`.
    #[doc(hidden)]
    pub fn grant_limit(self, n: u32) -> Self {
        self.with(|q| q.grant_limit = Some(n))
    }
}

impl<R, B: Bound, C: Cond> Listing<FindHit<R>, B, C> {
    /// Used by generated code: the entries of an index, `key` its leading parts.
    pub fn hits(index: &'static str, key: &[String], read: fn(&Value) -> std::result::Result<R, WireError>, state_allowed: bool) -> Self
    where
        R: 'static,
    {
        let hit: Hit<FindHit<R>> = Arc::new(move |path, record, root: Option<Value>| Ok(FindHit { path, record, root: root.map(|r| read(&r)).transpose()? }));
        let source = Source::Index { name: index, key: key.join(","), hit };
        Listing { q: Query::new(String::new(), source, state_allowed), types: PhantomData }
    }
}

/// One page of a listing.
pub struct Page<T> {
    /// The page's values, or the hits of an index listing.
    pub items: Vec<T>,
    /// Where the listing goes on; `None` after the last page. A page may hold no item and still have one.
    pub cursor: Option<Cursor>,
    /// Whether everything the listing read up to and including this page came from one state.
    pub one_state: bool,
    /// The version the page was read at.
    pub version: Version,
    query: Query<T>,
}

impl<T> Page<T> {
    /// Returns `true` when another page may follow (`cursor().is_some()`).
    pub fn has_more(&self) -> bool {
        self.cursor.is_some()
    }
}

/// The query of a listing, and of the page after `page` (`None` after the last).
#[cfg(feature = "async")]
pub(super) fn query_of<T, B, C>(listing: &Listing<T, B, C>) -> Query<T> {
    listing.q.clone()
}

#[cfg(feature = "async")]
pub(super) fn after<T>(page: &Page<T>) -> Option<Query<T>> {
    let cursor = page.cursor.as_ref()?;
    let mut q = page.query.clone();
    q.after = Some(cursor.clone());
    Some(q)
}

#[cfg(feature = "async")]
pub(super) fn read<T>(conn: &crate::dsl::Conn, q: &Query<T>) -> Result<Page<T>> {
    read_page(conn, q)
}

fn read_page<T>(conn: &crate::dsl::Conn, q: &Query<T>) -> Result<Page<T>> {
    if let Some(why) = &q.refused {
        return Err(Error::Config(why.clone()));
    }
    let id = q.id();
    let order = if q.desc { "desc" } else { "asc" };
    let mut pinned = q.as_of.clone();
    let mut one_state = true;
    let mut params: Vec<(&'static str, String)> = vec![];
    let mut add = |name: &'static str, value: &Option<String>| {
        if let Some(v) = value {
            params.push((name, v.clone()));
        }
    };
    add("from", &q.from);
    add("to", &q.to);
    if let Some(c) = &q.after {
        let (version, after) = match cursor::read(&q.identity(), c.text()) {
            Some(found) => found,
            None => {
                let Some([of, o, version, after]) = c.older() else {
                    return Err(Error::Config(NOT_A_CURSOR.into()));
                };
                if of != id || o != order {
                    return Err(Error::Config(format!("the cursor is of another listing or order ({of} {o}), not of {id} {order}")));
                }
                (version, after)
            }
        };
        pinned = pinned.or_else(|| Some(version).filter(|v| !v.is_empty()));
        if pinned.is_none() && q.snapshot == Some(Snapshot::Required) {
            return Err(Error::Config("the cursor carries no state: it is of a listing read without one".into()));
        }
        one_state = pinned.is_some();
        add("after", &Some(after));
    }
    add("limit", &q.limit.map(|n| n.to_string()));
    add("order", &q.desc.then(|| "desc".to_string()));
    add("where", &q.where_);
    add("as_of", &pinned);
    let decode = |e: WireError| Error::Decode(e.0);
    let (items, next, version) = match &q.source {
        Source::Nodes(read) => {
            let v = conn.v2_list(&q.path, &params)?;
            let nodes = v["nodes"].as_array().ok_or_else(|| Error::Decode("a listing without nodes".into()))?;
            let items = nodes.iter().map(|n| read(n).map_err(decode)).collect::<Result<Vec<T>>>()?;
            (items, v["next"].as_str().map(str::to_string), Version::from_json(&v["version"]).map_err(|e| Error::Decode(e.to_string()))?)
        }
        Source::Index { name, key, hit } => {
            if !key.is_empty() {
                params.push(("key", key.clone()));
            }
            let (hits, next, version) = conn.v2_lookup_page(name, &params)?;
            let items = hits.into_iter().map(|(p, r, root)| hit(p, r, root).map_err(decode)).collect::<Result<Vec<T>>>()?;
            (items, next, Version::parse(&version.to_string()).map_err(|e| Error::Decode(e.to_string()))?)
        }
    };
    if pinned.is_none() && (q.state_allowed || q.snapshot == Some(Snapshot::Required)) {
        pinned = Some(version.to_string());
    }
    let cursor = next.map(|n| Cursor::of(&q.identity(), pinned.as_deref().unwrap_or(""), &n));
    Ok(Page { items, cursor, one_state, version, query: q.clone() })
}

pub(super) fn page<T, B, C>(conn: &crate::dsl::Conn, listing: &Listing<T, B, C>) -> Result<Page<T>> {
    read_page(conn, &listing.q)
}

pub(super) fn next<T>(conn: &crate::dsl::Conn, page: &Page<T>) -> Result<Option<Page<T>>> {
    let Some(cursor) = &page.cursor else { return Ok(None) };
    let mut q = page.query.clone();
    q.after = Some(cursor.clone());
    read_page(conn, &q).map(Some)
}

/// A `ref` field of the items of a page, made by the generated `..Include` types: [`super::db::Db::include`]
/// reads the nodes it names (spec `sdk-dsl.md` 3.7).
pub struct Include<T, R> {
    target: &'static str,
    reference: fn(&T) -> Option<&str>,
    read: fn(&Value) -> std::result::Result<R, WireError>,
}

impl<T, R> Include<T, R> {
    /// Used by generated code: the type path of the target, the reference's text of an item, and the read.
    pub fn new(target: &'static str, reference: fn(&T) -> Option<&str>, read: fn(&Value) -> std::result::Result<R, WireError>) -> Self {
        Include { target, reference, read }
    }

    fn path(&self, text: &str) -> Result<String> {
        let types: Vec<&str> = self.target.split('/').collect();
        let keys: Vec<&str> = text.split('/').collect();
        if types.len() != keys.len() {
            return Err(Error::Decode(format!("a reference to {} names {} levels, got {text:?}", self.target, types.len())));
        }
        Ok(types.iter().zip(&keys).map(|(t, k)| format!("{t}/{k}")).collect::<Vec<_>>().join("/"))
    }
}

/// A page and the nodes a reference field of its items names.
pub struct Included<'p, T, R> {
    /// Source page whose references were resolved.
    pub page: &'p Page<T>,
    /// The targets that were read, by the reference's text.
    pub targets: BTreeMap<String, R>,
    /// The targets whose own read failed (forbidden, not found), by the reference's text.
    pub failed: BTreeMap<String, Error>,
    /// Whether the page and the targets are of one state.
    pub one_state: bool,
}

impl<T, R> Included<'_, T, R> {
    /// The target a reference names; `None` when it failed (see `failed`).
    pub fn get<M>(&self, reference: &super::Ref<M>) -> Option<&R> {
        self.targets.get(reference.text())
    }
}

/// The references of a page to read, and how to read them.
pub(super) struct Wanted<R> {
    texts: Vec<String>,
    paths: Vec<String>,
    as_of: Option<String>,
    read: fn(&Value) -> std::result::Result<R, WireError>,
    state_allowed: bool,
    required: bool,
    one_state: bool,
}

/// The targets read and those that failed.
pub(super) struct Found<R> {
    targets: BTreeMap<String, R>,
    failed: BTreeMap<String, Error>,
    one_state: bool,
}

pub(super) fn wanted<T, R>(page: &Page<T>, include: &Include<T, R>) -> Result<Wanted<R>> {
    let mut texts: Vec<String> = vec![];
    let mut seen = BTreeSet::new();
    for text in page.items.iter().filter_map(include.reference).filter(|t| !t.is_empty()) {
        if seen.insert(text) {
            texts.push(text.to_string());
        }
    }
    let q = &page.query;
    let pinned = q.state_allowed || q.snapshot == Some(Snapshot::Required);
    let paths = texts.iter().map(|t| include.path(t)).collect::<Result<Vec<_>>>()?;
    Ok(Wanted {
        one_state: page.one_state && (q.state_allowed || texts.is_empty()),
        as_of: pinned.then(|| page.version.to_string()),
        read: include.read,
        state_allowed: q.state_allowed,
        required: q.snapshot == Some(Snapshot::Required),
        texts,
        paths,
    })
}

pub(super) fn fetch<R>(conn: &crate::dsl::Conn, wanted: Wanted<R>) -> Result<Found<R>> {
    let (mut targets, mut failed) = (BTreeMap::new(), BTreeMap::new());
    for (texts, paths) in wanted.texts.chunks(100).zip(wanted.paths.chunks(100)) {
        let mut body = serde_json::Map::from_iter([("paths".to_string(), Value::from(paths.to_vec()))]);
        if let Some(v) = &wanted.as_of {
            body.insert("as_of".into(), v.clone().into());
        }
        let v = conn.v2_batch_get(&Value::Object(body))?;
        let results = v["results"].as_array().filter(|r| r.len() == texts.len());
        let results = results.ok_or_else(|| Error::Decode(format!("batchGet: {v} for {} paths", texts.len())))?;
        for (text, r) in texts.iter().zip(results) {
            match r["status"].as_u64() {
                Some(200) => {
                    let node = (wanted.read)(&r["node"]).map_err(|e| Error::Decode(e.0))?;
                    targets.insert(text.clone(), node);
                }
                s => {
                    let error = crate::dsl::api(s.unwrap_or(0) as u16, &r["error"]);
                    if wanted.required && !wanted.state_allowed {
                        return Err(error);
                    }
                    failed.insert(text.clone(), error);
                }
            }
        }
    }
    Ok(Found { targets, failed, one_state: wanted.one_state })
}

pub(super) fn included<T, R>(page: &Page<T>, found: Found<R>) -> Included<'_, T, R> {
    Included { page, targets: found.targets, failed: found.failed, one_state: found.one_state }
}

pub(super) fn include<'p, T, R>(conn: &crate::dsl::Conn, page: &'p Page<T>, include: &Include<T, R>) -> Result<Included<'p, T, R>> {
    Ok(included(page, fetch(conn, wanted(page, include)?)?))
}

/// Every item of a listing, a page at a time; a page that cannot be read is the last item, an error.
pub struct All<'a, T> {
    conn: &'a crate::dsl::Conn,
    query: Option<Query<T>>,
    items: std::vec::IntoIter<T>,
    one_state: bool,
}

impl<T> All<'_, T> {
    /// Whether everything read so far, and at the end everything read, came from one state.
    pub fn one_state(&self) -> bool {
        self.one_state
    }
}

impl<T> Iterator for All<'_, T> {
    type Item = Result<T>;

    fn next(&mut self) -> Option<Result<T>> {
        loop {
            if let Some(x) = self.items.next() {
                return Some(Ok(x));
            }
            let query = self.query.take()?;
            match read_page(self.conn, &query) {
                Ok(p) => {
                    self.one_state &= p.one_state;
                    self.query = p.cursor.map(|c| {
                        let mut q = p.query;
                        q.after = Some(c);
                        q
                    });
                    self.items = p.items.into_iter();
                }
                Err(e) => return Some(Err(e)),
            }
        }
    }
}

pub(super) fn all<'a, T, B, C>(conn: &'a crate::dsl::Conn, listing: &Listing<T, B, C>) -> All<'a, T> {
    All { conn, query: Some(listing.q.clone()), items: Vec::new().into_iter(), one_state: true }
}
