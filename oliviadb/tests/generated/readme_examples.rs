// SPDX-License-Identifier: Apache-2.0
//! The examples of oliviadb/README.md for the 0.6 reads, writes and refusals ("Reading as of a
//! time", "Idempotency keys", "Newest first, ranges and totals per group", "Refusals",
//! "Conditions stated in the write", "Change streams: where the stream starts", "Busy servers",
//! "Reading the cause of a refusal", and `Written::outcome`, `insert_all` of the root README), run
//! on the live server of tools/test-server.sh with the `sdk` profile's generated client. The
//! expected values follow from the writes made here (the clock aside: the instant is taken between
//! two writes) and from core `network-api.md`, `write-conditions.md`.

#![allow(deprecated)] // tests API 1 generated client

use oliviadb::native::{Native, TlsOptions};
use oliviadb::Refusal;
use sdk_sdk::*;
use std::time::{Duration, SystemTime};

fn main() {
    let url = std::env::var("OLIVIADB_URL").unwrap();
    let key = std::env::var("OLIVIADB_KEY").unwrap();
    let ca = std::env::var("OLIVIADB_CA_FILE").unwrap_or_default();
    let mut b = oliviadb::Client::builder([url]).api_key(&key);
    if !ca.is_empty() {
        b = b.ca_file(ca.clone()).unwrap();
    }
    let db = Db::new(b.build().unwrap());
    let id = std::env::var("OLIVIADB_TAG").unwrap();
    let shelf = |k: &str, label: &str, count: i32| NewShelf { id: format!("{id}-{k}"), label: label.into(), count };

    // The root README's bulk load: the sdk profile bounds a transaction at 4 records, so the 16 of the
    // default chunk are refused with 413 and sent in halves (#360, #269); every node is inserted.
    let items: Vec<NewShelf> = (0..10).map(|i| shelf(&format!("bulk{i}"), "Bulk", i)).collect();
    let r = db.insert_all(Shelf::all(), items).send().unwrap();
    assert!(r.all_inserted(), "{r:?}");

    // Written::outcome says what a one-operation write did (#356).
    let w = db.put(Shelf::all(), shelf("a", "X", 1)).send().unwrap();
    assert_eq!(w.outcome(), Some(Outcome::Inserted));
    let w = db.put(Shelf::all(), shelf("a", "X", 1)).send().unwrap();
    assert_eq!(w.outcome(), Some(Outcome::Updated));
    db.insert(Shelf::all(), shelf("b", "Y", 2)).send().unwrap();
    db.insert(Shelf::all(), shelf("c", "X", 4)).send().unwrap();
    let a = format!("{id}-a");

    // Reading as of a time (#325): an instant between two writes reads the earlier state.
    std::thread::sleep(Duration::from_millis(1200));
    let then: SystemTime = SystemTime::now();
    std::thread::sleep(Duration::from_millis(1200));

    // Idempotency keys (#322): the second transaction under the key writes nothing and says so.
    let k = format!("count-{id}");
    let w = db.txn_keyed(&k, |t| t.update(Shelf::key(&a), ShelfPatch::new().set_count(9))).unwrap();
    assert_eq!(w.replayed, Some(false));
    let again = db.txn_keyed(&k, |t| t.update(Shelf::key(&a), ShelfPatch::new().set_count(9))).unwrap();
    assert_eq!(again.replayed, Some(true));
    assert_eq!(again.version, w.version);
    assert_eq!(db.get(Shelf::key(&a)).send().unwrap().count, 9);
    assert_eq!(db.get(Shelf::key(&a)).as_of_time(then).send().unwrap().count, 1);
    // An empty key is refused before anything is sent.
    assert!(matches!(db.txn_keyed("", |t| t.update(Shelf::key(&a), ShelfPatch::new().set_count(9))), Err(oliviadb::Error::Config(_))));

    // Newest first, from a key, and per group (#324). Three shelves a, b, c below this run's prefix.
    let ids = |p: oliviadb::dsl::Page<Shelf>| p.nodes.into_iter().map(|s| s.id).collect::<Vec<_>>();
    let mine = |s: &str| format!("{id}-{s}");
    // This run's shelves are the keys from `{id}-` to `{id}-z` (a listing's `prefix` is the first key
    // *parts*, not the start of a string).
    let run = || db.list(Shelf::all()).from_key(&format!("{id}-")).to(&format!("{id}-z")).limit(100);
    // The generated client's own program wrote other shelves under the same prefix: keep a, b and c.
    let abc = |v: &[String]| v.iter().filter(|s| [mine("a"), mine("b"), mine("c")].contains(s)).cloned().collect::<Vec<_>>();
    let desc = ids(run().desc().send().unwrap());
    assert_eq!(abc(&desc), [mine("c"), mine("b"), mine("a")]);
    let from_b = ids(run().from_key(Cursor::parts(&[mine("b")])).send().unwrap());
    assert_eq!(abc(&from_b), [mine("b"), mine("c")]);
    // X holds a (9) and c (4), Y holds b (2); the bulk shelves are another label.
    let groups = run().group_sum(&["label"], ShelfFields::count()).unwrap();
    let by = |l: &str| groups.iter().find(|g| g.key["label"] == l).map(|g| (g.count, g.sum));
    assert_eq!(by("X"), Some((2, Some(13))));
    assert_eq!(by("Y"), Some((1, Some(2))));
    assert_eq!(by("Bulk"), Some((10, Some(45))));
    let counts = run().group_by(&["label"]).unwrap();
    assert_eq!(counts.iter().find(|g| g.key["label"] == "X").map(|g| (g.count, g.sum)), Some((2, None)));

    // Refusals (#326): an insert of a node that is there, in a transaction (operation 1 of 2).
    let e = db
        .txn(|t| {
            t.update(Shelf::key(&a), ShelfPatch::new().set_count(9))?;
            t.insert(Shelf::all(), shelf("b", "dup", 0))
        })
        .unwrap_err();
    assert!(matches!(e.refusal(), Some(Refusal::Exists { op_index: Some(1), .. })), "{e}");
    assert_eq!((e.op_index(), e.reason()), (Some(1), Some("exists")));
    assert_eq!(e.problem().unwrap().op_index(), Some(1));

    // Conditions stated in the write (#321): the debit stops at zero, with no read before it.
    let g = || Guards::new().after_named("floor", Where::default().with("count", Cmp::Ge, &0i32));
    let e = db.update_guarded(Shelf::key(mine("b")), ShelfPatch::new().add_count(-5), g()).unwrap_err();
    assert!(matches!(e.refusal(), Some(Refusal::Condition { name: Some("floor"), phase: Some("after"), .. })), "{e}");
    assert_eq!(db.get(Shelf::key(mine("b"))).send().unwrap().count, 2, "a refused write changes nothing");
    let w = db.update_guarded(Shelf::key(mine("b")), ShelfPatch::new().add_count(-1), g().returning(["count"])).unwrap();
    assert_eq!(w.values[0]["count"], 1);
    // A field compared with another field of the node: count must stay at or above 0 - count's own
    // negation is never true for a positive count, so this one is refused.
    let own = Where::default().with("count", Cmp::Lt, &Operand::field("count").negated());
    let e = db.update_guarded(Shelf::key(mine("b")), ShelfPatch::new().add_count(0), Guards::new().where_named("negative", own)).unwrap_err();
    assert!(matches!(e.refusal(), Some(Refusal::Condition { name: Some("negative"), phase: Some("where"), .. })), "{e}");

    // Busy servers (#262), change streams (#379): over the native protocol.
    let addr = std::env::var("OLIVIADB_NATIVE_ADDR").unwrap();
    let native = if std::env::var("OLIVIADB_NATIVE_TLS").as_deref() == Ok("1") {
        let tls = TlsOptions { ca_file: (!ca.is_empty()).then(|| ca.into()), server_name: None };
        Native::connect_tls(&addr, &tls, "token", &key).unwrap()
    } else {
        Native::connect_tcp(&addr, "token", &key).unwrap()
    };
    let ndb = Db::new(native.busy_retry(Duration::ZERO));
    let mut stream = ndb.watch(Shelf::any()).stream().unwrap();
    assert!(stream.start_confirmed());
    let from = stream.start_position().map(str::to_owned).expect("a server of this version confirms the start");
    assert!(!from.is_empty());
    // A write made now is on the stream.
    db.insert(Shelf::all(), shelf("w", "Watch", 1)).send().unwrap();
    let c = stream.next().expect("the stream goes on").unwrap();
    assert_eq!((c.path.as_str(), c.op), (format!("Shelf/{}", mine("w")).as_str(), Op::Insert));
    println!("readme examples: ok");
}
