// SPDX-License-Identifier: Apache-2.0
//! The `sdk` profile of tests/fixtures/sdk.olv through its generated typed client, on this
//! SDK, against the server of tools/test-server.sh. Expected values follow from the
//! writes made here and the API's documented forms (decimals at their scale as strings,
//! twins in insertion order, listings in key order).

use sdk_sdk_client::*;

fn main() {
    let url = std::env::var("OLIVIADB_URL").unwrap();
    let mut b = oliviadb::Client::builder([url]).api_key(&std::env::var("OLIVIADB_KEY").unwrap());
    if let Ok(ca) = std::env::var("OLIVIADB_CA_FILE") {
        if !ca.is_empty() {
            b = b.ca_file(ca).unwrap();
        }
    }
    let c = Client::new(b.build().unwrap());
    let id = std::env::var("OLIVIADB_TAG").unwrap();

    c.insert_shelf(&id, &ShelfNew { label: "Typed".into(), count: 1 }).unwrap();
    let isbn = format!("9{}", &id[1..]);
    c.insert_shelf_book(&id, &isbn, &BookNew { title: "Generated".into(), price: "3.5".into() }).unwrap();
    c.insert_shelf_log(&id, &LogNew { note: "second".into() }, &Position::Last).unwrap();
    c.insert_shelf_log(&id, &LogNew { note: "first".into() }, &Position::First).unwrap();

    let t = c.get_shelf_tree(&id, None).unwrap();
    assert_eq!((t.key.id.as_str(), t.fields.label.as_str(), t.fields.count), (id.as_str(), "Typed", 1));
    assert_eq!(t.children.Book.len(), 1);
    assert_eq!((t.children.Book[0].key.isbn.as_str(), t.children.Book[0].fields.price.as_str()), (isbn.as_str(), "3.50"));
    assert_eq!(t.children.Log.iter().map(|n| n.fields.note.as_str()).collect::<Vec<_>>(), ["first", "second"]);

    let before = t.version.unwrap();
    c.update_shelf(&id, &ShelfPatch { count: Some(2), ..Default::default() }).unwrap();
    c.update_shelf_book(&id, &isbn, &BookPatch { price: Some("4".into()) }).unwrap();
    let p = c.list_shelf_book(&id, &PageOpts::default(), None).unwrap();
    assert_eq!(p.nodes[0].fields.price, "4.00");
    assert_eq!(c.get_shelf_tree(&id, Some(before)).unwrap().fields.count, 1);

    let l = c.lookup_book_by_isbn(&isbn, None).unwrap();
    assert_eq!(l.results.len(), 1);
    assert_eq!(l.results[0].root.as_ref().unwrap().key.id, id);

    // A typed change record of this shelf from the stream (from the start of history).
    let ch = c.watch_shelf("start", Some(1000)).unwrap();
    let mine: Vec<_> = ch
        .changes
        .iter()
        .filter_map(|x| match x {
            WatchShelfChange::Shelf(s) if s.node_key.id == id => Some(s),
            _ => None,
        })
        .collect();
    assert_eq!(mine.iter().map(|s| s.op).collect::<Vec<_>>(), [oliviadb::typed::Op::Insert, oliviadb::typed::Op::Replace]);
    assert_eq!(mine[1].after.as_ref().unwrap().count, 2);

    // Not found is an error with the status.
    assert_eq!(c.get_shelf_tree("nope-none", None).unwrap_err().status(), Some(404));
    assert_eq!(c.delete_shelf(&id).unwrap().deleted, 4);
    println!("generated client: ok");
}
