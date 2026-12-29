// SPDX-License-Identifier: Apache-2.0
//! The typed [`Db`] for async code (feature `async`, OliviaDB/oliviadb#105, #104).
//!
//! The client under [`Db`] is blocking and thread-safe (one native connection carries many
//! requests at once), so an async application runs each request on tokio's blocking pool and
//! awaits it: [`AsyncDb::run`] takes a closure over the `&Db` that makes a request as the
//! blocking API does, and a listing or a change stream is a [`futures_core::Stream`]
//! ([`AsyncDb::list`], [`AsyncDb::changes`]).
//!
//! ```no_run
//! # use oliviadb::dsl::doc_fixture::*;
//! # async fn f(db: oliviadb::dsl::Db) -> oliviadb::Result<()> {
//! use oliviadb::aio::AsyncDb;
//! let db = AsyncDb::new(db);
//! let note = db.run(|db| db.get(NotePath).send()).await?;
//! let mut notes = db.list(Notes);
//! while let Some(n) = notes.next().await {
//!     let n = n?;
//!     # let _ = n;
//! }
//! # let _ = note; Ok(()) }
//! ```
//!
//! **[`AsyncDb::run`]** runs a blocking closure on the blocking pool (the way for the HTTP client
//! and the blocking native client); over [`AsyncDb::native`] dropping its future cancels the
//! request in flight on the server (CANCEL). Prefer the `*_async` methods there.
//!
//! **Typed requests without a thread** (OliviaDB/oliviadb#105). Over [`AsyncDb::native`] every
//! typed builder has an `async` twin of `send`: `get(..).send_async().await`,
//! `list(..).send_async()`, `insert`, `put`, `delete`, `lookup`, `search`, `get_many`,
//! `insert_many(..).send_async()` (chunks in flight at once, no thread per chunk),
//! [`crate::dsl::Update::send_async`], [`crate::dsl::Db::txn_async`] (the closure may read with
//! `t.get_async(..).await`) and [`crate::dsl::Watch::stream_async`]. They are one body with the
//! blocking `send`: the request is described and decoded by the same code, and only the executor
//! differs (the blocking one polls it on the calling thread, the async one is awaited), so the two
//! cannot differ in what they send. The socket work is on the runtime and **no thread of tokio's
//! blocking pool is held** (a test runs 1000 concurrent typed calls on two worker threads with the
//! blocking pool occupied). Dropping the future cancels the request on the server (CANCEL).
//! [`AsyncDb::db`] gives the typed [`Db`]: `adb.db().get(NotePath).send_async().await`.
//! Over [`AsyncDb::new`] (HTTP or the blocking native client) there is no async twin
//! (`send_async` is an [`Error::Config`]): the transport is blocking, so use [`AsyncDb::run`],
//! which holds one blocking-pool thread per request.
//!
//! **Retry safety is the client's, unchanged**: a read is sent again after a lost answer, a
//! write that was sent and got no answer is [`crate::Error::OutcomeUnknown`] and is never sent
//! again. **Dropping the future** of [`AsyncDb::run`] (a `tokio::time::timeout`, a `select!`
//! that chose another branch) abandons the wait, not the request: it still runs to its end on its
//! thread, so a write whose future was dropped may have been applied. Read before you write it
//! again; to bound a write use the client's own timeout, which cancels it on the server as far as
//! it can. A stream that is dropped stops after the item its thread is producing; a change stream
//! waiting for a record ends when the next record, or the end of the connection, wakes its thread.

#[allow(deprecated)] // implements deprecated AsyncDb over dsl::Db
use crate::dsl::{AnyModel, CanList, CanWatch, Cancel, Conn, Db};
use crate::{Error, Result};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::sync::mpsc;

