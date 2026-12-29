// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#565: the version 2 handle sends keys, drafts, patches and finds. Request shapes are those of
//! spec `native-protocol.md` 4.11 (`POST /v1/txn` operations: `path`, `fields`, `where`, `if_version`, `scope`,
//! `returning`, `idempotency_key`). The types have the shape of what `oliviadb codegen --api 2 --lang rust` writes.

use oliviadb::dsl::Conn;
use oliviadb::v2::db::{node_path, CanDelete, CanInsert, CanPut, CanUpdate, Cmp, Cond, Condition, Db, Draft, Fields, Guards, KeyType, NodeKey, Patch, Txn};
use oliviadb::v2::{Decimal, Find, Version, Wire, WireError};
use oliviadb::{Result, Transport};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

struct CustomerKey {
    id: String,
}
impl NodeKey for CustomerKey {
    fn tpath(&self) -> &'static str {
        "Customer"
    }
    fn to_wire(&self) -> Value {
        json!({ "id": self.id })
    }
}
struct AccountKey {
    number: String,
}
impl NodeKey for AccountKey {
    fn tpath(&self) -> &'static str {
        "Customer/Account"
    }
    fn to_wire(&self) -> Value {
        json!({ "number": self.number })
    }
}
#[derive(Debug, PartialEq)]
struct Account {
    number: String,
    balance: Decimal,
}
impl Account {
    fn from_wire(node: &Value) -> std::result::Result<Account, WireError> {
        let balance = Decimal::from_wire(&node["fields"]["balance"])?;
        Ok(Account { number: node["key"]["number"].as_str().unwrap_or("").to_string(), balance })
    }
}
struct AccountDraft {
    balance: Decimal,
}
impl Fields for AccountDraft {
    fn to_fields(&self) -> std::result::Result<Map<String, Value>, WireError> {
        let mut m = Map::new();
        m.insert("balance".into(), self.balance.to_wire());
        Ok(m)
    }
}

impl Draft for AccountDraft {
    type Key = AccountKey;
}
impl Patch for AccountDraft {
    type Key = AccountKey;
}
impl CanInsert for AccountKey {}
impl CanUpdate for AccountKey {}
impl CanPut for AccountKey {}
impl CanDelete for CustomerKey {}

struct Seen {
    calls: Mutex<Vec<(String, String, String)>>,
    answer: String,
}
impl Transport for Seen {
    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        self.calls.lock().unwrap().push((method.into(), path.into(), body.unwrap_or("").into()));
        Ok((200, self.answer.clone()))
    }
}
fn db(answer: &str) -> (Db, Arc<Seen>) {
    let t = Arc::new(Seen { calls: Mutex::new(vec![]), answer: answer.to_string() });
    (Db::new(Conn::Http(Box::new(t.clone()))), t)
}
fn dec(s: &str) -> Decimal {
    s.parse().unwrap()
}

#[test]
fn a_node_is_named_by_the_keys_of_its_levels() {
    let p = node_path(&[&CustomerKey { id: "C 1".into() }, &AccountKey { number: "A,1".into() }]).unwrap();
    assert_eq!(p, "Customer/C%201/Account/A%2C1");
    assert!(node_path(&[]).is_err());
}

