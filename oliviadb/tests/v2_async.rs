// SPDX-License-Identifier: Apache-2.0
//! `v2::AsyncDb` (spec sdk-dsl.md 7, OliviaDB/oliviadb#354): the names of `v2::db::Db`, awaited over HTTP and
//! over a native connection on tokio, and what a dropped future leaves behind.
#![cfg(all(feature = "async", feature = "http"))]

mod load_support;
mod model_support;

use load_support::*;
use model_support::ModelServer;
use oliviadb::dsl::{AnyModel, AsyncConn, Conn, Raw};
use oliviadb::v2::db::{node_path, watching, CanUpdate, Guards, NodeKey, Patch};
use oliviadb::v2::{AsyncDb, InsertOptions, Listing, WireError};
use oliviadb::{Client, Result, Transport};
use serde_json::{Map, Value};
use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

impl CanUpdate for Account {}

struct SetBalance(i64);
impl oliviadb::v2::db::Fields for SetBalance {
    fn to_fields(&self) -> std::result::Result<Map<String, Value>, WireError> {
        Balance(self.0).to_fields()
    }
}
impl Patch for SetBalance {
    type Key = Account;
}

fn balance(v: &Value) -> std::result::Result<i64, WireError> {
    let b = &v["fields"]["balance"];
    b.as_i64().or_else(|| b.as_str().and_then(|s| s.parse().ok())).ok_or_else(|| WireError("no balance".into()))
}

fn public_fns(source: &str, from: &str) -> Vec<String> {
    let body = &source[source.find(from).expect(from)..];
    let body = &body[..body.find("\n}\n").unwrap()];
    body.lines()
        .filter_map(|l| l.strip_prefix("    pub fn ").or_else(|| l.strip_prefix("    pub async fn ")))
        .map(|l| l.split(['(', '<']).next().unwrap().to_string())
        .collect()
}

#[test]
fn every_method_of_db_is_on_the_async_handle() {
    let mut blocking = public_fns(include_str!("../src/v2/db.rs"), "\nimpl Db {");
    blocking.extend(public_fns(include_str!("../src/v2/load.rs"), "\nimpl Db {"));
    let there = public_fns(include_str!("../src/v2/asynch.rs"), "\nimpl AsyncDb {");
    let missing: Vec<&String> = blocking.iter().filter(|n| !there.contains(n)).collect();
    assert!(missing.is_empty(), "{missing:?}");
}

const PATCHED: &str = "  insert Customer/{id}/Entry\n  update Customer/{id}/Account/{no}\n  watch Customer/{id}/**\n";

fn start(name: &str) -> Option<ModelServer> {
    let bin = model_support::server_bin()?;
    Some(ModelServer::start(&bin, name, &SCHEMA.replace("  insert Customer/{id}/Entry\n", PATCHED)))
}

/// Any change under the root: its path.
struct Seen;
impl AnyModel for Seen {
    fn from_any(_: &Raw) -> Result<Self> {
        Ok(Seen)
    }
}

/// A write made after `stream()` returned is on the stream, and `position` goes on from there.
async fn changes(db: &AsyncDb, root: &str) {
    let c = Customer(root.to_string());
    let watch = || watching::<Seen>(&[("Customer", Some(&c as &dyn NodeKey)), ("Account", None)]);
    let within = Duration::from_secs(20);
    let mut stream = db.changes(watch()).buffer(4).poll(Duration::from_millis(20)).stream().await.unwrap();
    for n in 0..6 {
        db.insert(&NewAccount(n), (&c, &Account(format!("w{n}")))).await.unwrap();
    }
    for n in 0..3 {
        let change = tokio::time::timeout(within, stream.next()).await.unwrap().unwrap().unwrap();
        assert!(change.path.ends_with(&format!("/w{n}")), "{}", change.path);
    }
    let at = stream.position().expect("a position").to_string();
    drop(stream);
    let mut stream = db.changes(watch()).from(&at).poll(Duration::from_millis(20)).stream().await.unwrap();
    let change = tokio::time::timeout(within, stream.next()).await.unwrap().unwrap().unwrap();
    assert!(change.path.ends_with("/w3"), "{}", change.path);
}

