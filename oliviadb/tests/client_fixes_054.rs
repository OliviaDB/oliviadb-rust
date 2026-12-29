// SPDX-License-Identifier: Apache-2.0
//! Client fixes of 0.5.4, against a fake HTTP transport that answers in the HTTP API's listing
//! form: two conditions on one field (OliviaDB/oliviadb#316), a page's `next` given back to
//! `after` without a second encoding (#346), and a version that is never defaulted to 0 (#349).

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::dsl::doc_fixture::Notes;
use oliviadb::dsl::{Cmp, Conn, Db, Where};
use oliviadb::{Result, Transport};
use std::sync::{Arc, Mutex};

struct Fake {
    seen: Mutex<Vec<String>>,
    pages: Vec<&'static str>,
}

impl Transport for Fake {
    fn send(&self, _: &str, path: &str, _: Option<&str>) -> Result<(u16, String)> {
        let mut seen = self.seen.lock().unwrap();
        seen.push(path.to_string());
        Ok((200, self.pages[seen.len() - 1].to_string()))
    }
}

const NODE: &str = r#"{"type":"Note","path":"Note/1","key":{},"fields":{},"layout":"sha256:00"}"#;

fn db(pages: Vec<&'static str>) -> (Arc<Fake>, Db) {
    let f = Arc::new(Fake { seen: Mutex::new(vec![]), pages });
    (f.clone(), Db::new(Conn::Http(Box::new(f))))
}

#[test]
fn two_conditions_on_one_field_are_both_sent() {
    let w = Where::default().with("posted", Cmp::Ge, &10i64).with("posted", Cmp::Le, &20i64).with("kind", Cmp::Eq, &"a".to_string());
    let v: serde_json::Value = serde_json::from_str(&w.text()).unwrap();
    assert_eq!(v, serde_json::json!({"posted": {"ge": 10, "le": 20}, "kind": "a"}));
    // One comparison alone is as before: Eq the plain value, another the operator object.
    let w = Where::default().with("posted", Cmp::Le, &20i64);
    assert_eq!(serde_json::from_str::<serde_json::Value>(&w.text()).unwrap(), serde_json::json!({"posted": {"le": 20}}));
    // The same comparison twice: the later value.
    let w = Where::default().with("posted", Cmp::Ge, &1i64).with("posted", Cmp::Ge, &2i64);
    assert_eq!(serde_json::from_str::<serde_json::Value>(&w.text()).unwrap(), serde_json::json!({"posted": {"ge": 2}}));
}

#[test]
fn a_pages_next_is_given_to_after_as_it_is() {
    let first = format!(r#"{{"nodes":[{NODE}],"next":"S%202","version":7}}"#);
    let (f, db) = db(vec![Box::leak(first.into_boxed_str()), r#"{"nodes":[],"version":7}"#]);
    let page = db.list(Notes).limit(1).send().unwrap();
    let next = page.cursor().expect("a next page");
    db.list(Notes).limit(1).after(next).send().unwrap();
    let seen = f.seen.lock().unwrap();
    // The next text is `S%202` (the key "S 2" encoded); the query carries it once more as one
    // parameter's value, so `S%25202` is right and `S%2525202` is the double encoding.
    assert!(seen[1].ends_with("after=S%25202"), "{}", seen[1]);
}

#[test]
fn a_count_over_pages_reads_them_at_the_version_the_server_gave_also_as_a_string() {
    let (f, db) = db(vec![r#"{"count":1,"next":"a","version":"117792531332923392"}"#, r#"{"count":2,"version":"117792531332923392"}"#]);
    assert_eq!(db.list(Notes).limit(1).count().unwrap(), 3);
    let seen = f.seen.lock().unwrap();
    assert!(seen[1].contains("as_of=117792531332923392"), "{}", seen[1]);
}

#[test]
fn a_count_page_without_a_version_is_an_error_not_version_0() {
    let (f, db) = db(vec![r#"{"count":1,"next":"a"}"#, r#"{"count":2}"#]);
    let e = db.list(Notes).limit(1).count().expect_err("no version to continue at");
    assert!(e.to_string().contains("version"), "{e}");
    assert_eq!(f.seen.lock().unwrap().len(), 1, "no second page read as of 0");
}

/// What `Customer::any().accounts().any()` of generated code names, by hand.
struct Watched(oliviadb::dsl::Path);
struct Any;
impl oliviadb::dsl::AnyModel for Any {
    fn from_any(_: &oliviadb::dsl::Raw) -> Result<Self> {
        Ok(Any)
    }
}
impl oliviadb::dsl::CanWatch for Watched {
    type Change = Any;
    fn watch_path(&self) -> oliviadb::dsl::Path {
        self.0.clone()
    }
}

#[test]
fn a_watch_of_a_key_star_encoded_as_a_literal_is_refused_and_a_wildcard_level_is_not() {
    use oliviadb::dsl::Path;
    // Refs OliviaDB/oliviadb#311: `.account("*")` encodes to `%2A`, a path no grant names; the
    // server accepted the watch and nothing arrived.
    let (f, db) = db(vec![r#"{"changes":[],"position":"p"}"#]);
    let e = db.watch(Watched(Path::from_text("Customer/*/Account/%2A/Posting"))).send().err().expect("refused");
    assert!(e.to_string().contains("pattern"), "{e}");
    assert!(f.seen.lock().unwrap().is_empty(), "nothing was sent");
    db.watch(Watched(Path::root("Customer").level("*").child("Account").level("*").child("Posting"))).send().unwrap();
    assert!(
        f.seen.lock().unwrap()[0].contains("Customer/*/Account/*/Posting") || f.seen.lock().unwrap()[0].contains("Customer%2F"),
        "{:?}",
        f.seen.lock().unwrap()
    );
}
