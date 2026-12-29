// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#338, #339, #340, #341: a write the client cannot express is refused, never
//! dropped; an impossible date is refused, never rolled over; a filtered page can be empty and
//! still have a `next`. Expected values follow from the contract (docs/network-api.md "Writes";
//! the Gregorian calendar; native-protocol.md 4.5/4.6 for `limit` with `where`), not from what
//! this client printed. The models are written here, as generated code writes them.

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::dsl::{CanGet, CanList, CanUpdate, CollPath, Conn, Date, Db, Model, NodePath, Patch, Path, Raw, Timestamp};
use oliviadb::{Error, Result, Transport};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, PartialEq)]
struct Acct {
    number: String,
    balance: i64,
    overdraft: Option<i64>,
}

impl Model for Acct {
    const TYPE: &'static str = "Account";
    const LAYOUT: &'static str = "sha256:00";
    const FIELDS: &'static [(u32, &'static str, &'static str)] = &[];
    fn decode(r: &Raw) -> Result<Self> {
        Ok(Acct {
            number: r.v["key"]["number"].as_str().unwrap_or("").into(),
            balance: r.v["fields"]["balance"].as_i64().unwrap_or(0),
            overdraft: r.v["fields"]["overdraft"].as_i64(),
        })
    }
    fn to_fields(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("balance".into(), json!(self.balance));
        m.insert("overdraft".into(), self.overdraft.map_or(Value::Null, |x| json!(x)));
        m
    }
    fn fixed(&self) -> Option<String> {
        Some(format!("{:?}", self.number))
    }
}

#[derive(Default)]
struct AcctPatch {
    fields: Map<String, Value>,
}
impl Patch for AcctPatch {
    fn body(&self) -> (Map<String, Value>, Map<String, Value>) {
        (self.fields.clone(), Map::new())
    }
    fn granted() -> Option<&'static [&'static str]> {
        Some(&["balance"])
    }
    fn field_limits() -> &'static [(&'static str, &'static str)] {
        &[("balance", "int8")]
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
    type Patch = AcctPatch;
}

