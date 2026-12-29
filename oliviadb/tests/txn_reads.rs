// SPDX-License-Identifier: Apache-2.0
//! Spec `sdk-dsl.md` 3 (`t.read`, `txn_result`) and
//! `schema.md` 6.4 (`lookup: true`). OliviaDB/oliviadb#351, #322. The server's answers are written
//! from the spec.

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::dsl::doc_fixture::NotePath;
use oliviadb::dsl::{Conn, Db};
use oliviadb::{Result, Transport};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// (call, method, path, body) of each request; the answers to `POST /v1/txn` in order.
struct Server {
    seen: Mutex<Vec<(&'static str, String, String)>>,
    txn: Mutex<VecDeque<(u16, &'static str)>>,
    /// What `GET /v1/capabilities` lists, as far as these tests care.
    features: &'static str,
}

const DONE: &str = r#"{"version":9,"results":[{"op":"delete"}]}"#;
const CHANGED: &str = r#"{"type":"https://olivia-db.com/problems/precondition-failed","status":412,"retryable":false}"#;

impl Server {
    fn answer(&self, call: &'static str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        self.seen.lock().unwrap().push((call, path.to_string(), body.unwrap_or("").to_string()));
        if path.ends_with("/v1/capabilities") {
            return Ok((200, format!(r#"{{"features":[{}]}}"#, self.features)));
        }
        if !path.ends_with("/v1/txn") {
            // Each read finds the node one version newer: somebody else keeps writing it.
            let v = 6 + self.seen.lock().unwrap().iter().filter(|c| !c.1.ends_with("/v1/txn")).count();
            return Ok((200, format!(r#"{{"type":"Note","path":"Note[1]","version":{v},"layout":"sha256:00"}}"#)));
        }
        let (status, b) = self.txn.lock().unwrap().pop_front().expect("one more txn than expected");
        Ok((status, b.into()))
    }
}

impl Transport for Server {
    fn send(&self, _: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        self.answer("send", path, body)
    }
    fn send_idempotent(&self, _: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        self.answer("send_idempotent", path, body)
    }
}

fn db(txn: &[(u16, &'static str)]) -> (Db, Arc<Server>) {
    db_of(r#""txn.idempotency","txn.idempotency-lookup""#, txn)
}

fn db_of(features: &'static str, txn: &[(u16, &'static str)]) -> (Db, Arc<Server>) {
    let s = Arc::new(Server { seen: Mutex::new(vec![]), txn: Mutex::new(txn.iter().copied().collect()), features });
    (Db::new(Conn::Http(Box::new(s.clone()))), s)
}

fn sent(s: &Server) -> Vec<serde_json::Value> {
    s.seen.lock().unwrap().iter().filter(|c| c.1.ends_with("/v1/txn")).map(|c| serde_json::from_str(&c.2).unwrap()).collect()
}

#[test]
fn a_read_adds_its_condition_and_a_refused_run_that_read_is_run_again() {
    let (db, s) = db(&[(412, CHANGED), (200, DONE)]);
    let mut runs = 0;
    db.txn(|t| {
        runs += 1;
        t.read(NotePath)?;
        t.delete(NotePath)
    })
    .unwrap();
    assert_eq!(runs, 2);
    let body = &sent(&s)[0];
    assert_eq!(body["ops"][0], serde_json::json!({"op": "unchanged", "path": "Note/1", "since": 7}));
    assert_eq!(body["ops"][1]["op"], "delete");
}

#[test]
fn the_aggregate_guard_names_its_scope() {
    let (db, s) = db(&[(200, DONE)]);
    db.txn(|t| t.unchanged_since_aggregate(&NotePath, oliviadb::Version(7))).unwrap();
    assert_eq!(sent(&s)[0]["ops"][0], serde_json::json!({"op": "unchanged", "path": "Note/1", "since": 7, "scope": "aggregate"}));
}

#[test]
fn the_number_of_runs_after_a_refused_read_is_a_setting() {
    for (retries, runs) in [(0, 1), (2, 3)] {
        let (db, s) = db(&[(412, CHANGED), (412, CHANGED), (412, CHANGED)]);
        let mut n = 0;
        let r = db.txn_with(retries, |t| {
            n += 1;
            t.read(NotePath).map(drop)
        });
        assert!(r.is_err());
        assert_eq!((n, sent(&s).len()), (runs, runs));
    }
}

#[test]
fn a_version_the_run_did_not_read_is_refused_without_a_second_run() {
    // OliviaDB/oliviadb#351: the server names the refused operation, and the closure did not read
    // the version it states.
    const AT_0: &str = r#"{"type":"https://olivia-db.com/problems/precondition-failed","status":412,"reason":"changed","op_index":0}"#;
    let (db, s) = db(&[(412, AT_0)]);
    let mut runs = 0;
    let r = db.txn(|t| {
        runs += 1;
        t.unchanged_since(&NotePath, oliviadb::typed::Version(3))?;
        t.read(NotePath).map(drop)
    });
    assert!(r.unwrap_err().is_precondition_failed());
    assert_eq!((runs, sent(&s).len()), (1, 1));
}

#[test]
fn a_server_without_the_lookup_is_not_supported_whatever_it_answers() {
    // OliviaDB/oliviadb#1193. What a 0.6.13 server (recorded from the release binary) and a 0.6.5
    // server answer, and what each lists: no `txn.idempotency-lookup`.
    const AT_0613: &str = r#"{"type":"https://olivia-db.com/problems/invalid-request","status":422,"detail":"unknown member \"lookup\" of a transaction (it takes: ops, idempotency_key)"}"#;
    const AT_065: &str = r#"{"type":"https://olivia-db.com/problems/invalid-request","status":422,"detail":"ops: an array"}"#;
    let (db, _) = db_of(r#""txn.idempotency","txn.returning""#, &[(422, AT_0613), (422, AT_065)]);
    for _ in 0..2 {
        let e = db.txn_result("k").unwrap_err();
        assert!(matches!(&e, oliviadb::Error::NotSupported(m) if m.contains("txn.idempotency-lookup")), "{e}");
    }
}

#[test]
fn a_refusal_of_a_server_with_the_lookup_stands() {
    const OTHER: &str = r#"{"type":"https://olivia-db.com/problems/invalid-request","status":422,"detail":"idempotency_key: no keep"}"#;
    let (db, _) = db(&[(422, OTHER)]);
    assert!(matches!(db.txn_result("k"), Err(oliviadb::Error::Api(_))));
}

#[test]
fn the_value_of_the_function_comes_back_with_the_write() {
    let (db, _) = db(&[(200, DONE)]);
    let (n, w) = db.txn_value(|t| t.delete(NotePath).map(|()| 41 + t.attempt())).unwrap();
    assert_eq!((n, w.version.to_string().as_str()), (42, "9"));
}

#[test]
fn the_result_of_a_key_is_asked_for_without_writing() {
    let (db, s) = db(&[
        (200, r#"{"version":8,"results":[{"op":"delete"}],"replayed":true}"#),
        (404, r#"{"type":"https://olivia-db.com/problems/not-found","status":404}"#),
        (409, r#"{"type":"https://olivia-db.com/problems/in-progress","status":409,"retryable":true}"#),
    ]);
    assert_eq!(db.txn_result("pay-1").unwrap().expect("a stored result").replayed, Some(true));
    assert!(db.txn_result("pay-2").unwrap().is_none());
    let busy = db.txn_result("pay-3").unwrap_err();
    assert!(busy.retryable(), "{busy}");
    assert_eq!(sent(&s)[0], serde_json::json!({"idempotency_key": "pay-1", "lookup": true}));
    // A lost answer may be asked again: it writes nothing.
    assert!(s.seen.lock().unwrap().iter().all(|c| c.0 == "send_idempotent"));
}
