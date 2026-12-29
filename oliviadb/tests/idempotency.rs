// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#322: a transaction under an idempotency key (`network-api.md`, `POST /v1/txn`:
//! `idempotency_key` in the body, 1 to 255 characters; a repeat answers the stored `results` with
//! `"replayed": true`). A request that got no answer may be sent again under the key, and only then:
//! the transport is asked through `send_idempotent`, never `send`.

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::dsl::doc_fixture::NotePath;
use oliviadb::dsl::{Conn, Db};
use oliviadb::{Result, Transport};
use std::sync::{Arc, Mutex};

struct Seen {
    /// (method of the call, body)
    calls: Mutex<Vec<(&'static str, String)>>,
    answer: String,
}

impl Transport for Seen {
    fn send(&self, _: &str, _: &str, body: Option<&str>) -> Result<(u16, String)> {
        self.calls.lock().unwrap().push(("send", body.unwrap_or("").to_string()));
        Ok((200, self.answer.clone()))
    }
    fn send_idempotent(&self, _: &str, _: &str, body: Option<&str>) -> Result<(u16, String)> {
        self.calls.lock().unwrap().push(("send_idempotent", body.unwrap_or("").to_string()));
        Ok((200, self.answer.clone()))
    }
}

fn db(answer: &str) -> (Db, Arc<Seen>) {
    let t = Arc::new(Seen { calls: Mutex::new(vec![]), answer: answer.to_string() });
    (Db::new(Conn::Http(Box::new(t.clone()))), t)
}

#[test]
fn the_key_is_in_the_body_the_request_may_be_sent_again_and_replayed_is_read() {
    let (db, t) = db(r#"{"version":8,"results":[{"op":"delete"}],"replayed":true}"#);
    let w = db.txn_keyed("pay-1", |tx| tx.delete(NotePath)).unwrap();
    assert_eq!(w.replayed, Some(true));
    let calls = t.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "send_idempotent");
    let body: serde_json::Value = serde_json::from_str(&calls[0].1).unwrap();
    assert_eq!(body["idempotency_key"], "pay-1");
    assert_eq!(body["ops"][0]["op"], "delete");
}

/// spec schema.md 6.4: a repeat after an erasure is a success without values; operations and
/// paths stay.
#[test]
fn a_replay_after_an_erasure_is_a_success_without_values() {
    let (db, t) =
        db(r#"{"version":8,"results":[{"op":"delete","path":"Note/N1"}],"replayed":true,"erased":true,"results_omitted":true,"request_compared":false}"#);
    let w = db.txn_keyed("pay-1", |tx| tx.delete(NotePath)).unwrap();
    assert_eq!((w.replayed, w.results_omitted, w.version.0), (Some(true), true, 8));
    assert_eq!(t.calls.lock().unwrap().len(), 1, "it is not sent again");
}

#[test]
fn without_a_key_there_is_no_member_no_resend_and_replayed_is_none() {
    let (db, t) = db(r#"{"version":8,"results":[{"op":"delete"}]}"#);
    let w = db.txn(|tx| tx.delete(NotePath)).unwrap();
    assert_eq!(w.replayed, None);
    let calls = t.calls.lock().unwrap();
    assert_eq!(calls[0].0, "send");
    assert!(!calls[0].1.contains("idempotency_key"));
}

#[test]
fn a_key_of_another_length_is_refused_before_a_request() {
    let (db, t) = db(r#"{"version":8}"#);
    for bad in ["".to_string(), "x".repeat(256)] {
        assert!(db.txn_keyed(&bad, |tx| tx.delete(NotePath)).is_err(), "{}", bad.len());
    }
    assert!(t.calls.lock().unwrap().is_empty());
    assert!(db.txn_keyed(&"x".repeat(255), |tx| tx.delete(NotePath)).is_ok());
}

/// A transport that answers 504 `outcome-unknown` a number of times before the stored result.
struct Unknown {
    left: Mutex<usize>,
    bodies: Arc<Mutex<Vec<String>>>,
}

impl Transport for Unknown {
    fn send(&self, _: &str, _: &str, body: Option<&str>) -> Result<(u16, String)> {
        self.bodies.lock().unwrap().push(body.unwrap_or("").to_string());
        let mut left = self.left.lock().unwrap();
        if *left > 0 {
            *left -= 1;
            return Ok((504, r#"{"type":"https://olivia-db.com/problems/outcome-unknown","status":504,"retryable":false}"#.into()));
        }
        Ok((200, r#"{"version":8,"results":[{"op":"delete"}],"replayed":true}"#.into()))
    }
}

fn unknown(times: usize) -> (Db, Arc<Mutex<Vec<String>>>) {
    let bodies = Arc::new(Mutex::new(vec![]));
    (Db::new(Conn::Http(Box::new(Unknown { left: Mutex::new(times), bodies: bodies.clone() }))), bodies)
}

/// `network-api.md`, `POST /v1/txn`: a repeat under the key answers the stored result, so a keyed
/// transaction of unknown outcome is sent again; one without a key never is.
#[test]
fn a_504_is_sent_again_under_the_key_only_and_not_for_ever() {
    let (db, bodies) = unknown(2);
    assert_eq!(db.txn_keyed("pay-1", |tx| tx.delete(NotePath)).unwrap().replayed, Some(true));
    let sent = bodies.lock().unwrap().clone();
    assert_eq!(sent.len(), 3);
    assert!(sent.iter().all(|b| b == &sent[0]));

    let (db, bodies) = unknown(1);
    assert!(db.txn(|tx| tx.delete(NotePath)).unwrap_err().outcome_unknown());
    assert_eq!(bodies.lock().unwrap().len(), 1);

    let (db, bodies) = unknown(99);
    assert!(db.txn_keyed("pay-2", |tx| tx.delete(NotePath)).unwrap_err().outcome_unknown());
    assert_eq!(bodies.lock().unwrap().len(), 4, "one send and three more");
}

/// OliviaDB/oliviadb#1230: once a copy of a keyed transaction gets 504 `outcome-unknown` or no
/// answer and later resends get 503, giving up stays outcome unknown with the last refusal text.
#[test]
fn a_keyed_txn_unknown_then_503_keeps_outcome_unknown_and_names_the_refusal() {
    struct FirstThen503 {
        drop_first: bool,
        calls: Mutex<usize>,
    }
    impl Transport for FirstThen503 {
        fn send(&self, _: &str, _: &str, _: Option<&str>) -> Result<(u16, String)> {
            let mut n = self.calls.lock().unwrap();
            *n += 1;
            if *n == 1 {
                if self.drop_first {
                    return Err(oliviadb::Error::io("connection reset"));
                }
                return Ok((
                    504,
                    r#"{"type":"https://olivia-db.com/problems/outcome-unknown","status":504,"detail":"committed on this node, not confirmed by the standby","retryable":false}"#
                        .into(),
                ));
            }
            Ok((
                503,
                r#"{"type":"https://olivia-db.com/problems/unavailable","status":503,"detail":"standby behind: durable writes blocked","retryable":true}"#
                    .into(),
            ))
        }
    }
    for drop_first in [false, true] {
        let db = Db::new(Conn::Http(Box::new(FirstThen503 { drop_first, calls: Mutex::new(0) })));
        let e = db.txn_keyed("pay-1230", |tx| tx.delete(NotePath)).unwrap_err();
        assert!(e.outcome_unknown(), "drop_first={drop_first}: {e:?}");
        assert!(e.to_string().contains("standby behind: durable writes blocked"), "drop_first={drop_first} missing last refusal: {e}");
    }
}
