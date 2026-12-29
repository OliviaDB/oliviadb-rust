// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#353 (spec `sdk-dsl.md` 3.2): the listings of the version 2 handle. The listing function has the
//! shape of what `oliviadb codegen --api 2 --lang rust` writes.

use oliviadb::dsl::Conn;
use oliviadb::v2::db::{node_path, Db, NodeKey};
use oliviadb::v2::listing::{child_path, key_bound, Bound};
use oliviadb::v2::{Cursor, Listing, Snapshot, WireError};
use oliviadb::{Result, Transport};
use serde_json::{json, Value};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};

struct CustomerKey(&'static str);
impl NodeKey for CustomerKey {
    fn tpath(&self) -> &'static str {
        "Customer"
    }
    fn to_wire(&self) -> Value {
        json!({ "id": self.0 })
    }
}
struct AccountKey(&'static str);
impl Bound for AccountKey {
    fn text(&self) -> Result<String> {
        key_bound(&json!({ "number": self.0 }), &["number"])
    }
}

fn number(node: &Value) -> std::result::Result<String, WireError> {
    Ok(node["key"]["number"].as_str().unwrap_or("").to_string())
}

fn accounts(state_allowed: bool, customer: &'static str) -> Listing<String, AccountKey, Infallible> {
    Listing::nodes(child_path(&[&CustomerKey(customer)], "Account"), number, state_allowed)
}

/// Answers each request with the next prepared page: the numbers, the `next` and the version.
struct Pages {
    answers: Mutex<Vec<Value>>,
    asked: Mutex<Vec<String>>,
}
impl Transport for Pages {
    fn send(&self, _method: &str, path: &str, _body: Option<&str>) -> Result<(u16, String)> {
        self.asked.lock().unwrap().push(path.into());
        Ok((200, self.answers.lock().unwrap().remove(0).to_string()))
    }
}

fn page(numbers: &[&str], next: Option<&str>, version: u64) -> Value {
    let nodes: Vec<Value> = numbers.iter().map(|n| json!({ "key": { "number": n }, "fields": {} })).collect();
    json!({ "nodes": nodes, "next": next, "version": version })
}

fn db(answers: Vec<Value>) -> (Db, Arc<Pages>) {
    let t = Arc::new(Pages { answers: Mutex::new(answers), asked: Mutex::new(vec![]) });
    (Db::new(Conn::Http(Box::new(t.clone()))), t)
}

fn asked(t: &Pages) -> Vec<String> {
    t.asked.lock().unwrap().clone()
}

#[test]
fn the_pages_after_the_first_are_read_at_its_version() {
    let (db, t) = db(vec![page(&["A1"], Some("A1"), 9), page(&["A2"], None, 9)]);
    let listing = accounts(true, "C1").from(AccountKey("A0")).to(AccountKey("A,9")).limit(1).descending();
    let first = db.list(&listing).unwrap();
    assert_eq!(first.items, ["A1"]);
    assert!(first.has_more() && first.one_state);
    let second = db.next(&first).unwrap().unwrap();
    assert!(!second.has_more());
    assert!(db.next(&second).unwrap().is_none());
    let base = "/v1/aggregates/Customer/C1/Account?from=A0&to=A%252C9";
    assert_eq!(asked(&t), [format!("{base}&limit=1&order=desc"), format!("{base}&after=A1&limit=1&order=desc&as_of=9")]);
}

#[test]
fn all_reads_to_the_end_over_empty_pages_and_a_failed_page_is_an_error() {
    let (db1, _) = db(vec![page(&["A1"], Some("A1"), 9), page(&[], Some("A5"), 9), page(&["A7"], None, 9)]);
    let all: Result<Vec<String>> = db1.all(&accounts(true, "C1")).collect();
    assert_eq!(all.unwrap(), ["A1", "A7"]);
    let (db2, _) = db(vec![page(&["A1"], Some("A1"), 9), json!({ "version": 9 })]);
    let mut all = db2.all(&accounts(true, "C1"));
    assert_eq!(all.next().unwrap().unwrap(), "A1");
    assert!(all.next().unwrap().is_err());
    assert!(all.next().is_none());
}

#[test]
fn without_as_of_the_page_and_the_iteration_say_that_the_state_changed() {
    let (db1, t) = db(vec![page(&["A1"], Some("A1"), 9), page(&["A2"], None, 11)]);
    let first = db1.list(&accounts(false, "C1")).unwrap();
    assert!(first.one_state);
    assert!(!db1.next(&first).unwrap().unwrap().one_state);
    assert_eq!(asked(&t)[1], "/v1/aggregates/Customer/C1/Account?after=A1");
    let (db2, _) = db(vec![page(&["A1"], Some("A1"), 9), page(&["A2"], None, 11)]);
    let mut all = db2.all(&accounts(false, "C1"));
    assert_eq!(all.by_ref().count(), 2);
    assert!(!all.one_state());
}

#[test]
fn a_required_snapshot_pins_and_keeps_the_servers_refusal() {
    let (db1, t) = db(vec![page(&["A1"], Some("A1"), 9), page(&["A2"], None, 9)]);
    assert_eq!(db1.all(&accounts(false, "C1").snapshot(Snapshot::Required)).count(), 2);
    assert_eq!(asked(&t)[1], "/v1/aggregates/Customer/C1/Account?after=A1&as_of=9");
}

#[test]
fn a_cursor_is_of_one_listing_and_order_and_carries_the_state() {
    let (db, t) = db(vec![page(&["A1"], Some("A1"), 9), page(&["A2"], None, 9)]);
    let cursor = db.list(&accounts(true, "C1")).unwrap().cursor.unwrap();
    let text = cursor.to_string();
    for wrong in [
        accounts(true, "C2").after(cursor.clone()),
        accounts(true, "C1").descending().after(cursor.clone()),
        accounts(true, "C1").after(Cursor::new("zz")),
        accounts(true, "C1").after(Cursor::new(&text[..text.len() - 1])),
        accounts(true, "C1").after(Cursor::new(format!("{text}0"))),
        accounts(true, "C1").after(Cursor::new("")),
    ] {
        assert!(db.list(&wrong).is_err());
    }
    assert_eq!(asked(&t).len(), 1);
    db.list(&accounts(true, "C1").after(Cursor::new(cursor.to_string()))).unwrap();
    assert_eq!(asked(&t)[1], "/v1/aggregates/Customer/C1/Account?after=A1&as_of=9");
}

#[test]
fn the_text_of_a_cursor() {
    let (db, _) = db(vec![page(&["A1"], Some("A1"), 9)]);
    let cursor = db.list(&accounts(true, "C1")).unwrap().cursor.unwrap();
    assert_eq!(cursor.to_string(), "ol1.WyI5IiwiQTEiXQ.829b4aa3bb3610d4");
}

#[test]
fn a_cursor_of_0_7_0_goes_on() {
    // What 0.7.0 gave out: the hex of ["listing","order","state","next"].
    let older: String = r#"["Customer/C1/Account","asc","9","A1"]"#.bytes().map(|b| format!("{b:02x}")).collect();
    let (db, t) = db(vec![page(&["A2"], None, 9)]);
    db.list(&accounts(true, "C1").after(Cursor::new(older))).unwrap();
    assert_eq!(asked(&t)[0], "/v1/aggregates/Customer/C1/Account?after=A1&as_of=9");
}

#[test]
fn a_bound_names_the_leading_parts_of_a_key() {
    let names = ["seq", "at"];
    assert_eq!(key_bound(&json!({ "seq": 2, "at": "a b" }), &names).unwrap(), "2,a%20b");
    assert_eq!(key_bound(&json!({ "seq": 2 }), &names).unwrap(), "2");
    assert!(key_bound(&json!({ "at": "x" }), &names).is_err());
}

/// A key whose declared order is not the order of its names: the path follows the declared one.
#[test]
fn a_node_path_writes_the_key_parts_in_the_order_the_key_declares() {
    struct Entry;
    impl NodeKey for Entry {
        fn tpath(&self) -> &'static str {
            "Ledger/Entry"
        }
        fn to_wire(&self) -> Value {
            json!({ "seq": 2, "at": "x" })
        }
        fn names(&self) -> Vec<String> {
            vec!["seq".into(), "at".into()]
        }
    }
    assert_eq!(node_path(&[&Entry]).unwrap(), "Entry/2,x");
}
