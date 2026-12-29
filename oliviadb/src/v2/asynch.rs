// SPDX-License-Identifier: Apache-2.0
//! [`super::db::Db`] for tokio (feature `async`, spec `sdk-dsl.md` 7, OliviaDB/oliviadb#354).

use super::db::{
    node_path, AsOf, BatchAnswer, CanDelete, CanInsert, CanPut, CanUpdate, Db, Draft, Guards, Handle, KeyType, Near, NodeKey, Patch, Scored, Target, Tree, Txn,
    Versioned, Written,
};
use super::listing::totals;
use super::{Find, FindAnswer, FindHit, InsertOptions, InsertedMany, WireError};
use crate::aio::blocking;
use crate::dsl::{AnyModel, CanWatch, Change, Conn, Watch};
use crate::{Error, Result};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

/// How a generated read type is built from a node (`Account::from_wire`).
type Read<T> = fn(&Value) -> std::result::Result<T, WireError>;

/// [`Db`] for async code: the same method names and arguments, `async`, over an HTTP, a native or an
/// asyncio native connection. A request runs on tokio's blocking pool; over [`Conn::Async`] its bytes
/// travel on the runtime. The closures of [`AsyncDb::transaction`] and [`AsyncDb::run_txn`] are the
/// blocking ones (they read with [`Txn::read`]) and run on that pool too.
///
/// **Cancellation.** Dropping a future (a timeout, a `select!`) sends no further request: a load stops
/// after the transaction in flight and `run_txn` does not run again. A write already sent has an
/// **unknown outcome**: it may be committed. Under an idempotency key [`AsyncDb::txn_result`] says
/// whether it is, and the same call again cannot write it twice. Over [`Conn::Async`] the request in
/// flight is also cancelled on the server; over the others only the wait is abandoned.
#[derive(Clone)]
pub struct AsyncDb {
    db: Arc<Db>,
}

impl AsyncDb {
    /// Creates an async v2 database handle over connection `c`.
    pub fn new(c: impl Into<Conn>) -> AsyncDb {
        AsyncDb { db: Arc::new(Db::new(c)) }
    }

    /// The blocking handle over the same connection. Do not call it from a runtime worker.
    pub fn blocking(&self) -> &Arc<Db> {
        &self.db
    }

