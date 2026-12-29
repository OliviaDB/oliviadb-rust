// SPDX-License-Identifier: Apache-2.0
//! `conformance/model-twins.json` of the specification: a child with a unique key, two children with
//! one key and a child without a key, each listed, read, saved, referred to and deleted, over HTTP and
//! over the native protocol.
#![cfg(all(feature = "derive", feature = "http"))]

mod model_support;

use std::collections::HashMap;

use model_support::ModelServer;
use oliviadb::model::{Address, Children, EntityDb, Ref};
use oliviadb::native::Native;
use oliviadb::schema::Schema;
use serde_json::Value;

#[derive(oliviadb::Node, Debug)]
#[olv(aggregate, model)]
#[allow(dead_code)]
struct Shop {
    #[olv(key, ty = "string(36)")]
    id: String,
    #[olv(field, ty = "ref Shop/Item")]
    pick_item: Option<Ref<Item>>,
    #[olv(field, ty = "ref Shop/Order")]
    pick_order: Option<Ref<Order>>,
    #[olv(field, ty = "ref Shop/Note")]
    pick_note: Option<Ref<Note>>,
    #[olv(children)]
    items: Children<Item>,
    #[olv(children)]
    orders: Children<Order>,
    #[olv(children)]
    notes: Children<Note>,
}

#[derive(oliviadb::Node, Debug)]
#[olv(child, parent = Shop, unique, model)]
struct Item {
    #[olv(key, ty = "string(8)")]
    number: String,
    #[olv(field, ty = "string(8)")]
    label: String,
}

#[derive(oliviadb::Node, Debug)]
#[olv(child, parent = Shop, duplicate, model)]
struct Order {
    #[olv(key, ty = "string(8)")]
    number: String,
    #[olv(field, ty = "string(8)")]
    label: String,
}

#[derive(oliviadb::Node, Debug)]
#[olv(child, parent = Shop, ordered, model)]
struct Note {
    #[olv(field, ty = "string(8)")]
    label: String,
}

/// The steps that are the same for each type of child.
macro_rules! on {
    ($db:ident, $shop:ident, $address:expr, $step:ident, $at:ident, $type:ident, $pick:ident) => {{
        let address: &Address<$type> = $address;
        let repo = $db.repository::<$type>();
        match $step["do"].as_str().unwrap() {
            "get" => assert_eq!(repo.get(address).unwrap().label, $step["label"].as_str().unwrap(), "{}", $at),
            "save" => {
                let mut loaded = repo.get(address).unwrap();
                loaded.label = $step["label"].as_str().unwrap().into();
                $db.save(&mut loaded).unwrap();
            }
            "delete" => {
                $db.delete(address).unwrap();
            }
            "ref" => {
                let mut holder = $db.repository::<Shop>().get(&$shop).unwrap();
                holder.$pick = Some(Ref::from(address));
                $db.save(&mut holder).unwrap();
            }
            other => panic!("{other}: {}", $at),
        }
    }};
}

/// The steps that name a type and no address.
macro_rules! of {
    ($db:ident, $shop:ident, $step:ident, $at:ident, $type:ident, $pick:ident) => {{
        let repo = $db.repository::<$type>();
        if $step["do"] == "list" {
            let got: Vec<String> = repo.list_of(&$shop).iter().map(|o| o.unwrap().label.clone()).collect();
            let want: Vec<&str> = $step["labels"].as_array().unwrap().iter().map(|l| l.as_str().unwrap()).collect();
            assert_eq!(got, want, "{}", $at);
        } else {
            let pick = $db.repository::<Shop>().get(&$shop).unwrap().$pick.clone().unwrap();
            assert_eq!(repo.get(&pick).unwrap().label, $step["label"].as_str().unwrap(), "{}", $at);
        }
    }};
}

enum Kept {
    Item(Address<Item>),
    Order(Address<Order>),
    Note(Address<Note>),
}

fn run(db: &EntityDb, id: &str, steps: &[Value]) {
    db.insert(&Shop {
        id: id.into(),
        pick_item: None,
        pick_order: None,
        pick_note: None,
        items: Default::default(),
        orders: Default::default(),
        notes: Default::default(),
    })
    .unwrap();
    let shop = db.reference::<Shop>(id);
    let mut kept = HashMap::new();
    for (n, step) in steps.iter().enumerate() {
        let at = format!("step {n}: {step}");
        let text = |name: &str| step[name].as_str().unwrap_or_default().to_string();
        match step["do"].as_str().unwrap() {
            "insert" => {
                let (number, label) = (text("number"), text("label"));
                let child = match step["type"].as_str().unwrap() {
                    "Item" => Kept::Item(db.insert_under(&shop, &Item { number, label }).unwrap().address()),
                    "Order" => Kept::Order(db.insert_under(&shop, &Order { number, label }).unwrap().address()),
                    _ => Kept::Note(db.insert_under(&shop, &Note { label }).unwrap().address()),
                };
                kept.insert(text("as"), child);
            }
            "list" | "follow" => match step["type"].as_str().unwrap() {
                "Item" => of!(db, shop, step, at, Item, pick_item),
                "Order" => of!(db, shop, step, at, Order, pick_order),
                _ => of!(db, shop, step, at, Note, pick_note),
            },
            _ => match &kept[&text("at")] {
                Kept::Item(a) => on!(db, shop, a, step, at, Item, pick_item),
                Kept::Order(a) => on!(db, shop, a, step, at, Order, pick_order),
                Kept::Note(a) => on!(db, shop, a, step, at, Note, pick_note),
            },
        }
    }
}

#[test]
fn the_shared_cases() {
    let Some(bin) = model_support::server_bin() else { return };
    let doc: Value = serde_json::from_str(include_str!("conformance/model-twins.json")).unwrap();
    let server = ModelServer::start(&bin, "twins-conformance", doc["schema"].as_str().unwrap());
    let schema = Schema::new("twins", 1).node::<Shop>().node::<Item>().node::<Order>().node::<Note>();
    let http = EntityDb::open(server.client("k-rw"), &schema).unwrap();
    let native = EntityDb::open(Native::connect_tcp(&server.native, "token", "k-rw").unwrap(), &schema).unwrap();
    for (transport, db) in [http, native].iter().enumerate() {
        for (n, case) in doc["cases"].as_array().unwrap().iter().enumerate() {
            run(db, &format!("shop-{transport}-{n}"), case["steps"].as_array().unwrap());
        }
    }
}
