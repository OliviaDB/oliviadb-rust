// SPDX-License-Identifier: Apache-2.0
//! The model on an embedded database. Needs the library: OLIVIADB_EMBEDDED_LIB names it (check.sh
//! builds it from the core). Without it the tests say so and pass, unless OLIVIADB_REQUIRE_EMBEDDED=1.

#![cfg(all(feature = "embedded", feature = "derive"))]

use oliviadb::embedded::{Durability, Embedded, Mode};
use oliviadb::model::{Children, EntityDb, TxnOptions};
use oliviadb::schema::{Profile, Schema};
use oliviadb::{Error, ErrorKind};

#[derive(oliviadb::Node, Debug)]
#[olv(aggregate, model)]
struct Buyer {
    #[olv(key, ty = "string(8)")]
    id: String,
    #[olv(field)]
    bought: i32,
    #[olv(children)]
    lines: Children<Line>,
}

#[derive(oliviadb::Node, Debug)]
#[olv(child, parent = Buyer, unique, model)]
struct Line {
    #[olv(key, ty = "string(8)")]
    number: String,
}

fn schema() -> Schema {
    let mut app = Profile::new("app").service("app");
    for line in ["consistency strong", "idempotency keep 1d", "get Buyer/{id}/**", "insert Buyer", "update Buyer/{id}", "insert Buyer/{id}/Line"] {
        app = app.line(line);
    }
    Schema::new("shop", 1).node::<Buyer>().node::<Line>().profile(app)
}

fn source() -> Option<String> {
    if std::env::var_os("OLIVIADB_EMBEDDED_LIB").is_none_or(|v| v.is_empty()) {
        assert!(std::env::var("OLIVIADB_REQUIRE_EMBEDDED").as_deref() != Ok("1"), "OLIVIADB_REQUIRE_EMBEDDED=1 but OLIVIADB_EMBEDDED_LIB is not set");
        eprintln!("SKIPPED: OLIVIADB_EMBEDDED_LIB is not set (the embedded library); these tests did not run");
        return None;
    }
    Some(schema().olv().expect("the schema"))
}

fn directory(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("oliviadb-rs-embedded-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn buy(db: &EntityDb, key: &str) -> oliviadb::Result<()> {
    let buyer = db.reference::<Buyer>("b1");
    db.run_txn_with(TxnOptions::new().key(key), |tx| {
        tx.increment(&buyer, Buyer::BOUGHT, 1)?;
        tx.insert_under(&buyer, &Line { number: key.into() })?;
        Ok(())
    })
}

#[test]
fn the_model_runs_on_a_temporary_store() {
    let Some(source) = source() else { return };
    let store = Embedded::open(&source).unwrap();
    let db = EntityDb::open(store.client("acme", "app"), &schema()).unwrap();
    db.insert(&Buyer { id: "b1".into(), bought: 0, lines: Default::default() }).unwrap();
    let again = db.insert(&Buyer { id: "b1".into(), bought: 0, lines: Default::default() }).unwrap_err();
    assert_eq!(again.kind(), ErrorKind::Conflict, "{again}");

    buy(&db, "o-1").unwrap();
    assert!(matches!(buy(&db, "o-1"), Err(Error::AlreadyCommitted { .. })));
    assert!(db.txn_result("o-1").unwrap().is_some());
    let buyers = db.repository::<Buyer>();
    let buyer = buyers.get_with(&db.reference::<Buyer>("b1"), &[Buyer::LINES]).unwrap();
    assert_eq!((buyer.bought, buyer.lines.iter().unwrap().count()), (1, 1));

    // Another tenant of the same store sees nothing of it.
    let other = EntityDb::open(store.client("other", "app"), &schema()).unwrap();
    assert!(other.repository::<Buyer>().get(&other.reference::<Buyer>("b1")).unwrap_err().is_not_found());

    store.close().unwrap();
    let closed = buyers.get(&db.reference::<Buyer>("b1")).unwrap_err();
    assert!(matches!(closed, Error::Closed), "{closed}");
}

#[test]
fn a_single_write_under_a_key_is_done_once() {
    let Some(source) = source() else { return };
    let store = Embedded::open(&source).unwrap();
    let db = EntityDb::open(store.client("acme", "app"), &schema()).unwrap();
    // One insert alone is sent as a write of one node, with the key in the request's path: the key
    // holds characters a query string would otherwise read as its own.
    let key = "a&b=c d/e%20";
    let insert = |id: &str| {
        db.run_txn_with(TxnOptions::new().key(key), |tx| -> oliviadb::Result<()> {
            tx.insert(&Buyer { id: id.into(), bought: 0, lines: Default::default() })?;
            Ok(())
        })
    };
    insert("b1").unwrap();
    // The key has a stored result: the work does not run, so nothing is written.
    for id in ["b1", "b2"] {
        let again = insert(id);
        assert!(matches!(again, Err(Error::AlreadyCommitted { .. })), "{again:?}");
    }
    assert!(db.repository::<Buyer>().get(&db.reference::<Buyer>("b2")).unwrap_err().is_not_found());
    assert!(db.txn_result(key).unwrap().is_some(), "stored under the key as it was given");
}

#[test]
fn a_directory_keeps_the_data_and_is_backed_up() {
    let Some(source) = source() else { return };
    let (dir, backup, restored) = (directory("data"), directory("backup"), directory("restored"));
    let missing = Embedded::open_at(&dir, &source, Mode::Open, Durability::Synced).unwrap_err();
    assert!(matches!(missing, Error::Config(_)), "{missing}");

    {
        let store = Embedded::open_at(&dir, &source, Mode::OpenOrCreate, Durability::Synced).unwrap();
        let db = EntityDb::open(store.client("acme", "app"), &schema()).unwrap();
        db.insert(&Buyer { id: "b1".into(), bought: 7, lines: Default::default() }).unwrap();
        store.backup(&backup).unwrap();
    } // dropping closes, which frees the directory

    Embedded::restore_backup(&backup, &restored).unwrap();
    for at in [&dir, &restored] {
        let store = Embedded::open_at(at, &source, Mode::Open, Durability::Synced).unwrap();
        let db = EntityDb::open(store.client("acme", "app"), &schema()).unwrap();
        assert_eq!(db.repository::<Buyer>().get(&db.reference::<Buyer>("b1")).unwrap().bought, 7);
        store.close().unwrap();
    }
    for d in [dir, backup, restored] {
        std::fs::remove_dir_all(d).unwrap();
    }
}