    async fn run<T: Send + 'static>(&self, f: impl FnOnce(&Db) -> Result<T> + Send + 'static) -> Result<T> {
        let db = self.db.clone();
        blocking(move || f(&db)).await
    }

    /// [`Db::get`].
    pub async fn get<T: Send + 'static>(&self, read: Read<T>, keys: &[&dyn NodeKey]) -> Result<T> {
        let path = node_path(keys)?;
        self.run(move |db| db.get_at(read, &path, None)).await
    }

    /// [`Db::get_versioned`].
    pub async fn get_versioned<T: Send + 'static>(&self, read: Read<T>, keys: &[&dyn NodeKey]) -> Result<Versioned<T>> {
        let path = node_path(keys)?;
        self.run(move |db| db.versioned_at(read, &path)).await
    }

    /// [`Db::get_as_of`].
    pub async fn get_as_of<T: Send + 'static>(&self, read: Read<T>, keys: &[&dyn NodeKey], as_of: impl Into<AsOf>) -> Result<T> {
        let (path, as_of) = (node_path(keys)?, as_of.into().text());
        self.run(move |db| db.get_at(read, &path, Some(as_of))).await
    }

    /// [`Db::get_tree`].
    pub async fn get_tree<T: Send + 'static>(&self, read: Read<T>, keys: &[&dyn NodeKey], each: Option<u32>) -> Result<Tree<T>> {
        let path = node_path(keys)?;
        self.run(move |db| db.tree_at(read, &path, each, None)).await
    }

    /// [`Db::get_tree_as_of`].
    pub async fn get_tree_as_of<T: Send + 'static>(&self, read: Read<T>, keys: &[&dyn NodeKey], each: Option<u32>, as_of: impl Into<AsOf>) -> Result<Tree<T>> {
        let (path, as_of) = (node_path(keys)?, as_of.into().text());
        self.run(move |db| db.tree_at(read, &path, each, Some(as_of))).await
    }

    /// [`Db::list`].
    pub async fn list<T: Send + 'static, B: 'static, C: 'static>(&self, listing: &super::Listing<T, B, C>) -> Result<super::Page<T>> {
        let listing = listing.clone();
        self.run(move |db| db.list(&listing)).await
    }

    /// [`Db::next`].
    pub async fn next<T: Send + 'static>(&self, page: &super::Page<T>) -> Result<Option<super::Page<T>>> {
        match super::listing::after(page) {
            None => Ok(None),
            Some(q) => self.run(move |db| super::listing::read(db.conn(), &q).map(Some)).await,
        }
    }

    /// [`Db::all`]: `while let Some(item) = all.next().await`.
    pub fn all<T: Send + 'static, B, C>(&self, listing: &super::Listing<T, B, C>) -> AsyncAll<T> {
        AsyncAll { db: self.clone(), query: Some(super::listing::query_of(listing)), items: Vec::new().into_iter(), one_state: true }
    }

    /// [`Db::include`].
    pub async fn include<'p, T, R: Send + 'static>(&self, page: &'p super::Page<T>, include: super::Include<T, R>) -> Result<super::Included<'p, T, R>> {
        let wanted = super::listing::wanted(page, &include)?;
        let found = self.run(move |db| super::listing::fetch(db.conn(), wanted)).await?;
        Ok(super::listing::included(page, found))
    }

    /// [`Db::count`].
    pub async fn count<T: Send + 'static, B: 'static, C: 'static>(&self, listing: &super::Listing<T, B, C>) -> Result<u64> {
        let listing = listing.clone();
        self.run(move |db| db.count(&listing)).await
    }

    /// [`Db::sum`].
    pub async fn sum<T: Send + 'static, B: 'static, C: 'static, V>(
        &self,
        listing: &super::Listing<T, B, C>,
        field: totals::SumField<T, V>,
    ) -> Result<Option<V::Sum>>
    where
        V: totals::Summable + 'static,
        V::Sum: Send + 'static,
    {
        let listing = listing.clone();
        self.run(move |db| db.sum(&listing, field)).await
    }

    /// [`Db::avg`].
    pub async fn avg<T: Send + 'static, B: 'static, C: 'static, V: totals::Summable + 'static>(
        &self,
        listing: &super::Listing<T, B, C>,
        field: totals::SumField<T, V>,
        scale: u32,
        rounding: super::Rounding,
    ) -> Result<Option<super::Decimal>> {
        let listing = listing.clone();
        self.run(move |db| db.avg(&listing, field, scale, rounding)).await
    }

    /// [`Db::min`].
    pub async fn min<T: Send + 'static, B: 'static, C: 'static, V, K>(
        &self,
        listing: &super::Listing<T, B, C>,
        field: totals::Field<T, V, K>,
    ) -> Result<Option<V>>
    where
        V: super::Wire + PartialOrd + Send + 'static,
        K: totals::Orderable + 'static,
    {
        let listing = listing.clone();
        self.run(move |db| db.min(&listing, field)).await
    }

    /// [`Db::max`].
    pub async fn max<T: Send + 'static, B: 'static, C: 'static, V, K>(
        &self,
        listing: &super::Listing<T, B, C>,
        field: totals::Field<T, V, K>,
    ) -> Result<Option<V>>
    where
        V: super::Wire + PartialOrd + Send + 'static,
        K: totals::Orderable + 'static,
    {
        let listing = listing.clone();
        self.run(move |db| db.max(&listing, field)).await
    }

    /// [`Db::group_by`].
    pub async fn group_by<T: Send + 'static, B: 'static, C: 'static>(
        &self,
        listing: &super::Listing<T, B, C>,
        keys: &[&dyn totals::Key<T>],
    ) -> Result<Vec<totals::Group<T>>> {
        let (listing, names) = (listing.clone(), totals::names(keys).iter().map(|n| n.to_string()).collect::<Vec<_>>());
        self.run(move |db| {
            totals::groups::<T, B, C, i128>(db.conn(), &listing, &borrowed(&names), None).map(|g| g.into_iter().map(totals::Group::without_sum).collect())
        })
        .await
    }

    /// [`Db::group_by_sum`].
    pub async fn group_by_sum<T: Send + 'static, B: 'static, C: 'static, V>(
        &self,
        listing: &super::Listing<T, B, C>,
        keys: &[&dyn totals::Key<T>],
        field: totals::SumField<T, V>,
    ) -> Result<Vec<totals::Group<T, V::Sum>>>
    where
        V: totals::Summable + 'static,
        V::Sum: Send + 'static,
    {
        let (listing, names) = (listing.clone(), totals::names(keys).iter().map(|n| n.to_string()).collect::<Vec<_>>());
        let field = totals::Key::name(&field).to_string();
        self.run(move |db| totals::groups(db.conn(), &listing, &borrowed(&names), Some(&field))).await
    }

    /// [`Db::send`].
    pub async fn send(&self, txn: &Txn<'_>) -> Result<Written> {
        let owned = txn.detached();
        txn.seal();
        self.run(move |db| db.send(&owned)).await
    }

    /// [`Db::outcome`].
    pub async fn outcome(&self, txn_id: &str) -> Result<Value> {
        let id = txn_id.to_string();
        self.run(move |db| db.outcome(&id)).await
    }

    /// [`Db::txn_result`].
    pub async fn txn_result(&self, key: &str) -> Result<Option<Written>> {
        let key = key.to_string();
        self.run(move |db| db.txn_result(&key)).await
    }

    /// [`Db::transaction`].
    pub async fn transaction<F>(&self, build: F) -> Result<Written>
    where
        F: FnOnce(&mut Txn) -> Result<()> + Send + 'static,
    {
        self.run(move |db| db.transaction(build)).await
    }

    /// [`Db::run_txn`]. **`f` may run more than once.**
    pub async fn run_txn<F>(&self, f: F) -> Result<Written>
    where
        F: FnMut(&mut Txn) -> Result<()> + Send + 'static,
    {
        self.run(move |db| db.run_txn(f)).await
    }

    /// [`Db::run_txn_with`].
    pub async fn run_txn_with<F>(&self, retries: usize, f: F) -> Result<Written>
    where
        F: FnMut(&mut Txn) -> Result<()> + Send + 'static,
    {
        self.run(move |db| db.run_txn_with(retries, f)).await
    }

    async fn one<T: Send + 'static>(&self, t: Txn<'static>, h: Result<Handle<T>>) -> Result<(Written, T)> {
        let h = h?;
        let w = self.send(&t).await?;
        let v = w.get(&h)?;
        Ok((w, v))
    }

    /// [`Db::update_returning`].
    pub async fn update_returning<P: Patch, K: Target<Key = P::Key>, T: Send + 'static>(
        &self,
        patch: &P,
        at: K,
        g: &Guards,
        read: Read<T>,
    ) -> Result<(Written, T)>
    where
        K::Key: CanUpdate,
    {
        let mut t = Txn::default();
        let h = t.update_returning(patch, at, g, read);
        self.one(t, h).await
    }

    /// [`Db::insert_returning`].
    pub async fn insert_returning<D: Draft, K: Target<Key = D::Key>, T: Send + 'static>(&self, draft: &D, at: K, read: Read<T>) -> Result<(Written, T)>
    where
        K::Key: CanInsert,
    {
        let mut t = Txn::default();
        let h = t.insert_returning(draft, at, read);
        self.one(t, h).await
    }

    /// [`Db::insert_auto`].
    pub async fn insert_auto<D: Draft>(&self, draft: &D, ty: &KeyType<D::Key>, parents: &[&dyn NodeKey]) -> Result<Written>
    where
        D::Key: CanInsert,
    {
        let mut t = Txn::default();
        t.insert_auto(draft, ty, parents)?;
        self.send(&t).await
    }

    /// [`Db::insert_auto_returning`].
    pub async fn insert_auto_returning<D: Draft, T: Send + 'static>(
        &self,
        draft: &D,
        ty: &KeyType<D::Key>,
        parents: &[&dyn NodeKey],
        read: Read<T>,
    ) -> Result<(Written, T)>
    where
        D::Key: CanInsert,
    {
        let mut t = Txn::default();
        let h = t.insert_auto_returning(draft, ty, parents, read);
        self.one(t, h).await
    }

    /// [`Db::put`].
    pub async fn put<D: Draft, T: Target<Key = D::Key>>(&self, draft: &D, at: T, g: &Guards) -> Result<Written>
    where
        T::Key: CanPut,
    {
        let mut t = Txn::default();
        t.put(draft, at, g)?;
        self.send(&t).await
    }

    /// [`Db::put_returning`].
    pub async fn put_returning<D: Draft, K: Target<Key = D::Key>, T: Send + 'static>(&self, draft: &D, at: K, g: &Guards, read: Read<T>) -> Result<(Written, T)>
    where
        K::Key: CanPut,
    {
        let mut t = Txn::default();
        let h = t.put_returning(draft, at, g, read);
        self.one(t, h).await
    }

    /// [`Db::insert`].
    pub async fn insert<D: Draft, T: Target<Key = D::Key>>(&self, draft: &D, at: T) -> Result<Written>
    where
        T::Key: CanInsert,
    {
        let mut t = Txn::default();
        t.insert(draft, at)?;
        self.send(&t).await
    }

    /// [`Db::update`].
    pub async fn update<P: Patch, T: Target<Key = P::Key>>(&self, patch: &P, at: T, g: &Guards) -> Result<Written>
    where
        T::Key: CanUpdate,
    {
        let mut t = Txn::default();
        t.update(patch, at, g)?;
        self.send(&t).await
    }

    /// [`Db::delete`].
    pub async fn delete<T: Target>(&self, at: T, g: &Guards) -> Result<Written>
    where
        T::Key: CanDelete,
    {
        let mut t = Txn::default();
        t.delete(at, g)?;
        self.send(&t).await
    }

    /// [`Db::get_many`].
    pub async fn get_many<T: Send + 'static>(&self, read: Read<T>, nodes: &[&[&dyn NodeKey]]) -> Result<BatchAnswer<T>> {
        let paths = nodes.iter().map(|k| node_path(k)).collect::<Result<Vec<_>>>()?;
        self.run(move |db| db.many_at(read, paths)).await
    }

    /// [`Db::lookup`].
    pub async fn lookup<T: Send + 'static>(&self, read: Read<T>, index: &str, key: &[&str]) -> Result<Vec<FindHit<T>>> {
        let (index, key): (String, Vec<String>) = (index.into(), key.iter().map(|k| k.to_string()).collect());
        self.run(move |db| db.lookup(read, &index, &borrowed(&key))).await
    }

    /// [`Db::search`].
    pub async fn search<T: Send + 'static>(
        &self,
        read: Read<T>,
        aggregate: &str,
        query: &str,
        limit: Option<u32>,
        budget: Option<u32>,
    ) -> Result<Vec<Scored<T>>> {
        let (aggregate, query) = (aggregate.to_string(), query.to_string());
        self.run(move |db| db.search(read, &aggregate, &query, limit, budget)).await
    }

    /// [`Db::vector_search`].
    pub async fn vector_search<'a, T: Send + 'static>(
        &self,
        read: Read<T>,
        index: &str,
        near: impl Into<Near<'a>>,
        limit: Option<u32>,
    ) -> Result<Vec<Scored<T>>> {
        let index = index.to_string();
        match near.into() {
            Near::Text(t) => {
                let t = t.to_string();
                self.run(move |db| db.vector_search(read, &index, Near::Text(&t), limit)).await
            }
            Near::Vector(v) => {
                let v = v.to_vec();
                self.run(move |db| db.vector_search(read, &index, Near::Vector(&v), limit)).await
            }
        }
    }

    /// [`Db::find`].
    pub async fn find<T: Send + 'static>(&self, f: &Find<T>, limit: Option<u32>, after: Option<&str>) -> Result<FindAnswer<T>>
    where
        Find<T>: Clone,
    {
        let (f, after) = (f.clone(), after.map(str::to_string));
        self.run(move |db| db.find(&f, limit, after.as_deref())).await
    }

    /// [`Db::insert_many`].
    pub async fn insert_many<D: Draft, T: Target<Key = D::Key> + Clone>(&self, rows: &[(D, T)], options: &InsertOptions) -> Result<InsertedMany>
    where
        T::Key: CanInsert,
    {
        let mut t = Txn::default();
        for (draft, at) in rows {
            t.insert(draft, at.clone())?;
        }
        let options = options.clone();
        self.run(move |db| db.load(t, &options)).await
    }

    /// [`Db::insert_many_auto`].
    pub async fn insert_many_auto<D: Draft>(
        &self,
        drafts: &[D],
        ty: &KeyType<D::Key>,
        parents: &[&dyn NodeKey],
        options: &InsertOptions,
    ) -> Result<InsertedMany>
    where
        D::Key: CanInsert,
    {
        let mut t = Txn::default();
        for draft in drafts {
            t.insert_auto(draft, ty, parents)?;
        }
        let options = options.clone();
        self.run(move |db| db.load(t, &options)).await
    }

    /// [`Db::changes`]: `adb.changes(w).from(position).stream().await`.
    pub fn changes<W>(&self, watch: W) -> AsyncWatch<W>
    where
        W: CanWatch + Send + 'static,
        W::Change: AnyModel + Send + 'static,
    {
        AsyncWatch { db: self.db.clone(), watch, from: "now".into(), buffer: None, poll: None }
    }
}

