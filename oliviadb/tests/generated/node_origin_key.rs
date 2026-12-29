// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#557 through the typed code, on the server of tools/test-server.sh: a model whose
//! key was changed after the read is not written to the record its `path` names; a copy that keeps the
//! key still writes.

#![allow(deprecated)] // tests API 1 generated client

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
    let id = format!("{}k", &std::env::var("OLIVIADB_TAG").unwrap()[1..]);
    let dec = |s: &str| -> Decimal { s.parse().unwrap() };
    db.insert(Shelf::all(), NewShelf { id: id.clone(), label: "Key".into(), count: 1 }).send().unwrap();
    db.insert(Shelf::key(&id).books(), NewBook { isbn: "111".into(), title: "t".into(), price: dec("1") }).send().unwrap();
    let read = || db.get(Shelf::key(&id)).tree().send().unwrap().books[0].clone();
    let a = read();
    let set = |x: &str| BookPatch::new().set_price(dec(x));
    let refused = |e: Error| {
        let text = e.to_string();
        assert!(matches!(e, Error::Config(_)) && text.contains("Book/111") && text.contains("its key is 222"), "{text}");
    };
    let changed = Book { isbn: "222".into(), ..a.clone() };
    refused(db.update(changed.node().unwrap(), set("5")).send().unwrap_err());
    refused(db.delete(changed.node().unwrap()).send().unwrap_err());
    refused(db
        .txn(|t| {
            t.update(Shelf::key(&id).book("111"), set("7"))?;
            t.update(changed.node().unwrap(), set("5"))
        })
        .unwrap_err());
    assert_eq!(read().price.to_string(), "1.00");
    // A copy that keeps the key still writes.
    let copy = Book { title: "other".into(), ..a };
    db.update(copy.node().unwrap(), set("2")).send().unwrap();
    assert_eq!(read().price.to_string(), "2.00");
}
