// SPDX-License-Identifier: Apache-2.0
//! Children that share a key (a child that is not `unique`): each is read, listed, looked up, changed
//! and deleted at an address of its own, over HTTP and over the native protocol.
#![cfg(all(feature = "derive", feature = "http"))]

mod model_support;

use model_support::ModelServer;
use oliviadb::model::{Address, Children, EntityDb, Loaded, Ref};
use oliviadb::native::Native;
use oliviadb::schema::{Index, Profile, Schema};
use oliviadb::Result;

#[derive(oliviadb::Node, Debug)]
#[olv(aggregate, model)]
#[allow(dead_code)]
struct Shop {
    #[olv(key, ty = "string(36)")]
    id: String,
    #[olv(field, ty = "ref Shop/Order")]
    pick: Option<Ref<Order>>,
    #[olv(children)]
    orders: Children<Order>,
}

#[derive(oliviadb::Node, Debug)]
#[olv(child, parent = Order, unique, model)]
struct Tag {
    #[olv(key, ty = "string(8)")]
    name: String,
    #[olv(field, ty = "string(8)")]
    text: String,
}

#[derive(oliviadb::Node, Debug)]
#[olv(child, parent = Item, unique, model)]
struct Mark {
    #[olv(key, ty = "string(8)")]
    name: String,
    #[olv(field, ty = "string(8)")]
    text: String,
}

#[derive(oliviadb::Node, Debug)]
#[olv(child, parent = Shop, duplicate, model)]
struct Order {
    #[olv(key, ty = "string(8)")]
    number: String,
    #[olv(field, ty = "string(36)")]
    status: String,
    #[olv(field)]
    at: i64,
    #[olv(field, ty = "string(16)")]
    note: String,
}

#[derive(oliviadb::Node, Debug)]
#[olv(child, parent = Shop, unique, model)]
struct Item {
    #[olv(key, ty = "string(8)")]
    number: String,
    #[olv(field, ty = "string(36)")]
    status: String,
    #[olv(field)]
    at: i64,
    #[olv(field, ty = "string(16)")]
    note: String,
}

#[derive(oliviadb::Node, Debug)]
#[olv(child, parent = Shop, ordered, model)]
struct Note {
    #[olv(field, ty = "string(16)")]
    text: String,
}

fn schema() -> Schema {
    let mut app = Profile::new("app").service("app");
    for line in [
        "consistency strong",
        "idempotency keep 1d",
        "txn scope cross",
        "get Shop/{id}/**",
        "insert Shop",
        "update Shop/{id}",
        "insert Shop/{id}/Order",
        "update Shop/{id}/Order/{number}",
        "delete Shop/{id}/Order/{number}",
        "insert Shop/{id}/Item",
        "update Shop/{id}/Item/{number}",
        "delete Shop/{id}/Item/{number}",
        "insert Shop/{id}/Order/{number}/Tag",
        "insert Shop/{id}/Item/{number}/Mark",
        "insert Shop/{id}/Note",
        "update Shop/{id}/Note/*",
        "delete Shop/{id}/Note/*",
        "lookup orders_by_status -> Shop",
        "lookup items_by_status -> Shop",
    ] {
        app = app.line(line);
    }
    Schema::new("shop", 1)
        .node::<Shop>()
        .node::<Order>()
        .node::<Item>()
        .node::<Note>()
        .node::<Tag>()
        .node::<Mark>()
        .index(Index::new::<Order>("orders_by_status", &["status", "at"]))
        .index(Index::new::<Item>("items_by_status", &["status", "at"]))
        .profile(app)
}

/// Both transports to one server, or none without a server binary.
fn each(name: &str, test: impl Fn(&EntityDb, &Address<Shop>, &str)) {
    let Some(bin) = model_support::server_bin() else { return };
    let server = ModelServer::start(&bin, name, &schema().olv().unwrap());
    let http = EntityDb::open(server.client("k-rw"), &schema()).unwrap();
    let native = EntityDb::open(Native::connect_tcp(&server.native, "token", "k-rw").unwrap(), &schema()).unwrap();
    for (n, db) in [http, native].iter().enumerate() {
        let id = format!("shop-{n}");
        db.insert(&Shop { id: id.clone(), pick: None, orders: Default::default() }).unwrap();
        test(db, &db.reference::<Shop>(id.as_str()), &format!("status-{n}"));
    }
}