fn borrowed(v: &[String]) -> Vec<&str> {
    v.iter().map(String::as_str).collect()
}

/// [`AsyncDb::all`]: every item of a listing, a page at a time.
pub struct AsyncAll<T> {
    db: AsyncDb,
    query: Option<super::listing::Query<T>>,
    items: std::vec::IntoIter<T>,
    one_state: bool,
}

impl<T: Send + 'static> AsyncAll<T> {
    /// The next item, `None` at the end; a page that cannot be read is the last item, an error.
    pub async fn next(&mut self) -> Option<Result<T>> {
        loop {
            if let Some(x) = self.items.next() {
                return Some(Ok(x));
            }
            // Kept until the page has come: a dropped `next` loses nothing.
            let query = self.query.clone()?;
            let page = self.db.run(move |db| super::listing::read(db.conn(), &query)).await;
            match page {
                Ok(p) => {
                    self.one_state &= p.one_state;
                    self.query = super::listing::after(&p);
                    self.items = p.items.into_iter();
                }
                Err(e) => {
                    self.query = None;
                    return Some(Err(e));
                }
            }
        }
    }

    /// Whether everything read so far came from one state.
    pub fn one_state(&self) -> bool {
        self.one_state
    }
}

/// A watch of [`AsyncDb::changes`], not yet opened.
pub struct AsyncWatch<W> {
    db: Arc<Db>,
    watch: W,
    from: String,
    buffer: Option<usize>,
    poll: Option<Duration>,
}

