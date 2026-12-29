// SPDX-License-Identifier: Apache-2.0
//! What the types promise about threads (rustdoc of `Client`, `native::Native`, `dsl::Db`):
//! the types meant to be shared are `Send + Sync`, and one instance serves many threads at
//! once. Against a live server (tools/test-server.sh; skipped without OLIVIADB_SERVER_URL, a
//! failure then under OLIVIADB_REQUIRE_SERVER=1), with the schema tests/fixtures/sdk.olv:
//! threads on one client run transactions and reads at the same time, each on records of its
//! own, and every answer is the one for that thread's request (the label it wrote, the book
//! of its transaction): no errors, no crossed answers.

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::dsl::{Db, Path};
use oliviadb::native::{Native, TlsOptions};
use oliviadb::{AggPath, Client, TxnOp};
use serde_json::json;

const THREADS: usize = 8;
const ROUNDS: usize = 25;

fn shared<T: Send + Sync + Clone>() {}
fn sendable<T: Send>() {}

#[test]
fn the_shared_types_are_send_and_sync() {
    shared::<Client>();
    shared::<Native>();
    sendable::<Db>();
    fn sync<T: Sync>() {}
    sync::<Db>();
    // A change stream is read by one thread at a time; it can move to another thread.
    sendable::<oliviadb::native::Changes>();
    sendable::<oliviadb::EventStream>();
}

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

fn live() -> Option<(Client, Native)> {
    let (Some(url), Some(addr)) = (env("OLIVIADB_SERVER_URL"), env("OLIVIADB_NATIVE_ADDR")) else {
        assert!(env("OLIVIADB_REQUIRE_SERVER").as_deref() != Some("1"), "OLIVIADB_REQUIRE_SERVER=1 but no server");
        eprintln!("OLIVIADB_SERVER_URL / OLIVIADB_NATIVE_ADDR not set: the concurrency tests are NOT run");
        return None;
    };
    let key = env("OLIVIADB_API_KEY").unwrap();
    let mut b = Client::builder([url]).api_key(&key);
    if let Some(ca) = env("OLIVIADB_CA_FILE") {
        b = b.ca_file(ca).unwrap();
    }
    let n = if env("OLIVIADB_NATIVE_TLS").as_deref() == Some("1") {
        Native::connect_tls(&addr, &TlsOptions { ca_file: env("OLIVIADB_CA_FILE").map(Into::into), server_name: None }, "token", &key)
    } else {
        Native::connect_tcp(&addr, "token", &key)
    };
    Some((b.build().unwrap(), n.unwrap()))
}

/// A shelf key of at most 16 characters, unique to this run, thread and round.
fn key(run: &str, t: usize, r: usize, tag: char) -> String {
    format!("{run}{tag}{t:x}{r:02}")
}

fn run_tag() -> String {
    let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    format!("{:08x}", (ns as u64 ^ std::process::id() as u64) & 0xffff_ffff)
}

#[test]
fn one_native_connection_serves_many_threads() {
    let Some((_, n)) = live() else { return };
    let run = run_tag();
    let db = std::sync::Arc::new(Db::new(n.clone()));
    std::thread::scope(|s| {
        for t in 0..THREADS {
            let (n, db, run) = (n.clone(), db.clone(), run.clone());
            s.spawn(move || {
                for r in 0..ROUNDS {
                    let id = key(&run, t, r, 'n');
                    let label = format!("t{t} r{r}");
                    let isbn = format!("{id}b");
                    // One transaction: the shelf and a book in it.
                    let (st, _) = n
                        .txn(&json!({"ops": [
                            {"op": "insert", "path": format!("Shelf/{id}"), "fields": {"label": label, "count": r}},
                            {"op": "insert", "path": format!("Shelf/{id}/Book/{isbn}"), "fields": {"title": label, "price": "1.00"}},
                        ]}))
                        .unwrap();
                    assert_eq!(st, 200);
                    // Reads: the rows of the tree, and the typed Db over the same connection.
                    let rows = n.get(&format!("Shelf/{id}"), &[("tree", "true")]).unwrap().to_json(false).unwrap();
                    assert_eq!(rows["fields"]["label"], label, "{rows}");
                    assert_eq!(rows["children"]["Book"][0]["fields"]["title"], label, "{rows}");
                    let node = db.get_untyped(Path::root("Shelf").key([&id])).send().unwrap();
                    assert_eq!((node.fields["label"].as_str(), node.fields["count"].as_i64()), (Some(label.as_str()), Some(r as i64)));
                    // A lookup through the unique index finds this thread's shelf.
                    let l = n.lookup("book_by_isbn", &[("key", &isbn)]).unwrap();
                    let root = l.nodes().next().unwrap().unwrap();
                    assert_eq!(root.segment().unwrap(), id);
                }
            });
        }
    });
}

#[test]
fn one_http_client_serves_many_threads() {
    let Some((c, _)) = live() else { return };
    let run = run_tag();
    std::thread::scope(|s| {
        for t in 0..THREADS {
            let (c, run) = (c.clone(), run.clone());
            s.spawn(move || {
                for r in 0..ROUNDS {
                    let id = key(&run, t, r, 'h');
                    let label = format!("t{t} r{r}");
                    let shelf = AggPath::new("Shelf").key([&id]);
                    c.txn(&[
                        TxnOp::Insert { path: shelf.clone(), fields: json!({"label": label, "count": r}), position: None },
                        TxnOp::Insert { path: shelf.clone().child("Log"), fields: json!({"note": label}), position: None },
                    ])
                    .unwrap();
                    let node = c.agg_get(&shelf, None).unwrap();
                    assert_eq!((node.fields["label"].as_str(), node.fields["count"].as_i64()), (Some(label.as_str()), Some(r as i64)));
                    let tree = c.agg_tree(&shelf, None).unwrap();
                    assert_eq!(tree["children"]["Log"][0]["fields"]["note"], label, "{tree}");
                }
            });
        }
    });
}