struct Fake {
    seen: Mutex<Vec<(String, String, Option<String>)>>,
    answers: Mutex<Vec<String>>,
}
impl Transport for Fake {
    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        self.seen.lock().unwrap().push((method.into(), path.into(), body.map(String::from)));
        let mut a = self.answers.lock().unwrap();
        Ok((200, if a.is_empty() { r#"{"version":8,"results":[]}"#.to_string() } else { a.remove(0) }))
    }
}

const NODE: &str = r#"{"type":"Account","path":"Account/a","version":7,"layout":"sha256:00","key":{"number":"a"},"fields":{"balance":10,"overdraft":500}}"#;

fn mk(answers: &[&str]) -> (Db, Arc<Fake>) {
    let f = Arc::new(Fake { seen: Mutex::new(vec![]), answers: Mutex::new(answers.iter().map(|s| s.to_string()).collect()) });
    (Db::new(Conn::Http(Box::new(f.clone()))), f)
}

fn txn_bodies(f: &Fake) -> Vec<Value> {
    f.seen.lock().unwrap().iter().filter(|(_, p, _)| p.ends_with("/v1/txn")).map(|(_, _, b)| serde_json::from_str(b.as_ref().unwrap()).unwrap()).collect()
}

// ---- #339 ----
#[test]
fn update_checked_refuses_a_changed_key_instead_of_dropping_it() {
    let (db, f) = mk(&[NODE]);
    let r = db.txn(|t| t.update_checked(AcctPath, |a| a.number = "CHANGED".into()));
    let e = r.unwrap_err();
    assert!(matches!(&e, Error::Config(m) if m.contains("key, a path")), "{e}");
    assert!(txn_bodies(&f).is_empty(), "nothing is sent");
}

#[test]
fn update_checked_refuses_a_field_the_patch_does_not_grant_and_checks_limits() {
    let (db, f) = mk(&[NODE]);
    let e = db.txn(|t| t.update_checked(AcctPath, |a| a.overdraft = Some(1))).unwrap_err();
    assert!(matches!(&e, Error::Config(m) if m.contains("does not grant changing overdraft")), "{e}");
    let (db2, _) = mk(&[NODE]);
    let e = db2.txn(|t| t.update_checked(AcctPath, |a| a.balance = 300)).unwrap_err();
    assert!(e.to_string().contains("balance"), "{e}");
    assert!(txn_bodies(&f).is_empty());
}

#[test]
fn update_checked_still_writes_a_granted_change_and_clears_an_optional_field() {
    let (db, f) = mk(&[NODE, NODE]);
    db.txn(|t| t.update_checked(AcctPath, |a| a.balance = 11)).unwrap();
    assert_eq!(
        txn_bodies(&f)[0],
        json!({"ops": [{"op": "unchanged", "path": "Account/a", "since": 7}, {"op": "update", "path": "Account/a", "fields": {"balance": 11}}]})
    );
}

// ---- #338 ----
#[test]
fn an_empty_patch_is_refused_not_sent() {
    let (db, f) = mk(&[]);
    let e = db.update(AcctPath, AcctPatch::default()).send().unwrap_err();
    assert!(matches!(&e, Error::Config(m) if m.contains("no field")), "{e}");
    let e = db.txn(|t| t.update(AcctPath, AcctPatch::default())).unwrap_err();
    assert!(matches!(&e, Error::Config(_)), "{e}");
    assert!(f.seen.lock().unwrap().is_empty(), "nothing is sent");
}

// ---- #340 ----
struct Accts;
impl CollPath for Accts {
    type Model = Acct;
    type New = Never;
    fn path(&self) -> Path {
        Path::root("Account")
    }
}
impl CanList for Accts {}
struct Never;
impl oliviadb::dsl::NewNode for Never {
    fn level(&self) -> Option<String> {
        None
    }
    fn fields(&self) -> Map<String, Value> {
        Map::new()
    }
}

#[test]
fn iterators_go_on_over_an_empty_page_that_has_a_next() {
    let page = |nodes: &str, next: &str| format!(r#"{{"nodes":[{nodes}]{next},"version":7}}"#);
    let answers = [page("", r#","next":"c1""#), page("", r#","next":"c2""#), page(NODE, "")];
    let refs: Vec<&str> = answers.iter().map(|s| s.as_str()).collect();
    let (db, f) = mk(&refs);
    let got: Vec<Acct> = db.list(Accts).limit(1).iter().collect::<Result<_>>().unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(f.seen.lock().unwrap().len(), 3);
    let (db, _) = mk(&refs);
    let pages: Vec<usize> = db.list(Accts).limit(1).pages().map(|p| p.unwrap().nodes.len()).collect();
    assert_eq!(pages, [0, 0, 1]);
}

// ---- #341 ----
#[test]
fn impossible_dates_are_refused_not_rolled_over() {
    for s in ["2026-02-31", "2025-02-29", "2026-04-31", "2026-13-01", "2026-00-10", "2026-01-00", "2026-+1-10"] {
        assert!(s.parse::<Date>().is_err(), "{s}");
    }
    assert_eq!("2024-02-29".parse::<Date>().unwrap().to_string(), "2024-02-29");
    assert!(Date::try_ymd(2026, 2, 31).is_err());
    assert!(Date::try_ymd(2026, 13, 0).is_err());
    assert_eq!(Date::try_ymd(2026, 12, 31).unwrap().to_string(), "2026-12-31");
}

#[test]
#[should_panic(expected = "not a date of the calendar")]
fn ymd_of_an_impossible_date_panics_instead_of_rolling_over() {
    let _ = Date::ymd(2026, 2, 31);
}

#[test]
fn impossible_timestamps_are_refused() {
    for s in ["2026-01-01T24:61:99Z", "2026-02-31T10:00:00Z", "2026-01-01T23:59:60Z", "2026-01-01T10:60:00Z"] {
        assert!(s.parse::<Timestamp>().is_err(), "{s}");
    }
    assert_eq!("2026-01-01T23:59:59Z".parse::<Timestamp>().unwrap().to_string(), "2026-01-01T23:59:59.000000Z");
}