async fn scenario(db: AsyncDb, root: &str) {
    let c = Customer(root.to_string());
    let a = Account("a".into());
    db.insert(&NewCustomer, (&c,)).await.unwrap();
    db.insert(&NewAccount(1), (&c, &a)).await.unwrap();
    assert_eq!(db.get_versioned(balance, &[&c, &a]).await.unwrap().model, 1);

    // Another writer between the read and the commit of the first run: the closure runs again.
    let other = db.blocking().clone();
    let (cid, runs) = (root.to_string(), Arc::new(AtomicUsize::new(0)));
    let counted = runs.clone();
    db.run_txn(move |t| {
        let (c, a) = (Customer(cid.clone()), Account("a".into()));
        let v = t.read(balance, &[&c, &a])?;
        if counted.fetch_add(1, Ordering::SeqCst) == 0 {
            other.update(&SetBalance(10), (&c, &a), &Guards::default())?;
        }
        t.update(&SetBalance(v.model + 1), (&c, &a), &Guards::default())
    })
    .await
    .unwrap();
    assert_eq!((runs.load(Ordering::SeqCst), db.get(balance, &[&c, &a]).await.unwrap()), (2, 11));

    let rows: Vec<_> = (0..5).map(|n| (Account(format!("b{n}")), n)).collect();
    let rows: Vec<_> = rows.iter().map(|(a, n)| (NewAccount(*n), (&c, a))).collect();
    let options = InsertOptions { chunk: 2, concurrency: 2, idempotency_key: Some(format!("{root}-many")) };
    assert!(db.insert_many(&rows, &options).await.unwrap().all_inserted());
    assert!(db.txn_result(&format!("{root}-many.2")).await.unwrap().is_some());

    let accounts: Listing<i64, String, Infallible> = Listing::nodes(node_path(&[&c]).map(|p| format!("{p}/Account")), balance, false).limit(4);
    let page = db.list(&accounts).await.unwrap();
    assert_eq!(page.items.len(), 4);
    assert_eq!(db.next(&page).await.unwrap().unwrap().items.len(), 2);
    let mut all = db.all(&accounts);
    let mut seen = 0;
    while let Some(item) = all.next().await {
        item.unwrap();
        seen += 1;
    }
    assert_eq!(seen, 6);
    changes(&db, root).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn over_http() {
    let Some(server) = start("async-http") else { return };
    scenario(AsyncDb::new(server.client("k-rw")), "H1").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn over_native_on_tokio() {
    let Some(server) = start("async-native") else { return };
    let native = oliviadb::native::AsyncNative::connect_tcp(&server.native, "token", "k-rw").await.unwrap();
    scenario(AsyncDb::new(Conn::from(AsyncConn::new(native))), "N1").await;
}

/// The server does each transaction and the answer comes back only after `release`.
struct Held {
    server: Client,
    done: Mutex<Sender<()>>,
    release: Mutex<Receiver<()>>,
    sent: Arc<AtomicUsize>,
}
impl Transport for Held {
    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        let answer = self.server.send(method, path, body)?;
        if path == "/v1/txn" {
            self.sent.fetch_add(1, Ordering::SeqCst);
            self.done.lock().unwrap().send(()).unwrap();
            let _ = self.release.lock().unwrap().recv_timeout(Duration::from_secs(30));
        }
        Ok(answer)
    }
}

/// A handle whose transactions are held: what tells one is done, what releases it, and how many were sent.
fn held(server: &ModelServer) -> (AsyncDb, Receiver<()>, Sender<()>, Arc<AtomicUsize>) {
    let ((done, was_done), (release, released)) = (channel(), channel());
    let sent = Arc::new(AtomicUsize::new(0));
    let transport = Held { server: server.client("k-rw"), done: Mutex::new(done), release: Mutex::new(released), sent: sent.clone() };
    (AsyncDb::new(Conn::Http(Box::new(transport))), was_done, release, sent)
}

#[test]
fn a_dropped_future_sends_nothing_further_and_its_write_may_be_committed() {
    let Some(server) = start("async-cancel") else { return };
    let other = oliviadb::v2::db::Db::new(server.client("k-rw"));
    other.insert(&NewCustomer, (&Customer("X".into()),)).unwrap();
    for load in [false, true] {
        let (db, was_done, release, sent) = held(&server);
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        runtime.block_on(async {
            let task = tokio::spawn(async move {
                let c = Customer("X".into());
                if load {
                    let accounts: Vec<_> = (0..6).map(|n| Account(format!("l{n}"))).collect();
                    let rows: Vec<_> = accounts.iter().map(|a| (NewAccount(1), (&c, a))).collect();
                    let options = InsertOptions { chunk: 2, ..InsertOptions::default() };
                    db.insert_many(&rows, &options).await.map(drop)
                } else {
                    let mut t = oliviadb::v2::db::Txn::default();
                    t.idempotency_key("x1")?;
                    t.insert(&NewAccount(1), (&c, &Account("one".into())))?;
                    db.send(&t).await.map(drop)
                }
            });
            tokio::task::spawn_blocking(move || was_done.recv_timeout(Duration::from_secs(30)).unwrap()).await.unwrap();
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
            release.send(()).unwrap();
        });
        // The runtime's end waits for the blocking thread.
        drop(runtime);
        assert_eq!(sent.load(Ordering::SeqCst), 1, "load {load}");
    }
    assert!(other.txn_result("x1").unwrap().is_some(), "committed although cancelled: the key tells");
}
