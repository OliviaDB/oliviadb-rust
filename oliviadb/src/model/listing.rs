// SPDX-License-Identifier: Apache-2.0
//! Entities of one type, page by page (`sdk-model.md` 8).

use super::db::{ChildSet, EntityDb, InRun, GET_ALL};
use super::*;
use crate::cursor::{self, Identity};
use crate::dsl::Path;
use crate::error::NOT_A_CURSOR;
use serde_json::{json, Value as Json};
use std::collections::{HashSet, VecDeque};

/// Whether all pages must come from one state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Snapshot {
    /// A profile without `as_of allowed` is read over the data as they change.
    #[default]
    Any,
    /// One state, or the server's refusal.
    Required,
}

/// One page of a listing.
pub struct Page<T> {
    /// Loaded entities returned on this page.
    pub items: Vec<Loaded<T>>,
    /// Where the listing goes on (`after`); none after the last page.
    pub cursor: Option<Cursor>,
    /// `true` when another page may follow (`cursor.is_some()`).
    pub has_more: bool,
    /// Whether everything this listing read up to and including this page came from one state.
    pub one_state: bool,
    /// Store version at which this page was read.
    pub version: Version,
}

#[derive(Debug, Clone)]
struct Range {
    name: String,
    key: String,
    /// `from` and `to` are of the index's last part: the values of the others are given.
    open_last: bool,
}

/// Each option returns the listing with it.
///
/// ```no_run
/// use oliviadb::model::{Entity, EntityDb, Snapshot};
///
/// # fn run<T: Entity>(db: &EntityDb) -> oliviadb::Result<()> {
/// let first = db.repository::<T>().list().limit(20).descending().snapshot(Snapshot::Any).page()?;
/// if let Some(cursor) = first.cursor {
///     let _next = db.repository::<T>().list().after(cursor).limit(20).page()?;
/// }
/// # Ok(()) }
/// ```
pub struct Listing<T> {
    db: EntityDb,
    parent: Option<String>,
    /// The run a `list(parent)` of a transaction depends for.
    run: Option<InRun>,
    /// An unguarded read of a run: it reads before the run writes.
    first: Option<InRun>,
    index: Option<Range>,
    from: Option<String>,
    to: Option<String>,
    after: Option<Cursor>,
    limit: Option<usize>,
    descending: bool,
    filter: Option<Json>,
    as_of: Option<String>,
    snapshot: Snapshot,
    of: std::marker::PhantomData<fn() -> T>,
}

impl<T> Clone for Listing<T> {
    fn clone(&self) -> Self {
        Listing {
            db: self.db.clone(),
            parent: self.parent.clone(),
            run: self.run.clone(),
            first: self.first.clone(),
            index: self.index.clone(),
            from: self.from.clone(),
            to: self.to.clone(),
            after: self.after.clone(),
            limit: self.limit,
            descending: self.descending,
            filter: self.filter.clone(),
            as_of: self.as_of.clone(),
            snapshot: self.snapshot,
            of: std::marker::PhantomData,
        }
    }
}

impl<T: Entity> Listing<T> {
    pub(crate) fn new(db: EntityDb, parent: Option<String>, run: Option<InRun>) -> Self {
        Listing {
            db,
            parent,
            run,
            first: None,
            index: None,
            from: None,
            to: None,
            after: None,
            limit: None,
            descending: false,
            filter: None,
            as_of: None,
            snapshot: Snapshot::Any,
            of: std::marker::PhantomData,
        }
    }

    pub(crate) fn reading_first(mut self, run: InRun) -> Self {
        self.first = Some(run);
        self
    }

    /// The cursor of this listing behind `next` of the state `state` (or "").
    fn cursor_at(&self, m: &Model, state: &str, next: &str) -> Cursor {
        self.with_identity(m, |identity| Cursor::new(cursor::write(identity, state, next)))
    }

    /// What a cursor is bound to: the parent, the node, the index and its values, the bounds, order, condition.
    fn with_identity<R>(&self, m: &Model, f: impl FnOnce(&Identity) -> R) -> R {
        let head = self.head(m);
        let filter = self.filter.as_ref().map(Json::to_string);
        f(&[
            Some(&head),
            self.index.as_ref().map(|i| i.name.as_str()),
            self.index.as_ref().map(|i| i.key.as_str()),
            self.from.as_deref(),
            self.to.as_deref(),
            Some(if self.descending { "desc" } else { "asc" }),
            filter.as_deref(),
        ])
    }

