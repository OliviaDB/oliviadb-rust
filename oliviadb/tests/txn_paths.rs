// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#343, #347, #351, #352. Expected values follow from the contract: a path is
//! `Type/key/Type/key` (spec path-keys.md); `POST /v1/txn` is sent once per run of the closure
//! (docs/network-api.md "Writes"); a twin's `@n` is its position when the request arrives.

use oliviadb::dsl::{CanDelete, CanGet, CanUpdate, Conn, Db, Model, NodePath, Patch, Path, Raw};
use oliviadb::{Error, Result, Transport};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, PartialEq)]
struct Note {
    text: String,
}
impl Model for Note {
    const TYPE: &'static str = "Customer/Note";
    const LAYOUT: &'static str = "sha256:00";
    const FIELDS: &'static [(u32, &'static str, &'static str)] = &[];
    fn decode(r: &Raw) -> Result<Self> {
        Ok(Note { text: r.v["fields"]["text"].as_str().unwrap_or("").into() })
    }
    fn to_fields(&self) -> Map<String, Value> {
        Map::new()
    }
}

#[derive(Default)]
struct NotePatch;
impl Patch for NotePatch {
    fn body(&self) -> (Map<String, Value>, Map<String, Value>) {
        let mut f = Map::new();
        f.insert("text".into(), json!("x"));
        (f, Map::new())
    }
}

/// A note addressed by a path text, as a request body would carry it.
struct At(Path);
impl NodePath for At {
    type Model = Note;
    fn path(&self) -> Path {
        self.0.clone()
    }
}
impl CanGet for At {}
impl CanDelete for At {}
impl CanUpdate for At {
    type Patch = NotePatch;
}

struct Fake {
    seen: Mutex<Vec<(String, String)>>,
    status: u16,
}
impl Transport for Fake {
    fn send(&self, method: &str, path: &str, _body: Option<&str>) -> Result<(u16, String)> {
        self.seen.lock().unwrap().push((method.into(), path.into()));
        if self.status == 412 {
            return Ok((412, r#"{"type":"https://olivia-db.com/problems/precondition-failed","title":"precondition failed","status":412}"#.into()));
        }
        Ok((200, r#"{"version":8,"results":[]}"#.into()))
    }
}

fn mk(status: u16) -> (Db, Arc<Fake>) {
    let f = Arc::new(Fake { seen: Mutex::new(vec![]), status });
    (Db::new(Conn::Http(Box::new(f.clone()))), f)
}

#[test]
fn a_typed_path_must_name_its_type() {
    let ok = Path::from_text("Customer/C1/Note/~0001");
    ok.require_type("Customer/Note", true).unwrap();
    Path::from_text("Customer/C%201/Note").require_type("Customer/Note", false).unwrap();
    for bad in ["Posting/ACC-9,1", "Customer/C1", "Customer/C1/Note", "Customer/C1/Account/A1", ""] {
        assert!(Path::from_text(bad).require_type("Customer/Note", true).is_err(), "{bad}");
    }
    // A write through a path of another type is refused before anything is sent.
    let (db, f) = mk(200);
    let e = db.delete(At(Path::from_text("Posting/ACC-9,1"))).send().unwrap_err();
    assert!(matches!(&e, Error::Config(m) if m.contains("not the path of a node")), "{e}");
    assert!(f.seen.lock().unwrap().is_empty(), "nothing was sent");
}

#[test]
fn a_write_cannot_address_a_twin_by_position() {
    let (db, f) = mk(200);
    let by_pos = || At(Path::from_text("Customer/C1/Note/@0"));
    let e = db.delete(by_pos()).send().unwrap_err();
    assert!(matches!(&e, Error::Config(m) if m.contains("position")), "{e}");
    assert!(db.update(by_pos(), NotePatch).send().is_err());
    assert!(db.txn(|t| t.delete(by_pos())).is_err());
    assert!(f.seen.lock().unwrap().is_empty(), "nothing was sent");
    // By ordinal it is a normal delete.
    db.delete(At(Path::from_text("Customer/C1/Note/~0001"))).send().unwrap();
    assert_eq!(f.seen.lock().unwrap().len(), 1);
}

#[test]
fn retries_are_configuration_and_the_attempt_is_exposed() {
    let (db, f) = mk(412);
    let mut seen = vec![];
    let r = db.txn_with(1, |t| {
        seen.push(t.attempt());
        // A version read afresh by each run: a different request each time.
        t.unchanged_since(&At(Path::from_text("Customer/C1/Note/~0001")), oliviadb::typed::Version(t.attempt() as u64))
    });
    assert!(r.is_err());
    assert_eq!(seen, vec![1, 2]);
    assert_eq!(f.seen.lock().unwrap().len(), 2);
    // No retries: one run.
    let mut n = 0;
    let _ = db.txn_with(0, |t| {
        n += 1;
        t.unchanged_since(&At(Path::from_text("Customer/C1/Note/~0001")), oliviadb::typed::Version(1))
    });
    assert_eq!(n, 1);
}

/// OliviaDB/oliviadb#262: a closure that builds the refused request again (the version is the
/// caller's) does not send it again: one request, where it used to be `TXN_RETRIES + 1`.
#[test]
fn a_version_the_caller_gave_is_not_sent_again() {
    let (db, f) = mk(412);
    let r = db.txn(|t| t.unchanged_since(&At(Path::from_text("Customer/C1/Note/~0001")), oliviadb::typed::Version(1)));
    assert!(matches!(&r, Err(Error::Api(p)) if p.status == 412), "{r:?}");
    assert_eq!(f.seen.lock().unwrap().len(), 1);
}
