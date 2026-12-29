// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#252 and #266: a listing of more than one page, and the count and aggregates
//! over one, on a profile without `as_of allowed`. The server answers 403 for the `as_of` a
//! continuation pins to the first page's version; the walk goes on without it (as the Java client
//! does). The answers are written here from the HTTP API's forms (`nodes`, `next`, `version`; the
//! 403 names the grant as `network-api.md` "Problem documents" shows).

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::dsl::doc_fixture::Notes;
use oliviadb::dsl::{Conn, Db};
use oliviadb::{Result, Transport};
use std::sync::{Arc, Mutex};

struct Plain {
    seen: Mutex<Vec<String>>,
    allowed: bool,
}

const NODE: &str = r#"{"type":"Note","path":"Note/1","key":{},"fields":{},"layout":"sha256:00"}"#;
const REFUSED: &str = r#"{"type":"https://olivia-db.com/problems/forbidden","title":"t","status":403,"detail":"profile app does not allow reads as of a time (consistency strong, as_of allowed)","retryable":false}"#;

impl Transport for Plain {
    fn send(&self, _: &str, path: &str, _: Option<&str>) -> Result<(u16, String)> {
        self.seen.lock().unwrap().push(path.to_string());
        if path.contains("as_of=") && !self.allowed {
            return Ok((403, REFUSED.to_string()));
        }
        let (next, version, count) = if path.contains("after=c") {
            (None, 11, 1)
        } else if path.contains("after=a") {
            (Some("c"), 9, 2)
        } else {
            (Some("a"), 7, 1)
        };
        let n = next.map(|n| format!(r#","next":"{n}""#)).unwrap_or_default();
        let body = if path.contains("count=true") {
            format!(r#"{{"count":{count}{n},"version":{version}}}"#)
        } else {
            format!(r#"{{"nodes":[{NODE}]{n},"version":{version}}}"#)
        };
        Ok((200, body))
    }
}

fn db(allowed: bool) -> (Db, Arc<Plain>) {
    let t = Arc::new(Plain { seen: Mutex::new(vec![]), allowed });
    (Db::new(Conn::Http(Box::new(t.clone()))), t)
}

/// (after, as_of) of each request.
fn asked(t: &Plain) -> Vec<(Option<String>, Option<String>)> {
    let q = |p: &str, k: &str| p.split(['?', '&']).find_map(|x| x.strip_prefix(&format!("{k}=")).map(String::from));
    t.seen.lock().unwrap().iter().map(|p| (q(p, "after"), q(p, "as_of"))).collect()
}

fn s(x: &str) -> Option<String> {
    Some(x.to_string())
}

#[test]
fn iter_goes_on_without_as_of_after_the_first_403() {
    let (db, t) = db(false);
    let n = db.list(Notes).limit(2).iter().inspect(|x| assert!(x.is_ok())).count();
    assert_eq!(n, 3);
    // Page 2 was tried at the first page's version, refused, and read again without; page 3 is not pinned.
    assert_eq!(asked(&t), vec![(None, None), (s("a"), s("7")), (s("a"), None), (s("c"), None)]);
}

#[test]
fn continue_after_goes_on_without_as_of_after_the_403() {
    let (db, _t) = db(false);
    let mut p = db.list(Notes).limit(2).send().unwrap();
    let mut n = 1;
    while let Some(more) = db.list(Notes).limit(2).continue_after(&p) {
        p = more.send().unwrap();
        n += 1;
    }
    assert_eq!(n, 3);
    // A `Page` holds no state, so each `continue_after` is tried at the page's version and read again
    // after the 403 (documented on the method): 2 requests per continued page. `iter` costs N+1.
    assert_eq!(asked(&_t), vec![(None, None), (s("a"), s("7")), (s("a"), None), (s("c"), s("9")), (s("c"), None)]);
}

#[test]
fn an_as_of_the_caller_gave_is_not_dropped() {
    let (db, _) = db(false);
    let e = db.list(Notes).as_of(oliviadb::Version(5)).iter().find_map(|x| x.err());
    assert!(e.is_some_and(|e| e.refuses_as_of()));
}

#[test]
fn a_profile_that_allows_as_of_keeps_the_snapshot() {
    let (db, t) = db(true);
    assert_eq!(db.list(Notes).iter().count(), 3);
    assert_eq!(asked(&t).iter().map(|x| x.1.clone()).collect::<Vec<_>>(), vec![None, s("7"), s("7")]);
}

#[test]
fn count_goes_on_without_as_of_after_the_403() {
    let (db, t) = db(false);
    assert_eq!(db.list(Notes).count().unwrap(), 4);
    assert_eq!(asked(&t), vec![(None, None), (s("a"), s("7")), (s("a"), None), (s("c"), None)]);
}