    fn bound(key: &impl KeyArgs) -> String {
        key.parts().iter().map(part_text).collect::<Vec<_>>().join(",")
    }
    /// Starts at this key, or these leading parts of it (inclusive): the lower end, in either order.
    pub fn from(mut self, key: impl KeyArgs) -> Self {
        self.from = Some(Self::bound(&key));
        self
    }
    /// Ends at this key, or these leading parts of it (inclusive).
    pub fn to(mut self, key: impl KeyArgs) -> Self {
        self.to = Some(Self::bound(&key));
        self
    }
    /// Goes on behind a page's `cursor`.
    pub fn after(mut self, cursor: Cursor) -> Self {
        self.after = Some(cursor);
        self
    }
    /// The most items of one page.
    pub fn limit(mut self, n: usize) -> Self {
        self.limit = Some(n);
        self
    }
    /// Reverse key order.
    pub fn descending(mut self) -> Self {
        self.descending = true;
        self
    }
    /// Only the entities the condition on fields holds for.
    pub fn where_(mut self, condition: Cond<T>) -> Self {
        self.filter = Some(match self.filter.take() {
            Some(w) => json!({"and": [w, condition.wire]}),
            None => condition.wire,
        });
        self
    }
    /// The state at a version or a moment (the profile must say `as_of allowed`).
    pub fn as_of(mut self, at: impl ToString) -> Self {
        self.as_of = Some(at.to_string());
        self
    }
    /// Controls snapshot consistency across pages ([`Snapshot::Required`] or [`Snapshot::Any`]).
    pub fn snapshot(mut self, snapshot: Snapshot) -> Self {
        self.snapshot = snapshot;
        self
    }

    fn head(&self, m: &Model) -> String {
        match &self.parent {
            Some(p) => format!("{p}/{}", m.name()),
            None => m.name().to_string(),
        }
    }

