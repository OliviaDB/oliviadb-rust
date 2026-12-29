// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#320: `Txn::update_returning` and `Written::get` read the node an update answered as the
//! model. The answer's shape is spec `native-protocol.md` 4.11 (`results[].values`, `results[].path`).

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::dsl::{CanUpdate, Conn, Db, Guards, Model, NodePath, Patch, Path, Raw};
use oliviadb::{Result, Transport};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

#[derive(Debug, PartialEq)]
struct Acct {
    id: String,
    balance: i64,
}
impl Model for Acct {
    const TYPE: &'static str = "Account";
    const LAYOUT: &'static str = "sha256:00";
    const FIELDS: &'static [(u32, &'static str, &'static str)] = &[(1, "balance", "int64")];
    const KEY: &'static [&'static str] = &["id"];
    fn decode(r: &Raw) -> Result<Self> {
        Ok(Acct { id: r.key("id")?, balance: r.field("balance")? })
    }
    fn to_fields(&self) -> Map<String, Value> {
        Map::new()
    }
}
#[derive(Default)]
struct Add;
impl Patch for Add {
    fn body(&self) -> (Map<String, Value>, Map<String, Value>) {
        (Map::new(), json!({"balance": 5}).as_object().unwrap().clone())
    }
}
struct AcctPath;
impl NodePath for AcctPath {
    type Model = Acct;
    fn path(&self) -> Path {
        Path::root("Account").key(["A,1"])
    }
}
impl CanUpdate for AcctPath {
    type Patch = Add;
}

struct Fake {
    bodies: Mutex<Vec<String>>,
    answer: String,
}
impl Transport for Fake {
    fn send(&self, _: &str, _: &str, body: Option<&str>) -> Result<(u16, String)> {
        self.bodies.lock().unwrap().push(body.unwrap_or("").into());
        Ok((200, self.answer.clone()))
    }
}

#[test]
fn the_handle_reads_the_typed_model_after_the_commit() {
    let t = Arc::new(Fake {
        bodies: Mutex::new(vec![]),
        answer: r#"{"version":"5","results":[{"op":"update","path":"Account/A%2C1","values":{"balance":7}}]}"#.into(),
    });
    let db = Db::new(Conn::Http(Box::new(t.clone())));
    let mut h = None;
    let w = db
        .txn(|tx| {
            h = Some(tx.update_returning(AcctPath, Add, Guards::default())?);
            Ok(())
        })
        .unwrap();
    let body: Value = serde_json::from_str(&t.bodies.lock().unwrap()[0]).unwrap();
    assert_eq!(body["ops"][0]["returning"], json!(true));
    assert_eq!(w.get(h.as_ref().unwrap()).unwrap(), Acct { id: "A,1".into(), balance: 7 });
}

#[test]
fn an_answer_without_values_says_what_to_ask() {
    let t = Arc::new(Fake { bodies: Mutex::new(vec![]), answer: r#"{"version":"5","results":[{"op":"update","path":"Account/A%2C1"}]}"#.into() });
    let db = Db::new(Conn::Http(Box::new(t)));
    let mut h = None;
    let w = db
        .txn(|tx| {
            h = Some(tx.update_returning(AcctPath, Add, Guards::default())?);
            Ok(())
        })
        .unwrap();
    assert!(w.get(h.as_ref().unwrap()).is_err());
}