fn order(number: &str, status: &str, at: i64, note: &str) -> Order {
    Order { number: number.into(), status: status.into(), at, note: note.into() }
}

fn item(number: &str, status: &str, at: i64, note: &str) -> Item {
    Item { number: number.into(), status: status.into(), at, note: note.into() }
}

/// The same operations on a child with and without `unique`.
macro_rules! through {
    ($db:ident, $shop:ident, $status:ident, $type:ident) => {{
        let repo = $db.repository::<$type>();
        let by = repo.list_by(($type::STATUS, $type::AT), ($status,)).unwrap();
        let notes = |l: &oliviadb::model::Listing<$type>| l.iter().map(|o| o.unwrap().note.clone()).collect::<String>();
        assert_eq!(notes(&by), "abc");
        assert_eq!(notes(&by.clone().from(2i64).to(3i64)), "bc");
        let first = by.clone().limit(2).page().unwrap();
        assert_eq!(first.items.iter().map(|o| o.note.as_str()).collect::<String>(), "ab");
        let rest = by.clone().limit(2).after(first.cursor.clone().unwrap()).page().unwrap();
        assert_eq!(rest.items.iter().map(|o| o.note.as_str()).collect::<String>(), "c");
        assert_eq!(notes(&repo.list_of($shop)), "abc");

        let mut hits: Vec<Loaded<$type>> = by.iter().map(|o| o.unwrap()).collect();
        let addresses: Vec<Address<$type>> = hits.iter().map(|h| h.address()).collect();
        assert!(addresses[0] != addresses[1] && addresses[1] != addresses[2]);
        assert_eq!(repo.get(&addresses[1]).unwrap().note, "b");
        hits[1].note = "b2".into();
        $db.save(&mut hits[1]).unwrap();
        let mut loaded = repo.get(&Ref::from(&addresses[2])).unwrap();
        loaded.note = "c2".into();
        $db.save(&mut loaded).unwrap();
        $db.delete(&addresses[0]).unwrap();
        assert_eq!(notes(&by), "b2c2");
        assert!(repo.find(&addresses[0]).unwrap().is_none());
        $db.delete(&repo.get(&addresses[1]).unwrap()).unwrap();
        assert_eq!(notes(&by), "c2");
    }};
}

#[test]
fn hits_of_two_children_with_one_key() {
    each("twins-hits", |db, shop, status| {
        for (key, at, note) in [("o-1", 1, "a"), ("o-1", 2, "b"), ("o-2", 3, "c")] {
            db.insert_under(shop, &order(key, status, at, note)).unwrap();
        }
        through!(db, shop, status, Order);
    });
}

#[test]
fn hits_of_a_unique_child() {
    each("twins-unique", |db, shop, status| {
        for (key, at, note) in [("i-1", 1, "a"), ("i-2", 2, "b"), ("i-3", 3, "c")] {
            db.insert_under(shop, &item(key, status, at, note)).unwrap();
        }
        through!(db, shop, status, Item);
    });
}

#[test]
fn a_receipt_a_fetched_child_and_a_stored_reference() {
    each("twins-fetched", |db, shop, status| {
        let first = db.insert_under(shop, &order("o-1", status, 1, "a")).unwrap();
        let second = db.insert_under(shop, &order("o-1", status, 2, "b")).unwrap();
        assert!(first.address() != second.address());
        assert_eq!(first.value().unwrap().unwrap().note, "a");
        let got = db.repository::<Shop>().get_with(shop, &[Shop::ORDERS]).unwrap();
        let mut fetched: Vec<Loaded<Order>> = got.orders.iter().unwrap().map(|o| o.unwrap()).collect();
        fetched[1].note = "b2".into();
        db.save(&mut fetched[1]).unwrap();
        let mut holder = db.repository::<Shop>().get(shop).unwrap();
        holder.pick = Some(Ref::from(&second.address()));
        db.save(&mut holder).unwrap();
        let pick = db.repository::<Shop>().get(shop).unwrap().pick.clone().unwrap();
        assert_eq!(db.repository::<Order>().get(&pick).unwrap().note, "b2");
        db.delete(&first.address()).unwrap();
        let left: String = db.repository::<Order>().list_of(shop).iter().map(|o| o.unwrap().note.clone()).collect();
        assert_eq!(left, "b2");
    });
}

