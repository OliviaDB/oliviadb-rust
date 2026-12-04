// SPDX-License-Identifier: Apache-2.0
//! The `sdk` profile of tests/fixtures/sdk.olv through its typed code (`oliviadb schema client`,
//! the `oliviadb::dsl` runtime of this SDK), against the server of tools/test-server.sh.
//! Expected values follow from the writes made here and the API's documented forms (decimals at
//! their scale, twins in insertion order, listings in key order).

use sdk_sdk::*;

fn main() {
    let url = std::env::var("OLIVIADB_URL").unwrap();
    let mut b = oliviadb::Client::builder([url]).api_key(&std::env::var("OLIVIADB_KEY").unwrap());
    if let Ok(ca) = std::env::var("OLIVIADB_CA_FILE") {
        if !ca.is_empty() {
            b = b.ca_file(ca).unwrap();
        }
    }
    let db = Db::new(b.build().unwrap());
    let id = std::env::var("OLIVIADB_TAG").unwrap();
    let dec = |s: &str| -> Decimal { s.parse().unwrap() };

    db.insert(Shelf::all(), NewShelf { id: id.clone(), label: "Typed".into(), count: 1 }).send().unwrap();
    let isbn = format!("9{}", &id[1..]);
    db.insert(Shelf::key(&id).books(), NewBook { isbn: isbn.clone(), title: "Generated".into(), price: dec("3.5") }).send().unwrap();
    db.insert(Shelf::key(&id).logs(), NewLog { note: "second".into() }).send().unwrap();
    db.insert(Shelf::key(&id).logs(), NewLog { note: "first".into() }).position(Position::First).send().unwrap();

    let (t, before) = db.get(Shelf::key(&id)).tree().send_versioned().unwrap();
    assert_eq!((t.id.as_str(), t.label.as_str(), t.count), (id.as_str(), "Typed", 1));
    assert_eq!(t.books.len(), 1);
    assert_eq!((t.books[0].isbn.as_str(), t.books[0].price.to_string()), (isbn.as_str(), "3.50".to_string()));
    assert_eq!(t.logs.iter().map(|n| n.note.as_str()).collect::<Vec<_>>(), ["first", "second"]);

    db.update(Shelf::key(&id), ShelfPatch::new().set_count(2)).unwrap();
    db.update(Shelf::key(&id).book(&isbn), BookPatch::new().set_price(dec("4"))).unwrap();
    let p = db.list(Shelf::key(&id).books()).send().unwrap();
    assert_eq!(p.nodes[0].price.to_string(), "4.00");
    assert_eq!(db.get(Shelf::key(&id)).tree().as_of(before).send().unwrap().count, 1);

    assert_eq!(db.lookup(Index::book_by_isbn(&isbn)).send().unwrap().map(|s| s.id), Some(id.clone()));

    // This shelf's changes from the stream (from the start of history), as models.
    let ch = db.watch(Shelf::any()).from("start").limit(1000).send().unwrap();
    let mine: Vec<_> = ch.changes.iter().filter(|c| c.path == format!("Shelf/{id}")).collect();
    assert_eq!(mine.iter().map(|c| c.op).collect::<Vec<_>>(), [Op::Insert, Op::Replace]);
    let Some(ShelfChange::Shelf(after)) = &mine[1].after else { panic!("{:?}", mine[1]) };
    assert_eq!(after.count, 2);

    // Two shelves in one transaction (the profile's `txn scope cross`, spec/schema.md 6.2):
    // both written, or neither.
    let other = format!("{}z", &id[..id.len() - 1]);
    db.insert(Shelf::all(), NewShelf { id: other.clone(), label: "Other".into(), count: 10 }).send().unwrap();
    db.txn(|t| {
        t.update(Shelf::key(&id), ShelfPatch::new().set_count(3))?;
        t.update(Shelf::key(&other), ShelfPatch::new().set_count(11))
    })
    .unwrap();
    assert_eq!((db.get(Shelf::key(&id)).send().unwrap().count, db.get(Shelf::key(&other)).send().unwrap().count), (3, 11));
    // The second shelf has no such book (404): the first shelf's change is not made either.
    let e = db
        .txn(|t| {
            t.update(Shelf::key(&id), ShelfPatch::new().set_count(4))?;
            t.update(Shelf::key(&other).book("0000000000000"), BookPatch::new().set_price(dec("1")))
        })
        .unwrap_err();
    assert_eq!(e.status(), Some(404));
    assert_eq!(db.get(Shelf::key(&id)).send().unwrap().count, 3);
    db.delete(Shelf::key(&other)).send().unwrap();

    // Not found is an error with the status.
    assert_eq!(db.get(Shelf::key("nope-none")).tree().send().unwrap_err().status(), Some(404));
    db.delete(Shelf::key(&id)).send().unwrap();
    assert_eq!(db.get(Shelf::key(&id)).send().unwrap_err().status(), Some(404));
    println!("generated client: ok");
}
