// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#356: `Written::outcome` is the typed form of the `results[].op` words of
//! `POST /v1/txn` (`insert`, `update`, `delete`, `unchanged`, `check`; `docs/network-api.md`).

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::dsl::doc_fixture::NotePath;
use oliviadb::dsl::{Conn, Db, Outcome};
use oliviadb::{Result, Transport};

struct Answer(&'static str);

impl Transport for Answer {
    fn send(&self, _: &str, _: &str, _: Option<&str>) -> Result<(u16, String)> {
        Ok((200, self.0.to_string()))
    }
}

fn written(answer: &'static str) -> oliviadb::dsl::Written {
    Db::new(Conn::Http(Box::new(Answer(answer)))).txn(|t| t.delete(NotePath)).unwrap()
}

#[test]
fn one_operation_has_an_outcome() {
    let w = written(r#"{"version":3,"results":[{"op":"insert"}]}"#);
    assert_eq!(w.outcome(), Some(Outcome::Inserted));
    assert_eq!(w.outcomes(), vec![Some(Outcome::Inserted)]);
}

#[test]
fn several_operations_have_outcomes_and_no_single_one() {
    let w = written(r#"{"version":3,"results":[{"op":"update"},{"op":"delete"},{"op":"check"},{"op":"unchanged"}]}"#);
    assert_eq!(w.outcome(), None);
    assert_eq!(w.outcomes(), vec![Some(Outcome::Updated), Some(Outcome::Deleted), Some(Outcome::Checked), Some(Outcome::Unchanged)]);
}

#[test]
fn an_unknown_word_is_none_and_stays_in_ops() {
    let w = written(r#"{"version":3,"results":[{"op":"frobnicate"}]}"#);
    assert_eq!(w.outcome(), None);
    assert_eq!(w.op(), Some("frobnicate"));
}

/// OliviaDB/oliviadb#569: the single-write routes answer `{"path", "version"}` or `{"deleted", ...}`
/// without `results[].op`; the outcome is the operation the client sent.
#[test]
fn a_single_insert_and_delete_have_the_outcome_of_what_was_sent() {
    use oliviadb::dsl::doc_fixture::{NewNote, Notes};
    let db = Db::new(Conn::Http(Box::new(Answer(r#"{"path":"Note/N1","version":"117811899016740864"}"#))));
    let w = db.insert(Notes, NewNote).send().unwrap();
    assert_eq!(w.outcome(), Some(Outcome::Inserted));
    assert_eq!(w.outcomes(), vec![Some(Outcome::Inserted)]);
    assert_eq!(w.ops, ["insert"]);
    assert_eq!(w.path.as_deref(), Some("Note/N1"));
    let db = Db::new(Conn::Http(Box::new(Answer(r#"{"path":"Note/1","deleted":1,"version":"117811899016740865"}"#))));
    let w = db.delete(NotePath).send().unwrap();
    assert_eq!(w.outcome(), Some(Outcome::Deleted));
}