#[test]
fn a_child_without_a_key() {
    each("twins-ordered", |db, shop, _| {
        let first = db.insert_under(shop, &Note { text: "a".into() }).unwrap();
        db.insert_under(shop, &Note { text: "b".into() }).unwrap();
        let repo = db.repository::<Note>();
        let mut a = repo.get(&first.address()).unwrap();
        a.text = "a2".into();
        db.save(&mut a).unwrap();
        let b = repo.list_of(shop).iter().map(|n| n.unwrap()).nth(1).unwrap();
        assert_eq!(repo.get(&b.address()).unwrap().text, "b");
        db.delete(&b).unwrap();
        assert_eq!(repo.list_of(shop).iter().map(|n| n.unwrap().text.clone()).collect::<Vec<_>>(), ["a2"]);
    });
}

#[test]
fn two_children_with_one_key_in_one_transaction() {
    each("twins-txn", |db, shop, status| {
        let key = format!("txn-{status}");
        db.run_txn_with(oliviadb::model::TxnOptions::new().key(key.as_str()), |tx| -> Result<()> {
            tx.insert_under(shop, &order("o-1", status, 1, "a"))?;
            tx.insert_under(shop, &order("o-1", status, 2, "b"))?;
            Ok(())
        })
        .unwrap();
        let all: String = db.repository::<Order>().list_of(shop).iter().map(|o| o.unwrap().note.clone()).collect();
        assert_eq!(all, "ab");
        let stored = db.txn_result(&key).unwrap().unwrap();
        assert!(stored.receipts[0].address() != stored.receipts[1].address());
    });
}

#[test]
fn a_child_below_one_inserted_in_the_same_transaction() {
    each("twins-below", |db, shop, status| {
        db.run_txn(|tx| -> Result<()> {
            let item = tx.insert_under(shop, &item("i-1", status, 1, "a"))?;
            tx.insert_under(&item.address(), &Mark { name: "m-1".into(), text: "x".into() })?;
            Ok(())
        })
        .unwrap();
        let refused = db
            .run_txn(|tx| -> Result<()> {
                let order = tx.insert_under(shop, &order("o-1", status, 1, "a"))?;
                tx.insert_under(&order.address(), &Tag { name: "t-1".into(), text: "x".into() })?;
                Ok(())
            })
            .unwrap_err();
        assert!(refused.to_string().contains("mark Order unique"), "{refused}");
        let first = db.insert_under(shop, &order("o-1", status, 1, "a")).unwrap();
        db.insert_under(&first.address(), &Tag { name: "t-1".into(), text: "x".into() }).unwrap();
    });
}

#[test]
fn an_empty_key_and_a_broken_cursor_are_invalid_requests() {
    each("twins-refused", |db, shop, _| {
        let nowhere = db.reference::<Shop>("");
        let refused = db.repository::<Shop>().get(&nowhere).map(|_| ()).unwrap_err();
        assert_eq!(refused.kind(), oliviadb::ErrorKind::InvalidRequest, "{refused}");
        assert!(refused.to_string().contains("a key part is not empty"), "{refused}");
        let listing = db.repository::<Item>().list_of(shop).after(oliviadb::model::Cursor::new("not a cursor"));
        let refused = listing.page().map(|_| ()).unwrap_err();
        assert_eq!(refused.kind(), oliviadb::ErrorKind::InvalidRequest, "{refused}");
    });
}
