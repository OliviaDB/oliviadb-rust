// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#324: a descending listing (`order=desc`), a listing from a key (`from`) and
//! `group_by` with `count` or `aggregate`. The parameters and the answer (`groups: [{key, count,
//! aggregate}]`) are those of `GET /v1/aggregates/{path}` in the server's OpenAPI description. The
//! transport is a fake.

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::dsl::doc_fixture::{Note, Notes};
use oliviadb::dsl::{Conn, Db, Field};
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

fn db(pages: Vec<&str>) -> (Db, Arc<Fake>) {
    let f = Arc::new(Fake { seen: Mutex::new(vec![]), pages: pages.into_iter().map(String::from).collect() });
    (Db::new(Conn::Http(Box::new(f.clone()))), f)
}

const QTY: Field<Note, i64> = Field::new("qty");

#[test]
fn a_listing_sends_order_and_from_and_the_next_page_keeps_them() {
    let (d, f) = db(vec![r#"{"nodes":[],"next":"k","version":3}"#, r#"{"nodes":[],"version":3}"#]);
    let pages: Vec<_> = d.list(Notes).desc().from_key("a").limit(1).pages().collect::<Result<_>>().unwrap();
    assert_eq!(pages.len(), 2);
    let seen = f.seen.lock().unwrap();
    for q in seen.iter() {
        assert!(q.contains("order=desc") && q.contains("from=a"), "{q}");
    }
    assert!(seen[1].contains("after=k"), "{}", seen[1]);
}

#[test]
fn group_by_merges_the_pages() {
    let (d, f) = db(vec![
        r#"{"count":3,"next":"x","version":5,"groups":[{"key":{"kind":"debit"},"count":2},{"key":{"kind":"fee"},"count":1}]}"#,
        r#"{"count":2,"version":5,"groups":[{"key":{"kind":"credit"},"count":1},{"key":{"kind":"debit"},"count":1}]}"#,
    ]);
    let g = d.list(Notes).limit(3).group_by(&["kind"]).unwrap();
    let got: Vec<_> = g.iter().map(|g| (g.key["kind"].as_str().unwrap().to_string(), g.count)).collect();
    assert_eq!(got, [("debit".to_string(), 3), ("fee".to_string(), 1), ("credit".to_string(), 1)]);
    let seen = f.seen.lock().unwrap();
    assert!(seen[0].contains("group_by=kind") && seen[0].contains("count=true"), "{}", seen[0]);
    assert!(seen[1].contains("after=x") && seen[1].contains("as_of=5"), "{}", seen[1]);
}

#[test]
fn group_sum_adds_exactly() {
    let (d, f) = db(vec![
        r#"{"count":3,"next":"x","version":5,"groups":[{"key":{"a":"x","b":1},"count":2,"aggregate":{"value":"7"}},{"key":{"a":"y","b":1},"count":1,"aggregate":{"value":null}}]}"#,
        r#"{"count":1,"version":5,"groups":[{"key":{"a":"x","b":1},"count":1,"aggregate":{"value":"5"}}]}"#,
    ]);
    let g = d.list(Notes).group_sum(&["a", "b"], QTY).unwrap();
    assert_eq!((g[0].count, g[0].sum), (3, Some(12)));
    assert_eq!((g[1].count, g[1].sum), (1, None));
    let seen = f.seen.lock().unwrap();
    assert!(seen[0].contains("group_by=a%2Cb") || seen[0].contains("group_by=a,b"), "{}", seen[0]);
    assert!(seen[0].contains("aggregate=sum%3Aqty") || seen[0].contains("aggregate=sum:qty"), "{}", seen[0]);
}

#[test]
fn group_fields_are_one_to_four_distinct() {
    let (d, f) = db(vec![]);
    for bad in [&[][..], &["a", "b", "c", "d", "e"], &["a", "a"]] {
        let e = d.list(Notes).group_by(bad).unwrap_err();
        assert!(matches!(e, Error::Config(_)), "{bad:?}: {e:?}");
    }
    assert!(f.seen.lock().unwrap().is_empty());
}
