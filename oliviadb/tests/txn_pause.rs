// SPDX-License-Identifier: Apache-2.0
//! Spec `sdk-dsl.md` 3, OliviaDB/oliviadb#351: before the k-th further run after a 412 the
//! transaction function waits 1 ms to min(20 * 2^(k-1), 200) ms, so writers of one record do not
//! push each other out.

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::dsl::doc_fixture::NotePath;
use oliviadb::dsl::{Conn, Db};
use oliviadb::{Result, Transport};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// One record whose version the commit checks, each request taking 1 to 2 ms.
#[derive(Default)]
struct Record(Mutex<(u64, u64)>);

impl Record {
    fn answer(&self, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        let mut state = self.0.lock().unwrap();
        state.1 += 1;
        let jitter = Duration::from_micros(1000 + state.1 * 397 % 1000);
        drop(state);
        std::thread::sleep(jitter);
        let mut state = self.0.lock().unwrap();
        let version = state.0 + 1;
        if !path.ends_with("/v1/txn") {
            return Ok((200, format!(r#"{{"type":"Note","path":"Note[1]","version":{version},"layout":"sha256:00"}}"#)));
        }
        let sent: serde_json::Value = serde_json::from_str(body.unwrap()).unwrap();
        if sent["ops"][0]["since"] != version {
            return Ok((412, r#"{"type":"https://olivia-db.com/problems/precondition-failed","status":412}"#.into()));
        }
        state.0 += 1;
        Ok((200, format!(r#"{{"version":{},"results":[{{"op":"delete"}}]}}"#, version + 1)))
    }
}

impl Transport for Record {
    fn send(&self, _: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        self.answer(path, body)
    }
    fn send_idempotent(&self, _: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        self.answer(path, body)
    }
}

// 4 writers and 3 further runs: a run fails only when another writer committed between its read and its commit,
// so 4 writers cannot run out, however late a loaded machine wakes them.
#[test]
fn writers_of_one_record_all_finish_within_the_default_retries() {
    for _ in 0..5 {
        let record = Arc::new(Record::default());
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    let db = Db::new(Conn::Http(Box::new(record.clone())));
                    db.txn(|t| {
                        t.read(NotePath)?;
                        t.delete(NotePath)
                    })
                    .expect("within the default retries");
                });
            }
        });
        assert_eq!(record.0.lock().unwrap().0, 4);
    }
}
