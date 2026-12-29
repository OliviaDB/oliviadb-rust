// SPDX-License-Identifier: Apache-2.0
//! Client fixes of 0.5.5 (retest of 0.5.4): a `next` given to `after` as text is not encoded again
//! (OliviaDB/oliviadb#346), a patch that sets and adds one field is refused on the client (#338), the
//! watch hint names the codegen version (#311), RFC 3339 offsets (#341), and an optional field an
//! older layout lacks reads as absent (#316). Expected values follow from the contract
//! (docs/network-api.md; RFC 3339 section 5.6; the cursor encoding of spec/path-keys.md), not from
//! what this client printed.

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::dsl::doc_fixture::Notes;
use oliviadb::dsl::{CanGet, CanUpdate, Conn, Db, LayoutSource, Model, NodePath, Patch, Path, Raw, Timestamp};
use oliviadb::{Error, Result, Transport};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

struct Fake {
    seen: Mutex<Vec<String>>,
    pages: Vec<String>,
}

impl Transport for Fake {
    fn send(&self, _: &str, path: &str, _: Option<&str>) -> Result<(u16, String)> {
        let mut seen = self.seen.lock().unwrap();
        seen.push(path.to_string());
        Ok((200, self.pages[seen.len() - 1].clone()))
    }
}

fn db(pages: Vec<String>) -> (Arc<Fake>, Db) {
    let f = Arc::new(Fake { seen: Mutex::new(vec![]), pages });
    (f.clone(), Db::new(Conn::Http(Box::new(f))))
}

const NODE: &str = r#"{"type":"Note","path":"Note/1","key":{},"fields":{},"layout":"sha256:00"}"#;

#[test]
fn after_of_a_next_as_text_is_not_encoded_again() {
    // The key "S 2" has the cursor text `S%202`; two parts "a,b" and "S 2" are `a%2Cb,S%202`.
    for (next, sent) in [("S%202", "after=S%25202"), ("a%2Cb,S%202", "after=a%252Cb%2CS%25202"), ("plain", "after=plain")] {
        let first = format!(r#"{{"nodes":[{NODE}],"next":"{next}","version":7}}"#);
        let (f, db) = db(vec![first, r#"{"nodes":[],"version":7}"#.to_string()]);
        let page = db.list(Notes).limit(1).send().unwrap();
        #[allow(deprecated)]
        let text = page.next.clone().unwrap();
        db.list(Notes).limit(1).after(text.as_str()).send().unwrap();
        let seen = f.seen.lock().unwrap();
        assert!(seen[1].ends_with(sent), "{next}: {}", seen[1]);
    }
    // A text that is no cursor encoding is a key and is encoded: the key "S 2" is `S%202`.
    let (f, db) = db(vec![r#"{"nodes":[],"version":7}"#.to_string()]);
    db.list(Notes).limit(1).after("S 2").send().unwrap();
    assert!(f.seen.lock().unwrap()[0].ends_with("after=S%25202"), "{:?}", f.seen.lock().unwrap());
}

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
#[derive(Default)]
struct Both;
impl Patch for Both {
    fn body(&self) -> (Map<String, Value>, Map<String, Value>) {
        (json!({"balance": 5}).as_object().unwrap().clone(), json!({"balance": 1, "other": 2}).as_object().unwrap().clone())
    }
}
struct AcctPath;
impl NodePath for AcctPath {
    type Model = Acct;
    fn path(&self) -> Path {
        Path::root("Account").key(["a"])
    }
}
impl CanGet for AcctPath {}
impl CanUpdate for AcctPath {
    type Patch = Both;
}

#[test]
fn a_patch_that_sets_and_adds_one_field_is_refused_before_anything_is_sent() {
    let (f, db) = db(vec![]);
    let e = db.update(AcctPath, Both).send().unwrap_err();
    assert!(matches!(&e, Error::Config(m) if m.contains("balance") && m.contains("sets and adds")), "{e}");
    let e = db.txn(|t| t.update(AcctPath, Both)).unwrap_err();
    assert!(matches!(&e, Error::Config(_)), "{e}");
    assert!(f.seen.lock().unwrap().is_empty());
}

struct Watched(Path);
struct Any;
impl oliviadb::dsl::AnyModel for Any {
    fn from_any(_: &Raw) -> Result<Self> {
        Ok(Any)
    }
}
impl oliviadb::dsl::CanWatch for Watched {
    type Change = Any;
    fn watch_path(&self) -> Path {
        self.0.clone()
    }
}

#[test]
fn the_watch_hint_names_the_codegen_version_that_has_any_below_the_root() {
    let (_, db) = db(vec![]);
    let e = db.watch(Watched(Path::from_text("Customer/*/Account/%2A/Posting"))).send().err().expect("refused");
    // Core CHANGELOG 0.5.4: the pattern types (`.any()` at every level) come with `oliviadb codegen` 0.5.4.
    assert!(e.to_string().contains("0.5.4"), "{e}");
}

#[test]
fn a_timestamp_with_an_offset_is_normalised_to_utc() {
    // RFC 3339 section 5.6 (time-numoffset): 10:00 at +02:00 is 08:00Z; -05:30 adds the offset.
    let z: Timestamp = "2026-12-16T08:00:00Z".parse().unwrap();
    assert_eq!("2026-12-16T10:00:00+02:00".parse::<Timestamp>().unwrap(), z);
    assert_eq!("2026-12-16T02:30:00.000000-05:30".parse::<Timestamp>().unwrap(), "2026-12-16T08:00:00Z".parse().unwrap());
    // The day moves with the offset.
    assert_eq!("2026-12-16T01:00:00+02:00".parse::<Timestamp>().unwrap().to_string(), "2026-12-15T23:00:00.000000Z");
    for bad in ["2026-12-16T10:00:00+24:00", "2026-12-16T10:00:00+02:60", "2026-12-16T10:00:00+0200", "2026-12-16T10:00:00", "2026-12-16T10:00:00 +02:00"] {
        assert!(bad.parse::<Timestamp>().is_err(), "{bad}");
    }
}

struct Written(Vec<(u32, String, String)>);
impl LayoutSource for Written {
    fn layout_fields(&self, id: &str) -> Result<Option<oliviadb::native::LayoutFields>> {
        Ok((id == "sha256:v3").then(|| Arc::new(self.0.clone())))
    }
}

/// What code generated for version 4 declares of `Customer`: `tier` is optional and new.
struct V4;
impl Model for V4 {
    const TYPE: &'static str = "Customer";
    const LAYOUT: &'static str = "sha256:v4";
    const FIELDS: &'static [(u32, &'static str, &'static str)] = &[(1, "name", "string(80)"), (2, "tier", "string(10)")];
    const OPTIONAL: &'static [&'static str] = &["tier"];
    fn decode(r: &Raw) -> Result<Self> {
        assert_eq!(r.opt::<String>("tier")?, None);
        assert_eq!(r.field::<String>("name")?, "Ann");
        Ok(V4)
    }
    fn to_fields(&self) -> Map<String, Value> {
        Map::new()
    }
}

#[test]
fn code_of_a_newer_schema_reads_an_optional_field_a_v3_server_lacks_as_none() {
    let src = Written(vec![(1, "name".into(), "string(80)".into())]);
    let v = json!({"type": "Customer", "layout": "sha256:v3", "key": {"id": "C1"}, "fields": {"name": "Ann"}});
    V4::from_raw(&Raw { v: &v, layouts: Some(&src) }).unwrap();
}
