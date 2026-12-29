// SPDX-License-Identifier: Apache-2.0
//! Spec `schema.md` 6.4: the key of a one-node write is the header `Idempotency-Key`, and a write
//! under a key that got no answer may be sent again. OliviaDB/oliviadb#322. The server's answers are
//! written from the spec.

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::dsl::doc_fixture::NotePath;
use oliviadb::dsl::{Conn, Db};
use oliviadb::{Result, Transport};
use std::sync::{Arc, Mutex};

/// (method, path, key) of each request. The first answer of each test is 504, the next one the
/// stored result.
#[derive(Default)]
struct Server {
    seen: Mutex<Vec<(String, String, Option<String>)>>,
}

impl Server {
    fn answer(&self, method: &str, path: &str, key: Option<&str>) -> Result<(u16, String)> {
        let mut seen = self.seen.lock().unwrap();
        seen.push((method.into(), path.into(), key.map(String::from)));
        Ok(if key.is_some() && seen.len() == 1 {
            (504, r#"{"type":"https://olivia-db.com/problems/outcome-unknown","status":504}"#.into())
        } else {
            (200, r#"{"path":"Note/1","version":9,"replayed":true}"#.into())
        })
    }
}

impl Transport for Server {
    fn send(&self, method: &str, path: &str, _: Option<&str>) -> Result<(u16, String)> {
        self.answer(method, path, None)
    }
    fn send_keyed(&self, method: &str, path: &str, _: Option<&str>, key: &str) -> Result<(u16, String)> {
        self.answer(method, path, Some(key))
    }
}

#[test]
fn a_keyed_write_is_sent_again_under_its_key_after_an_unknown_outcome() {
    let s = Arc::new(Server::default());
    let db = Db::new(Conn::Http(Box::new(s.clone())));
    let w = db.delete(NotePath).idempotency_key("up-1").send().unwrap();
    assert_eq!(w.replayed, Some(true));
    let seen = s.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(seen.iter().all(|c| c == &("DELETE".into(), "/v1/aggregates/Note/1".into(), Some("up-1".into()))), "{seen:?}");
}

#[test]
fn a_delete_takes_a_key_and_a_write_without_one_sends_none() {
    let s = Arc::new(Server::default());
    let db = Db::new(Conn::Http(Box::new(s.clone())));
    db.delete(NotePath).send().unwrap();
    db.delete(NotePath).idempotency_key("del-1").send().unwrap();
    let keys: Vec<_> = s.seen.lock().unwrap().iter().map(|c| c.2.clone()).collect();
    assert_eq!(keys, [None, Some("del-1".into())]);
    assert!(db.delete(NotePath).idempotency_key("").send().is_err());
}
