// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#105: typed requests as futures, 1000 of them at once, on a runtime with two
//! worker threads whose blocking pool is dead (its only thread is held for the whole run; a
//! request that needed the pool would never finish and the test would time out). Run against the
//! live server of tools/test-server.sh over the native protocol (TLS) with the `sdk` profile's
//! generated client. Expected values follow from what each task writes.

#![allow(deprecated)] // tests API 1 generated client with AsyncDb

use oliviadb::aio::AsyncDb;
use oliviadb::native::{AsyncNative, TlsOptions};
use sdk_sdk::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

fn main() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).max_blocking_threads(1).enable_all().build().unwrap();
    rt.block_on(async {
        let addr = std::env::var("OLIVIADB_NATIVE_ADDR").unwrap();
        let key = std::env::var("OLIVIADB_KEY").unwrap();
        let tag = std::env::var("OLIVIADB_TAG").unwrap();
        let ca = std::env::var("OLIVIADB_CA_FILE").unwrap_or_default();
        let conn = if std::env::var("OLIVIADB_NATIVE_TLS").as_deref() == Ok("1") {
            let tls = TlsOptions { ca_file: (!ca.is_empty()).then(|| ca.into()), server_name: None };
            AsyncNative::connect_tls(&addr, &tls, "token", &key).await.unwrap()
        } else {
            AsyncNative::connect_tcp(&addr, "token", &key).await.unwrap()
        };
        let adb = AsyncDb::native(conn);
        let db = adb.blocking().clone();

        // The runtime's one blocking-pool thread is taken for the rest of the run.
        let (hold_tx, hold_rx) = std::sync::mpsc::channel::<()>();
        let (up_tx, up_rx) = std::sync::mpsc::channel::<()>();
        let pool = tokio::task::spawn_blocking(move || {
            up_tx.send(()).unwrap();
            let _ = hold_rx.recv();
        });
        up_rx.recv().unwrap();

        let done = Arc::new(AtomicUsize::new(0));
        let mut tasks = vec![];
        for i in 0..1000usize {
            let (db, tag, done) = (db.clone(), tag.clone(), done.clone());
            tasks.push(tokio::spawn(async move {
                let id = format!("{tag}a{i:03}");
                let dec = |s: &str| -> Decimal { s.parse().unwrap() };
                let w = db.insert(Shelf::all(), NewShelf { id: id.clone(), label: format!("n{i}"), count: 1 }).send_async().await.unwrap();
                assert!(w.version.0 > 0);
                db.insert(Shelf::key(&id).books(), NewBook { isbn: format!("{i:013}"), title: "T".into(), price: dec("1.5") }).send_async().await.unwrap();
                db.update(Shelf::key(&id), ShelfPatch::new().set_count(2)).send_async().await.unwrap();
                let (s, _v) = db.get(Shelf::key(&id)).tree().send_versioned_async().await.unwrap();
                assert_eq!((s.label.as_str(), s.count, s.books.len()), (format!("n{i}").as_str(), 2, 1));
                let missing = db.get(Shelf::key(format!("{id}x"))).send_async().await.unwrap_err();
                assert_eq!(missing.status(), Some(404));
                // put (txn) and a transaction with a read, as futures.
                let w = db.put(Shelf::all(), NewShelf { id: id.clone(), label: "P".into(), count: 3 }).send_async().await.unwrap();
                assert_eq!(w.op(), Some("update"));
                let w = db
                    .txn_async(|t| {
                        let id = id.clone();
                        Box::pin(async move {
                            let (s, v) = t.get_async(Shelf::key(&id)).await?;
                            assert_eq!(s.count, 3);
                            t.unchanged_since(&Shelf::key(&id), v)?;
                            t.update(Shelf::key(&id), ShelfPatch::new().set_count(4))?;
                            Ok(())
                        })
                    })
                    .await
                    .unwrap();
                assert!(w.version.0 > 0);
                assert_eq!(db.get(Shelf::key(&id)).send_async().await.unwrap().count, 4);
                done.fetch_add(1, Ordering::SeqCst);
            }));
        }
        let all = async {
            for t in tasks {
                t.await.unwrap();
            }
        };
        tokio::time::timeout(Duration::from_secs(120), all).await.expect("1000 typed async calls finished without the blocking pool");
        assert_eq!(done.load(Ordering::SeqCst), 1000);

        // A listing and a multi-shelf read as futures too; the stream is a task on the runtime.
        let page = db.list(Shelf::all()).limit(50).send_async().await.unwrap();
        assert!(!page.nodes.is_empty() && page.cursor().is_some());
        let mut n = 0;
        let mut it = db.list(Shelf::all()).limit(100).stream_async();
        while let Some(r) = it.next_async().await {
            r.unwrap();
            n += 1;
        }
        assert!(n >= 1000, "the listing has every shelf: {n}");
        // OliviaDB/oliviadb#114: sum, min and max as futures, over every shelf of the server (pages of
        // 100 nodes at one version); the expected values come from the nodes of a plain listing.
        let (mut total, mut least, mut most, mut seen) = (0i128, i32::MAX, i32::MIN, 0);
        let mut after: Option<oliviadb::dsl::Cursor> = None;
        loop {
            let mut l = db.list(Shelf::all()).limit(100);
            if let Some(a) = &after {
                l = l.after(a);
            }
            let p = l.send_async().await.unwrap();
            for s in &p.nodes {
                total += i128::from(s.count);
                (least, most, seen) = (least.min(s.count), most.max(s.count), seen + 1);
            }
            match p.cursor() {
                Some(c) => after = Some(c),
                None => break,
            }
        }
        assert!(seen >= 1000, "{seen}");
        let shelves = || db.list(Shelf::all()).limit(100);
        assert_eq!(shelves().sum_async(ShelfFields::count()).await.unwrap(), Some(total));
        assert_eq!(shelves().min_async(ShelfFields::count()).await.unwrap(), Some(least));
        assert_eq!(shelves().max_async(ShelfFields::count()).await.unwrap(), Some(most));
        // Nothing matches: none, not zero.
        assert_eq!(db.list(Shelf::key(format!("{tag}a000")).books()).limit(100).where_(BookWhere::default().price_cmp(Cmp::Ge, "9999".parse::<Decimal>().unwrap())).sum_async(BookFields::price()).await.unwrap(), None);
        let many = db.get_many([Shelf::key(format!("{tag}a000")), Shelf::key("no-such")]).send_async().await.unwrap();
        assert_eq!((many.items.len(), many.items[1].node.as_ref().unwrap_err().status()), (2, Some(404)));
        // insert_many: chunks in flight at once.
        let items: Vec<_> = (0..40).map(|i| NewShelf { id: format!("{tag}m{i:03}"), label: "m".into(), count: 1 }).collect();
        let out = db.insert_many(Shelf::all(), items).chunk(4).concurrency(5).send_async().await.unwrap();
        assert!(out.all_inserted(), "{out:?}");

        // The pool was never used: its thread is still the one we hold.
        assert!(!pool.is_finished());
        hold_tx.send(()).unwrap();
        pool.await.unwrap();
    });
    println!("async_load: ok");
}
