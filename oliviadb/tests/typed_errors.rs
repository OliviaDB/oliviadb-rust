// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#326: refusals as a `Refusal` enum with typed members. The problem documents are the
//! ones core `docs/write-conditions.md` ("What a refusal says") gives: 412 `condition-failed` (`phase`,
//! `condition_name`, `op_index`, `path`), 412 `precondition-failed` with `reason` `changed` (`since`,
//! `scope`), 404 `node-missing`, 409 `exists` / `unique-index` / `referenced`; `network-api.md` for
//! `not-yet-visible` (412), `gone` (410), `idempotency-conflict` (409).

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::{Error, Problem, Refusal};

fn err(status: u16, body: &str) -> Error {
    let mut p: Problem = serde_json::from_str(body).unwrap();
    p.status = status;
    Error::Api(p)
}

#[test]
fn a_failed_condition_names_the_condition_the_operation_and_the_node() {
    let e = err(
        412,
        r#"{"type":"https://olivia-db.com/problems/condition-failed","phase":"after","condition_name":"funds","op_index":1,"path":"Account/A1","condition":2,"field":"balance","op":"ge"}"#,
    );
    assert_eq!(e.refusal(), Some(Refusal::Condition { name: Some("funds"), phase: Some("after"), op_index: Some(1), path: Some("Account/A1") }));
    assert_eq!(e.op_index(), Some(1));
    assert_eq!(e.problem().unwrap().condition_index(), Some(2));
}

#[test]
fn a_changed_version_and_a_failed_check() {
    let e = err(412, r#"{"type":"https://olivia-db.com/problems/precondition-failed","reason":"changed","since":9,"scope":"aggregate","op_index":0}"#);
    assert_eq!(e.refusal(), Some(Refusal::Stale { since: Some("9"), scope: Some("aggregate"), op_index: Some(0), path: None }));
    let c = err(412, r#"{"type":"https://olivia-db.com/problems/precondition-failed","field":"status"}"#);
    assert_eq!(c.refusal(), Some(Refusal::CheckFailed { field: Some("status"), op_index: None, path: None }));
}

#[test]
fn conflicts_by_reason() {
    let t = "https://olivia-db.com/problems/conflict";
    let u = err(409, &format!(r#"{{"type":"{t}","reason":"unique-index","index":"posting_by_ref","existing":"Posting/1","path":"Posting/2","op_index":2}}"#));
    assert_eq!(u.refusal(), Some(Refusal::Unique { index: Some("posting_by_ref"), existing: Some("Posting/1"), op_index: Some(2), path: Some("Posting/2") }));
    assert_eq!(
        err(409, &format!(r#"{{"type":"{t}","reason":"exists","path":"Account/A1"}}"#)).refusal(),
        Some(Refusal::Exists { existing: None, op_index: None, path: Some("Account/A1") })
    );
    assert_eq!(
        err(409, &format!(r#"{{"type":"{t}","reason":"referenced","target":"Account/A1"}}"#)).refusal(),
        Some(Refusal::Referenced { target: Some("Account/A1"), op_index: None })
    );
    assert_eq!(err(409, r#"{"type":"https://olivia-db.com/problems/idempotency-conflict"}"#).refusal(), Some(Refusal::IdempotencyConflict));
    // a conflict that says no reason is none of these: the caller has `kind()`
    assert_eq!(err(409, &format!(r#"{{"type":"{t}"}}"#)).refusal(), None);
}

#[test]
fn the_other_statuses() {
    assert_eq!(err(412, r#"{"type":"https://olivia-db.com/problems/not-yet-visible"}"#).refusal(), Some(Refusal::NotYetVisible));
    assert_eq!(err(410, r#"{"type":"https://olivia-db.com/problems/gone"}"#).refusal(), Some(Refusal::Gone));
    assert_eq!(
        err(404, r#"{"type":"https://olivia-db.com/problems/not-found","reason":"node-missing","op_index":0,"path":"Account/A2"}"#).refusal(),
        Some(Refusal::NotFound { reason: Some("node-missing"), op_index: Some(0), path: Some("Account/A2") })
    );
    assert_eq!(
        err(403, r#"{"type":"https://olivia-db.com/problems/forbidden","grant":"update Account"}"#).refusal(),
        Some(Refusal::Forbidden { grant: Some("update Account") })
    );
    assert_eq!(err(500, "{}").refusal(), None);
    assert_eq!(Error::Closed.refusal(), None);
    // a member of an unexpected shape does not make the problem unreadable
    assert_eq!(err(404, r#"{"op_index":"x","path":3}"#).op_index(), None);
}

struct Refusing(std::sync::Mutex<usize>);

impl oliviadb::Transport for Refusing {
    fn send(&self, _: &str, _: &str, _: Option<&str>) -> oliviadb::Result<(u16, String)> {
        *self.0.lock().unwrap() += 1;
        Ok((412, r#"{"type":"https://olivia-db.com/problems/condition-failed","phase":"where","op_index":0}"#.into()))
    }
}

#[test]
fn a_failed_condition_is_not_run_again_by_txn() {
    use oliviadb::dsl::doc_fixture::NotePath;
    let t = std::sync::Arc::new(Refusing(std::sync::Mutex::new(0)));
    let db = oliviadb::dsl::Db::new(oliviadb::dsl::Conn::Http(Box::new(t.clone())));
    // each run builds other operations, so only the kind of refusal can stop the second run
    let e = db
        .txn(|tx| {
            for _ in 0..tx.attempt() {
                tx.delete(NotePath)?;
            }
            Ok(())
        })
        .unwrap_err();
    assert!(matches!(e.refusal(), Some(Refusal::Condition { .. })));
    assert_eq!(*t.0.lock().unwrap(), 1);
}
