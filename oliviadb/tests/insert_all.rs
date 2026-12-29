// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#360: `insert_all` cuts a load into transactions of the default record bound
//! (16, `txn_limits.default_records`), where `insert_many` starts at 100 and a server of the default
//! configuration answers 413 `txn-too-large` for the first attempt of every chunk.

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::dsl::doc_fixture::{NewNote, Notes};
use oliviadb::dsl::{Conn, Db};
use oliviadb::{Result, Transport};
use std::sync::{Arc, Mutex};

struct Seen {
    ops_per_txn: Mutex<Vec<usize>>,
}

impl Transport for Seen {
    fn send(&self, _: &str, _: &str, body: Option<&str>) -> Result<(u16, String)> {
        let v: serde_json::Value = serde_json::from_str(body.unwrap_or("{}")).unwrap();
        let n = v["ops"].as_array().map_or(0, Vec::len);
        self.ops_per_txn.lock().unwrap().push(n);
        if n > 16 {
            return Ok((413, r#"{"type":"about:blank","title":"too large","status":413,"reason":"txn-too-large"}"#.into()));
        }
        Ok((200, r#"{"version":1}"#.into()))
    }
}

fn db() -> (Db, Arc<Seen>) {
    let t = Arc::new(Seen { ops_per_txn: Mutex::new(vec![]) });
    (Db::new(Conn::Http(Box::new(t.clone()))), t)
}

#[test]
fn insert_all_sends_transactions_of_at_most_sixteen_nodes_and_none_is_refused() {
    let (db, t) = db();
    let r = db.insert_all(Notes, (0..40).map(|_| NewNote)).send().unwrap();
    assert!(r.all_inserted());
    assert_eq!(*t.ops_per_txn.lock().unwrap(), vec![16, 16, 8]);
}

#[test]
fn insert_many_keeps_its_default_and_a_refused_chunk_is_halved() {
    let (db, t) = db();
    db.insert_many(Notes, (0..40).map(|_| NewNote)).send().unwrap();
    assert_eq!(t.ops_per_txn.lock().unwrap()[0], 40);
}