impl<W> AsyncWatch<W>
where
    W: CanWatch + Send + 'static,
    W::Change: AnyModel + Send + 'static,
{
    /// Resumes the change stream from server position `position`.
    pub fn from(mut self, position: &str) -> Self {
        self.from = position.to_string();
        self
    }
    /// As [`crate::dsl::Watch::buffer`].
    pub fn buffer(mut self, n: usize) -> Self {
        self.buffer = Some(n);
        self
    }
    /// As [`crate::dsl::Watch::poll`].
    pub fn poll(mut self, every: Duration) -> Self {
        self.poll = Some(every);
        self
    }

    /// Open the stream: it returns when the server has fixed the start, so a write made after it is
    /// on the stream. Dropping the stream ends it on the server.
    pub async fn stream(self) -> Result<AsyncChangeStream<W::Change>> {
        let AsyncWatch { db, watch, from, buffer, poll } = self;
        let (tx, rx) = mpsc::channel(1);
        let (opened, open) = oneshot::channel();
        let how = Opening { from, buffer, poll };
        if matches!(db.conn(), Conn::Async(_)) {
            tokio::spawn(async move {
                let mut s = match how.apply(db.changes(watch)).stream_async().await {
                    Ok(s) => s,
                    Err(e) => return drop(opened.send(Err(e))),
                };
                if opened.send(Ok(s.start_position().map(String::from))).is_err() {
                    return;
                }
                loop {
                    let item = tokio::select! {
                        () = tx.closed() => break,
                        item = s.next_async() => item,
                    };
                    let Some(item) = item else { break };
                    if tx.send((item, s.position().map(String::from))).await.is_err() {
                        break;
                    }
                }
            });
        } else {
            tokio::task::spawn_blocking(move || {
                let mut s = match how.apply(db.changes(watch)).stream() {
                    Ok(s) => s,
                    Err(e) => return drop(opened.send(Err(e))),
                };
                if opened.send(Ok(s.start_position().map(String::from))).is_err() {
                    return;
                }
                while let Some(item) = s.next_until(&|| tx.is_closed()) {
                    if tx.blocking_send((item, s.position().map(String::from))).is_err() {
                        break;
                    }
                }
            });
        }
        let start = open.await.map_err(|_| Error::Config("the change stream's task ended before it opened".into()))??;
        Ok(AsyncChangeStream { rx, at: start.clone(), start })
    }
}

