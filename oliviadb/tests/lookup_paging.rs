// SPDX-License-Identifier: Apache-2.0
//! `lookup` on an index that is not unique returns every hit: the server answers a page and a
//! `next` cursor (`spec/native-protocol.md` 4.5), and the client follows it instead of dropping
//! it (OliviaDB/oliviadb#306: 150 hits came back as 100). The answers are written here as the
//! spec shows them; the transport is a fake.

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::dsl::doc_fixture::Note;
use oliviadb::dsl::{Conn, Db, Many};
use oliviadb::{Error, Result, Transport};
use std::sync::{Arc, Mutex};

struct Fake {
    seen: Mutex<Vec<String>>,
    pages: Vec<String>,
}

impl Transport for Fake {
    fn send(&self, _: &str, path: &str, _: Option<&str>) -> Result<(u16, String)> {
        let mut seen = self.seen.lock().unwrap();
        seen.push(path.to_string());
        Ok((200, self.pages[(seen.len() - 1).min(self.pages.len() - 1)].clone()))
    }
}

fn page(from: u32, n: u32, next: Option<&str>) -> String {
    let hits: Vec<String> = (from..from + n).map(|i| format!(r#"{{"path":"C/{i}","record":"C/{i}"}}"#)).collect();
    let next = next.map_or("null".to_string(), |n| format!("\"{n}\""));
    format!(r#"{{"index":"by_branch","results":[{}],"next":{next},"version":9}}"#, hits.join(","))
}

fn db(pages: Vec<String>) -> (Db, Arc<Fake>) {
    let f = Arc::new(Fake { seen: Mutex::new(vec![]), pages });
    (Db::new(Conn::Http(Box::new(f.clone()))), f)
}

#[test]
fn a_lookup_follows_next_to_the_last_page() {
    let (d, f) = db(vec![page(0, 100, Some("k100")), page(100, 50, None)]);
    let hits = d.lookup(Many::<Note>::new("by_branch", vec!["B1".into()])).send().unwrap();
    assert_eq!(hits.len(), 150);
    assert_eq!(hits[149].path, "C/149");
    let seen = f.seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(!seen[0].contains("after=") && seen[1].contains("after=k100"), "{seen:?}");
}

#[test]
fn a_next_that_does_not_advance_is_an_error_not_a_loop() {
    let (d, f) = db(vec![page(0, 1, Some("k")), page(1, 1, Some("k"))]);
    let e = d.lookup(Many::<Note>::new("by_branch", vec!["B1".into()])).send().err().expect("an error");
    assert!(matches!(&e, Error::Decode(m) if m.contains("same next cursor")), "{e:?}");
    assert_eq!(f.seen.lock().unwrap().len(), 2);
}

/// OliviaDB/oliviadb#262: a range bound is a typed value (`Date::ymd(..)`, an integer), not only text.
#[test]
fn a_range_bound_can_be_a_date_or_a_number() {
    use oliviadb::dsl::Date;
    let (d, f) = db(vec![page(0, 1, None)]);
    d.lookup(Many::<Note>::new("by_day", vec!["B1".into()])).from(Date::ymd(2026, 3, 1)).to(Date::ymd(2026, 3, 31)).page().unwrap();
    let seen = f.seen.lock().unwrap();
    assert!(seen[0].contains("from=2026-03-01") && seen[0].contains("to=2026-03-31"), "{seen:?}");
}