struct CancelOnDrop(Arc<Cancel>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// `f` on tokio's blocking pool; dropping the future stops its requests ([`Cancel`]).
pub(crate) async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    let cancel = Arc::new(Cancel::default());
    // Dropped with this future: tells the thread's requests to stop.
    let _on_drop = CancelOnDrop(cancel.clone());
    tokio::task::spawn_blocking(move || {
        let _installed = Cancel::install(&cancel);
        f()
    })
    .await
    .unwrap_or_else(|e| Err(Error::Config(format!("the request's thread failed: {e}"))))
}

/// A [`Db`] for async code; cheap to clone (it shares the `Db`).
#[derive(Clone)]
#[deprecated(
    since = "0.7.1",
    note = "API 1 is deprecated (keeps working through 0.7): use your structs as the model (`oliviadb::model::EntityDb` with `AsyncNative`) or `oliviadb codegen --api 2` (`oliviadb::v2::AsyncDb`)"
)]
#[allow(deprecated)] // wraps deprecated dsl::Db
pub struct AsyncDb {
    db: Arc<Db>,
}

#[allow(deprecated)] // implements deprecated AsyncDb
impl AsyncDb {
    /// Wraps a synchronous [`Db`] so its operations run on Tokio's blocking pool (or directly over [`AsyncDb::native`]).
    pub fn new(db: Db) -> AsyncDb {
        AsyncDb { db: Arc::new(db) }
    }

    /// A typed database over a native connection on tokio ([`crate::native::AsyncNative`]):
    /// the transport work of every request is done on the runtime, and dropping the future of
    /// [`AsyncDb::run`] cancels the request in flight on the server (CANCEL) instead of leaving it
    /// to finish. Call it inside the runtime.
    pub fn native(n: crate::native::AsyncNative) -> AsyncDb {
        AsyncDb::new(Db::new(crate::dsl::AsyncConn::new(n)))
    }

    /// The typed [`Db`], whose builders have `send_async` over [`AsyncDb::native`]:
    /// `adb.db().get(NotePath).send_async().await`. (`AsyncDb` has `list` and `changes` of its own,
    /// which are streams, so it does not deref to `Db`.)
    pub fn db(&self) -> &Db {
        &self.db
    }

    /// The `Db` itself, for blocking code.
    pub fn blocking(&self) -> &Arc<Db> {
        &self.db
    }