    async fn read_page(&self) -> Result<Page<T>> {
        let m = T::model();
        if self.run.is_some() && (self.as_of.is_some() || self.snapshot == Snapshot::Required) {
            return Err(Error::Config("a transaction's listing has no as_of and no snapshot".into()));
        }
        if self.descending && self.index.is_some() {
            return Err(Error::Config("a listing by an index has no descending order".into()));
        }
        if let Some(i) = &self.index {
            if !i.open_last && (self.from.is_some() || self.to.is_some()) {
                return Err(Error::Config("from and to are of an index's last part: give the values of all but that one".into()));
            }
        }
        for run in [&self.run, &self.first].into_iter().flatten() {
            run.may_read()?;
        }
        let mut after = String::new();
        let mut pinned = self.as_of.clone();
        let mut one_state = true;
        if let Some(c) = &self.after {
            let (version, position) = self.with_identity(&m, |identity| cursor::read(identity, c.text())).ok_or_else(|| Error::Config(NOT_A_CURSOR.into()))?;
            after = position;
            pinned = pinned.or((!version.is_empty()).then_some(version));
            if pinned.is_none() {
                if self.snapshot == Snapshot::Required {
                    return Err(Error::Config("the cursor carries no state: it is of a listing read without one".into()));
                }
                one_state = false;
            }
        }
        let mut q: Vec<(&'static str, String)> = vec![];
        if let Some(v) = &self.from {
            q.push(("from", v.clone()));
        }
        if let Some(v) = &self.to {
            q.push(("to", v.clone()));
        }
        if !after.is_empty() {
            q.push(("after", after.clone()));
        }
        if let Some(n) = self.limit {
            q.push(("limit", n.to_string()));
        }
        if self.descending {
            q.push(("order", "desc".into()));
        }
        if let Some(w) = &self.filter {
            q.push(("where", w.to_string()));
        }
        if let Some(k) = self.index.as_ref().map(|i| &i.key).filter(|k| !k.is_empty()) {
            q.push(("key", k.clone()));
        }
        if let Some(v) = &pinned {
            q.push(("as_of", v.clone()));
        }
        let mut fell_back = false;
        let answer = match self.fetch(&m, &q).await {
            Err(e) if pinned.is_some() && self.as_of.is_none() && self.snapshot != Snapshot::Required && e.refuses_as_of() => {
                // The profile does not allow as_of: the pages are read as the data are then.
                q.retain(|p| p.0 != "as_of");
                fell_back = true;
                one_state = false;
                self.fetch(&m, &q).await?
            }
            r => r?,
        };
        let shown = answer.1.clone();
        // The state the next page is read at: none after a fall back, or behind a cursor without one.
        let state = match &pinned {
            _ if fell_back => String::new(),
            Some(v) => v.clone(),
            None if self.after.is_some() => String::new(),
            None => shown.clone(),
        };
        let mut items = vec![];
        let run = self.run.as_ref().map(|r| &r.mark);
        let (rows, next, hits) = (answer.0, answer.2, answer.3);
        if self.index.is_some() {
            let (found, of_state) = self.hits(&m, hits, &state, &shown).await?;
            items = found;
            one_state &= of_state;
        } else {
            if let (Some(r), Some(p)) = (&self.run, &self.parent) {
                r.listed(p, &shown);
            }
            for mut node in rows {
                node["version"] = json!(shown);
                let path = self.db.path_under::<T>(self.parent.as_deref(), &node)?;
                items.push(self.db.build(&path, &node, run)?);
            }
        }
        let cursor = next.map(|n| self.cursor_at(&m, &state, &n));
        let version = Version::parse(&shown).map_err(|e| Error::Decode(format!("listing: version: {e}")))?;
        Ok(Page { items, has_more: cursor.is_some(), cursor, one_state, version })
    }

    /// (nodes, version, next, index hits).
    #[allow(clippy::type_complexity)]
    async fn fetch(&self, m: &Model, q: &[(&'static str, String)]) -> Result<(Vec<Json>, String, Option<String>, Vec<(String, String, Option<Json>)>)> {
        let conn = &self.db.core.conn;
        match &self.index {
            Some(i) => {
                let (hits, next, version) = conn.lookup_page(&i.name, q).await?;
                Ok((vec![], version.to_string(), next, hits))
            }
            None => {
                let head = self.head(m);
                super::db::sendable(&head)?;
                let mut answer = conn.read(&Path::from_text(&head), q, true).await?;
                let rows = answer["nodes"].as_array_mut().map(std::mem::take).unwrap_or_default();
                let version = match &answer["version"] {
                    Json::String(s) => s.clone(),
                    v => v.to_string(),
                };
                Ok((rows, version, answer["next"].as_str().map(String::from), vec![]))
            }
        }
    }

    /// The entities of an index's hits, and whether they are of the listing's state.
    async fn hits(&self, m: &Model, hits: Vec<(String, String, Option<Json>)>, state: &str, shown: &str) -> Result<(Vec<Loaded<T>>, bool)> {
        let run = self.run.as_ref().map(|r| &r.mark);
        let mut items = vec![];
        if !m.path.contains('/') {
            for (_, path, root) in hits {
                let mut root = root.ok_or_else(|| Error::Decode("lookup: a hit without its record".into()))?;
                root["version"] = json!(shown);
                items.push(self.db.build(&path, &root, run)?);
            }
            return Ok((items, true));
        }
        let paths: Vec<String> = hits.into_iter().map(|h| h.0).collect();
        let mut of_state = true;
        for chunk in paths.chunks(GET_ALL) {
            let as_of = (!state.is_empty()).then_some(state);
            let (nodes, version) = match self.db.batch(chunk, as_of).await {
                Err(e) if as_of.is_some() && self.as_of.is_none() && self.snapshot != Snapshot::Required && e.refuses_as_of() => {
                    of_state = false;
                    self.db.batch(chunk, None).await?
                }
                r => r?,
            };
            for (path, node) in chunk.iter().zip(nodes) {
                // A node that is not there was deleted since.
                if let Some(mut node) = node {
                    node["version"] = json!(version);
                    items.push(self.db.build(path, &node, run)?);
                }
            }
        }
        Ok((items, of_state))
    }

    /// One page.
    pub fn page(&self) -> Result<Page<T>> {
        self.db.core.conn.drive(self.read_page())
    }
    #[cfg(feature = "async")]
    /// Asynchronously fetches one [`Page`] of matching entities.
    pub async fn page_async(&self) -> Result<Page<T>> {
        self.db.core.conn.require_async()?;
        self.read_page().await
    }

    /// The entities, read page by page as they are iterated.
    pub fn iter(&self) -> Iter<T> {
        Iter { next: Some(self.clone()), ready: VecDeque::new(), skip: HashSet::new(), given: 0 }
    }
}

/// [`Listing::iter`] and [`Children::iter`].
pub struct Iter<T> {
    next: Option<Listing<T>>,
    ready: VecDeque<Result<Loaded<T>>>,
    skip: HashSet<String>,
    /// Items the fetch gave that are still to come: they are never skipped.
    given: usize,
}

impl<T: Entity> Iterator for Iter<T> {
    type Item = Result<Loaded<T>>;
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(item) = self.ready.pop_front() {
                if self.given > 0 {
                    self.given -= 1;
                    return Some(item);
                }
                match &item {
                    Ok(v) if self.skip.contains(&v.state.path) => continue,
                    _ => return Some(item),
                }
            }
            let listing = self.next.take()?;
            match listing.page() {
                Ok(page) => {
                    self.ready.extend(page.items.into_iter().map(Ok));
                    self.next = page.cursor.map(|c| listing.after(c));
                }
                Err(e) => return Some(Err(e)),
            }
        }
    }
}

impl<T: Entity> Children<T> {
    /// The children, in key order.
    pub fn iter(&self) -> Result<Iter<T>> {
        let set: &ChildSet =
            self.set.as_deref().ok_or_else(|| Error::NotLoaded(format!("these children of {} were not fetched: get_with(at, &[..])", T::model().name())))?;
        let mut ready = VecDeque::new();
        // A collection cut at its beginning is listed from there again, without what was given.
        let mut skip = HashSet::new();
        for n in &set.nodes {
            let mut n = n.clone();
            n["version"] = json!(set.version);
            let path = set.db.path_under::<T>(Some(&set.parent), &n)?;
            if set.rest.as_deref() == Some("") {
                skip.insert(path.clone());
            }
            ready.push_back(set.db.build(&path, &n, set.run.as_ref()));
        }
        let next = set.rest.as_ref().map(|rest| {
            let listing = Listing::<T>::new(set.db.clone(), Some(set.parent.clone()), None);
            if rest.is_empty() {
                listing
            } else {
                let cursor = listing.cursor_at(&T::model(), &set.version, rest);
                listing.after(cursor)
            }
        });
        Ok(Iter { next, ready, skip, given: set.nodes.len() })
    }
}

fn index(db: &EntityDb, m: &Model, names: &[&str]) -> Result<(String, bool)> {
    db.index_on(&m.path, names)
}

fn key_of(values: &[Json]) -> String {
    values.iter().map(part_text).collect::<Vec<_>>().join(",")
}

pub(crate) async fn find_by<T: Entity>(db: &EntityDb, names: &[&str], values: Vec<Json>, run: Option<InRun>) -> Result<Option<Loaded<T>>> {
    let (name, unique) = index(db, &T::model(), names)?;
    if !unique || values.len() != names.len() {
        return Err(Error::Config(format!("find_by is by a unique index and all its values, and {name} is not: use list_by")));
    }
    let mut listing = Listing::<T>::new(db.clone(), None, None);
    listing.index = Some(Range { name, key: key_of(&values), open_last: false });
    if let Some(run) = &run {
        run.may_read()?;
    }
    let found = listing.read_page().await?.items.into_iter().next();
    Ok(found.map(|mut v| {
        v.state.run = run.map(|r| r.mark);
        v
    }))
}

pub(crate) fn list_by<T: Entity>(db: &EntityDb, names: &[&str], values: Vec<Json>, run: Option<InRun>) -> Result<Listing<T>> {
    let (name, unique) = index(db, &T::model(), names)?;
    if unique {
        return Err(Error::Config(format!("{name} is unique: use find_by")));
    }
    let open_last = values.len() < names.len();
    let mut listing = Listing::<T>::new(db.clone(), None, None);
    listing.index = Some(Range { name, key: key_of(&values), open_last });
    listing.first = run;
    Ok(listing)
}