#[test]
fn an_insert_is_one_operation_with_the_draft_fields_and_the_key() {
    let (db, t) = db(r#"{"version":"7","results":[{"op":"insert","path":"Customer/C1/Account/A1"}]}"#);
    let w = db
        .transaction(|t| {
            t.insert(&AccountDraft { balance: dec("5.00") }, (&CustomerKey { id: "C1".into() }, &AccountKey { number: "A1".into() }))?;
            t.idempotency_key("open:A1")
        })
        .unwrap();
    let c = t.calls.lock().unwrap();
    assert_eq!((c[0].0.as_str(), c[0].1.as_str()), ("POST", "/v1/txn"));
    let body: Value = serde_json::from_str(&c[0].2).unwrap();
    assert_eq!(body, json!({"ops":[{"op":"insert","path":"Customer/C1/Account/A1","fields":{"balance":"5.00"}}],"idempotency_key":"open:A1"}));
    assert_eq!(w.results[0].path.as_deref(), Some("Customer/C1/Account/A1"));
}

/// OliviaDB/oliviadb#107: an operation added to a `Txn` that was sent would reach nobody.
#[test]
fn a_txn_that_was_sent_takes_no_more() {
    let (db, t) = db(r#"{"version":"7","results":[{"op":"delete"}]}"#);
    let id = CustomerKey { id: "C1".into() };
    let mut own = Txn::default();
    own.delete((&id,), &Guards::default()).unwrap();
    db.send(&own).unwrap();
    for refused in [own.delete((&id,), &Guards::default()), own.unchanged_since(&[&id], Version::parse("1").unwrap())] {
        assert_eq!(refused.unwrap_err().to_string(), "configuration: the transaction was already sent: an operation added now would never reach the server");
    }
    assert_eq!(t.calls.lock().unwrap().len(), 1);
}

#[test]
fn an_update_states_its_conditions_and_gives_the_typed_read_back() {
    let (db, t) = db(r#"{"version":"8","replayed":false,"results":[{"op":"update","values":{"balance":"9.50"}}]}"#);
    let mut cond = Map::new();
    cond.insert("balance".into(), json!({"ge": "0"}));
    let g = Guards {
        where_: vec![Condition { name: Some("funded".into()), cond }],
        if_version: Some(Version::parse("7").unwrap()),
        aggregate: true,
        ..Default::default()
    };
    let (w, a) = db
        .update_returning(
            &AccountDraft { balance: dec("9.50") },
            (&CustomerKey { id: "C1".into() }, &AccountKey { number: "A1".into() }),
            &g,
            Account::from_wire,
        )
        .unwrap();
    let body: Value = serde_json::from_str(&t.calls.lock().unwrap()[0].2).unwrap();
    let op = &body["ops"][0];
    assert_eq!(op["path"], "Customer/C1/Account/A1");
    assert_eq!(op["where"], json!([{"name":"funded","cond":{"balance":{"ge":"0"}}}]));
    assert_eq!((&op["if_version"], &op["scope"], &op["returning"]), (&json!("7"), &json!("aggregate"), &json!(true)));
    assert_eq!(a, Account { number: "A1".into(), balance: dec("9.50") });
    assert_eq!(w.replayed, Some(false));
}

#[test]
fn what_cannot_work_is_refused_before_sending() {
    let (db, t) = db("{}");
    assert!(db.transaction(|_| Ok(())).is_err());
    let k = CustomerKey { id: "C1".into() };
    assert!(db.transaction(|t| t.delete((&k,), &Guards { returning: true, ..Default::default() })).is_err());
    assert!(db.transaction(|t| t.delete((&k,), &Guards { aggregate: true, ..Default::default() })).is_err());
    assert!(db.transaction(|t| t.idempotency_key("")).is_err());
    assert!(t.calls.lock().unwrap().is_empty());
}

struct AccountAdd {
    add_balance: Option<Decimal>,
}
impl Fields for AccountAdd {
    fn to_fields(&self) -> std::result::Result<Map<String, Value>, WireError> {
        Ok(Map::new())
    }
    fn to_add(&self) -> Map<String, Value> {
        let mut m = Map::new();
        if let Some(x) = &self.add_balance {
            m.insert("balance".into(), x.to_wire());
        }
        m
    }
}

#[test]
fn an_add_is_sent_as_add_and_alone_it_is_enough() {
    let (db, t) = db(r#"{"version":"4","results":[{"op":"update","values":{"balance":"7.50"}}]}"#);
    let (c, n) = (CustomerKey { id: "C1".into() }, AccountKey { number: "A1".into() });
    let keys = (&c, &n);
    let (_, a) = db.update_returning(&AccountAdd { add_balance: Some(dec("-2.50")) }, keys, &Guards::default(), Account::from_wire).unwrap();
    let body: Value = serde_json::from_str(&t.calls.lock().unwrap()[0].2).unwrap();
    assert_eq!(body["ops"][0]["add"], json!({"balance": "-2.50"}));
    assert!(body["ops"][0].get("fields").is_none());
    assert_eq!(a.balance, dec("7.50"));
    assert!(db.transaction(|t| t.update(&AccountAdd { add_balance: None }, keys, &Guards::default())).is_err());
}

#[test]
fn a_delete_takes_conditions() {
    let (db, t) = db(r#"{"version":"3","results":[{"op":"delete"}]}"#);
    let g = Guards { if_version: Some(Version::parse("2").unwrap()), if_exists: true, ..Default::default() };
    db.transaction(|t| t.delete((&CustomerKey { id: "C1".into() },), &g)).unwrap();
    let body: Value = serde_json::from_str(&t.calls.lock().unwrap()[0].2).unwrap();
    assert_eq!(body["ops"], json!([{"op":"delete","path":"Customer/C1","if_version":"2","if_exists":true}]));
}

#[test]
fn a_find_over_http_encodes_the_key_values_twice_and_the_type_path_per_level() {
    let (db, t) = db(r#"{"index":"i","results":[],"next":null}"#);
    let f: Find<Value> = Find::new("Customer/Card", &["pan"], vec!["a,b".into()], |n| Ok(n.clone()));
    db.find(&f, Some(5), None).unwrap();
    let c = t.calls.lock().unwrap();
    assert_eq!(c[0].1, "/v1/find/Customer/Card?limit=5&by=pan&key=a%252Cb");
}

struct AccountCond {
    balance: Option<Cmp<Decimal>>,
}
impl Cond for AccountCond {
    fn to_cond(&self) -> Map<String, Value> {
        let mut m = Map::new();
        if let Some(c) = &self.balance {
            m.insert("balance".into(), c.to_wire());
        }
        m
    }
}

#[test]
fn a_typed_condition_is_a_comparison_and_an_empty_one_is_refused() {
    let c = Condition::of(Some("in-range"), &AccountCond { balance: Some(Cmp { ge: Some(dec("0")), lt: Some(dec("10.5")), ..Default::default() }) }).unwrap();
    assert_eq!(c.name.as_deref(), Some("in-range"));
    assert_eq!(Value::Object(c.cond), json!({"balance": {"ge": "0", "lt": "10.5"}}));
    assert!(Condition::of(None, &AccountCond { balance: None }).is_err());
    assert!(Condition::of(None, &AccountCond { balance: Some(Cmp::default()) }).is_err());
}

impl Patch for AccountAdd {
    type Key = AccountKey;
}

const ACCOUNT_TYPE: KeyType<AccountKey> = KeyType::new("Customer/Account", &["number"]);

#[test]
fn an_auto_key_insert_goes_to_plus_and_its_key_is_read_from_the_answers_path() {
    let (db, t) = db(r#"{"version":"9","results":[{"op":"insert","path":"Customer/C1/Account/A%2C7","values":{"balance":"5.00"}}]}"#);
    let (_, a) =
        db.insert_auto_returning(&AccountDraft { balance: dec("5.00") }, &ACCOUNT_TYPE, &[&CustomerKey { id: "C1".into() }], Account::from_wire).unwrap();
    let body: Value = serde_json::from_str(&t.calls.lock().unwrap()[0].2).unwrap();
    let op = &body["ops"][0];
    assert_eq!((&op["op"], &op["path"], &op["returning"]), (&json!("insert"), &json!("Customer/C1/Account/+"), &json!(true)));
    assert_eq!(a.number, "A,7");
}

#[test]
fn a_put_is_one_put_operation_with_guards_and_a_typed_read() {
    let (db, t) = db(r#"{"version":"9","results":[{"op":"update","path":"Customer/C1/Account/A1","values":{"balance":"1"}}]}"#);
    let g = Guards { if_version: Some(Version::parse("7").unwrap()), ..Default::default() };
    let (w, a) = db
        .put_returning(&AccountDraft { balance: dec("1") }, (&CustomerKey { id: "C1".into() }, &AccountKey { number: "A1".into() }), &g, Account::from_wire)
        .unwrap();
    let body: Value = serde_json::from_str(&t.calls.lock().unwrap()[0].2).unwrap();
    let op = &body["ops"][0];
    assert_eq!(
        (&op["op"], &op["path"], &op["fields"], &op["if_version"]),
        (&json!("put"), &json!("Customer/C1/Account/A1"), &json!({"balance":"1"}), &json!("7"))
    );
    assert_eq!(w.results[0].op, "update");
    assert_eq!(a.number, "A1");
}

/// `sdk-dsl.md` 3.10: one set of names in a write's result.
#[test]
fn the_words_of_the_server_become_the_outcomes_of_the_table() {
    use oliviadb::model::Outcome;
    let table = [
        ("insert", Outcome::Inserted),
        ("update", Outcome::Updated),
        ("delete", Outcome::Deleted),
        ("unchanged", Outcome::Checked),
        ("check", Outcome::Checked),
        ("read", Outcome::Read),
        ("move", Outcome::Moved),
        ("copy", Outcome::Copied),
        ("frobnicate", Outcome::Other("frobnicate".into())),
    ];
    for (op, outcome) in table {
        let result = oliviadb::v2::db::OpResult { op: op.into(), path: None, values: None };
        assert_eq!(result.outcome(), outcome, "{op}");
    }
}