    /// Runs `f` (a request made as the blocking API does) on the blocking pool and waits for its
    /// answer. Needs a tokio runtime. A panic in `f` is an [`Error::Config`], not a panic here.
    pub async fn run<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Db) -> Result<T> + Send + 'static,
    {
        let db = self.db.clone();
        blocking(move || f(&db)).await
    }

    /// Every node of a listing, page after page, as one snapshot ([`crate::dsl::List::iter`]
    /// as a stream; give `.limit(n)` etc. through [`AsyncDb::stream`] for options). Over
    /// [`AsyncDb::native`] it is a task on the runtime that reads the pages (no blocking-pool
    /// thread); dropping the stream cancels the request in flight.
    pub fn list<C>(&self, c: C) -> RowStream<C::Model>
    where
        C: CanList + Send + 'static,
        C::Model: Send + 'static,
    {
        if matches!(self.db.conn(), Conn::Async(_)) {
            let db = self.db.clone();
            let (tx, rx) = mpsc::channel(64);
            tokio::spawn(async move {
                let mut it = db.list(c).stream_async();
                loop {
                    let item = tokio::select! {
                        () = tx.closed() => break,
                        item = it.next() => item,
                    };
                    match item {
                        Some(r) => {
                            if tx.send(r).await.is_err() {
                                break;
                            }
                        }
                        None => break,
                    }
                }
            });
            return RowStream { rx };
        }
        self.stream(move |db, emit| {
            for r in db.list(c).iter() {
                if !emit(r) {
                    break;
                }
            }
        })
    }

    /// The listing as pages, for a backfill that must survive a crash (OliviaDB/oliviadb#118;
    /// [`crate::dsl::List::pages`] as a stream). Each item is one [`crate::dsl::Page`], read
    /// when the stream is polled (one page ahead at most); when its nodes have been processed,
    /// store `page.next`, and after a crash give the stored value as `resume` (`None` starts at
    /// the beginning). `limit` is the page size (`None`: the profile's limit). The stream ends
    /// after the page whose `next` is `None` and after the first error; the pages are not one
    /// snapshot (see [`crate::dsl::List::pages`]); a crash between processing a page and
    /// storing its `next` repeats that page, so make the work of a page idempotent.
    pub fn pages<C>(&self, c: C, limit: Option<u32>, resume: Option<&str>) -> RowStream<crate::dsl::Page<C::Model>>
    where
        C: CanList + Send + 'static,
        C::Model: Send + 'static,
    {
        let resume = resume.map(String::from);
        self.stream(move |db, emit| {
            let mut l = db.list(c);
            if let Some(n) = limit {
                l = l.limit(n);
            }
            if let Some(t) = &resume {
                l = l.resume(t);
            }
            for p in l.pages() {
                if !emit(p) {
                    break;
                }
            }
        })
    }

    /// The changes under a path as they come, on either protocol (see
    /// [`crate::dsl::Watch::stream`]); `from` is `start`, `now` or a position. Over
    /// [`AsyncDb::native`] it is a task on the runtime and dropping the stream cancels it on the
    /// server at once; otherwise a thread reads it and stops soon after the drop. The stream
    /// holds at most 64 changes for the program beside its credit or batch.
    pub fn changes<W>(&self, w: W, from: &str) -> RowStream<crate::dsl::Change<W::Change>>
    where
        W: CanWatch + Send + 'static,
        W::Change: AnyModel + Send + 'static,
    {
        let from = from.to_string();
        if matches!(self.db.conn(), Conn::Async(_)) {
            let db = self.db.clone();
            let (tx, rx) = mpsc::channel(64);
            tokio::spawn(async move {
                let mut s = match db.watch(w).from(&from).stream_async().await {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = tx.send(Err(e)).await;
                        return;
                    }
                };
                loop {
                    let item = tokio::select! {
                        () = tx.closed() => break,
                        item = s.next_async() => item,
                    };
                    match item {
                        Some(r) => {
                            if tx.send(r).await.is_err() {
                                break;
                            }
                        }
                        None => break,
                    }
                }
            });
            return RowStream { rx };
        }
        // A thread that reads the stream, and stops when the receiver is dropped, also while the
        // stream is silent: the stream is then closed on the server.
        let (tx, rx) = mpsc::channel(64);
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || match db.watch(w).from(&from).stream() {
            Ok(mut s) => {
                while let Some(r) = s.next_until(&|| tx.is_closed()) {
                    if tx.blocking_send(r).is_err() {
                        break;
                    }
                }
            }
            Err(e) => {
                let _ = tx.blocking_send(Err(e));
            }
        });
        RowStream { rx }
    }

    /// A stream of what `produce` emits on the blocking pool: it calls `emit` for each item and
    /// stops when `emit` returns `false` (the stream was dropped). Items are produced one page
    /// ahead at most (the channel holds 64).
    pub fn stream<T, F>(&self, produce: F) -> RowStream<T>
    where
        T: Send + 'static,
        F: FnOnce(&Db, &mut dyn FnMut(Result<T>) -> bool) + Send + 'static,
    {
        let (tx, rx) = mpsc::channel(64);
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || {
            produce(&db, &mut |r| tx.blocking_send(r).is_ok());
        });
        RowStream { rx }
    }
}

/// The items of a listing or a change stream; a [`futures_core::Stream`], and [`RowStream::next`]
/// for code that does not use the `futures` crate. After an error the stream ends.
pub struct RowStream<T> {
    rx: mpsc::Receiver<Result<T>>,
}

impl<T> RowStream<T> {
    /// The next item, `None` at the end.
    pub async fn next(&mut self) -> Option<Result<T>> {
        self.rx.recv().await
    }
}

impl<T> futures_core::Stream for RowStream<T> {
    type Item = Result<T>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<T>>> {
        self.rx.poll_recv(cx)
    }
}