/// The options of a watch.
struct Opening {
    from: String,
    buffer: Option<usize>,
    poll: Option<Duration>,
}

impl Opening {
    fn apply<'a, C: AnyModel>(&self, mut w: Watch<'a, C>) -> Watch<'a, C> {
        w = w.from(&self.from);
        if let Some(n) = self.buffer {
            w = w.buffer(n);
        }
        if let Some(p) = self.poll {
            w = w.poll(p);
        }
        w
    }
}

/// The record and the position after it.
type Taken<C> = (Result<Change<C>>, Option<String>);

/// The change stream of [`AsyncWatch::stream`]; also a [`futures_core::Stream`].
pub struct AsyncChangeStream<C> {
    rx: mpsc::Receiver<Taken<C>>,
    start: Option<String>,
    at: Option<String>,
}

impl<C> AsyncChangeStream<C> {
    /// Awaits the next change record on the stream, or `None` when closed cleanly.
    pub async fn next(&mut self) -> Option<Result<Change<C>>> {
        std::future::poll_fn(|cx| self.poll_record(cx)).await
    }

    fn poll_record(&mut self, cx: &mut std::task::Context<'_>) -> std::task::Poll<Option<Result<Change<C>>>> {
        self.rx.poll_recv(cx).map(|got| {
            got.map(|(item, at)| {
                self.at = at;
                item
            })
        })
    }

    /// The position after the last record taken: where [`AsyncWatch::from`] goes on.
    pub fn position(&self) -> Option<&str> {
        self.at.as_deref()
    }

    /// Where the stream starts.
    pub fn start_position(&self) -> Option<&str> {
        self.start.as_deref()
    }
}

impl<C> futures_core::Stream for AsyncChangeStream<C> {
    type Item = Result<Change<C>>;
    fn poll_next(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Option<Self::Item>> {
        self.poll_record(cx)
    }
}
