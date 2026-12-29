// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#321: conditions stated in the write. The request bodies are the ones of core
//! `docs/write-conditions.md` ("The members", "Fields and arithmetic in a comparison"): `where` and `after`
//! as an object or an array of `{"name", "cond"}` (at most 16), operands `{"field"}`, `neg`, `plus`,
//! `minus`, `coalesce`, `if_version` with `scope`, `returning` as true or field names. The debit is the
//! manual's own example.

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::dsl::{CanDelete, CanGet, CanUpdate, Cmp, Conn, Db, Guards, Model, NodePath, Operand, Patch, Path, Raw, Where};
use oliviadb::{Error, Result, Transport, Version};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

#[derive(Debug)]
struct Acct;
impl Model for Acct {
    const TYPE: &'static str = "Account";
    const LAYOUT: &'static str = "sha256:00";
    const FIELDS: &'static [(u32, &'static str, &'static str)] = &[];
    fn decode(_: &Raw) -> Result<Self> {
        Ok(Acct)
    }
    fn to_fields(&self) -> Map<String, Value> {
        Map::new()
    }
}

struct Debit;
impl Patch for Debit {
    fn body(&self) -> (Map<String, Value>, Map<String, Value>) {
        let mut add = Map::new();
        add.insert("balance".into(), json!("-25.00"));
        (Map::new(), add)
    }
}

struct A1;
impl NodePath for A1 {
    type Model = Acct;
    fn path(&self) -> Path {
        Path::root("Account").key(["A1"])
    }
}
impl CanGet for A1 {}
impl CanDelete for A1 {}
impl CanUpdate for A1 {
    type Patch = Debit;
}

struct Fake {
    seen: Mutex<Vec<(String, String, Option<String>)>>,
}
impl Transport for Fake {
    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        self.seen.lock().unwrap().push((method.into(), path.into(), body.map(String::from)));
        Ok((200, r#"{"version":9,"results":[{"op":"update","values":{"balance":"75.00"}}]}"#.into()))
    }
}

fn mk() -> (Db, Arc<Fake>) {
    let t = Arc::new(Fake { seen: Mutex::new(vec![]) });
    (Db::new(Conn::Http(Box::new(t.clone()))), t)
}

fn first_op(t: &Fake) -> Value {
    let seen = t.seen.lock().unwrap();
    let (m, p, b) = &seen[0];
    assert_eq!((m.as_str(), p.as_str()), ("POST", "/v1/txn"));
    serde_json::from_str::<Value>(b.as_ref().unwrap()).unwrap()["ops"][0].clone()
}

fn funds() -> Where {
    let floor = Operand::coalesce([Operand::field("overdraft"), Operand::lit(&"0.00".to_string())]).unwrap().negated();
    Where::default().with("balance", Cmp::Ge, &floor)
}

#[test]
fn the_debit_of_the_manual() {
    let (db, t) = mk();
    let g =
        Guards::new().where_named("open", Where::default().with("status", Cmp::Eq, &"open".to_string())).after_named("funds", funds()).returning(["balance"]);
    let w = db.update_guarded(A1, Debit, g).unwrap();
    assert_eq!(
        first_op(&t),
        json!({
            "op": "update", "path": "Account/A1", "add": {"balance": "-25.00"},
            "where": [{"name": "open", "cond": {"status": "open"}}],
            "after": [{"name": "funds", "cond": {"balance": {"ge": {"neg": {"coalesce": [{"field": "overdraft"}, "0.00"]}}}}}],
            "returning": ["balance"]
        })
    );
    assert_eq!(w.values[0]["balance"], "75.00");
}

#[test]
fn one_unnamed_condition_is_the_object_and_a_version_guard_has_a_scope() {
    let (db, t) = mk();
    let g = Guards::new()
        .where_(Where::default().with("balance", Cmp::Gt, &Operand::field("balance").minus(Operand::lit(&1i64))))
        .if_version(Version(7))
        .aggregate()
        .returning_all();
    db.update_guarded(A1, Debit, g).unwrap();
    let op = first_op(&t);
    assert_eq!(op["where"], json!({"balance": {"gt": {"minus": [{"field": "balance"}, 1]}}}));
    assert_eq!((op["if_version"].clone(), op["scope"].clone(), op["returning"].clone()), (json!("7"), json!("aggregate"), json!(true)));
}

#[test]
fn delete_and_transactions() {
    let (db, t) = mk();
    db.delete(A1).guards(Guards::new().where_(Where::default().with("status", Cmp::Eq, &"closed".to_string())).if_version(Version(3))).send().unwrap();
    assert_eq!(first_op(&t), json!({"op": "delete", "path": "Account/A1", "where": {"status": "closed"}, "if_version": "3"}));
    let (db, t) = mk();
    db.txn(|x| {
        x.update_guarded(A1, Debit, Guards::new().after(funds()))?;
        x.delete_guarded(A1, Guards::new().if_version(Version(1)))
    })
    .unwrap();
    let seen = t.seen.lock().unwrap();
    let ops: Value = serde_json::from_str::<Value>(seen[0].2.as_ref().unwrap()).unwrap()["ops"].clone();
    assert!(ops[0]["after"].is_object());
    assert_eq!(ops[1], json!({"op": "delete", "path": "Account/A1", "if_version": "1"}));
}

#[test]
fn faults_are_refused_before_a_request() {
    let (db, t) = mk();
    let many = (0..17).fold(Guards::new(), |g, _| g.where_(Where::default()));
    for g in [many, Guards::new().aggregate(), Guards::new().after(Where::default()).where_(Where::default()).if_version(Version(1)).returning_all()] {
        let r = db.delete(A1).guards(g).send();
        assert!(matches!(r, Err(Error::Config(_))), "{r:?}");
    }
    assert!(Operand::plus([Operand::field("a")]).is_err());
    assert!(Operand::coalesce([]).is_err());
    assert!(t.seen.lock().unwrap().is_empty());
}

/// OliviaDB/oliviadb#360: `Db::update` is a builder like `insert`, `put` and `delete`: nothing is sent
/// until `.send()`, and the guards go between.
#[test]
fn update_is_a_builder_that_sends_at_send() {
    let (db, t) = mk();
    let u = db.update(A1, Debit).guards(Guards::new().if_version(Version(3)));
    assert!(t.seen.lock().unwrap().is_empty(), "nothing is sent before .send()");
    u.send().unwrap();
    assert_eq!(first_op(&t)["if_version"], json!("3"));
    // Without a guard it is the plain PATCH, as before.
    let (db, t) = mk();
    db.update(A1, Debit).send().unwrap();
    assert_eq!(t.seen.lock().unwrap()[0].0, "PATCH");
}
