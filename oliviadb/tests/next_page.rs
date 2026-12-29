// SPDX-License-Identifier: Apache-2.0
//! `List::continue_after(&page)` (OliviaDB/oliviadb#104): the page after one is the same listing
//! after its `next`, at the first page's version; `None` after the last. The server's answers are
//! written here from the HTTP API's listing form (`nodes`, `next`, `version`).

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::dsl::doc_fixture::Notes;
use oliviadb::dsl::{Conn, Db};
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

fn page(next: Option<&str>, version: u64) -> &'static str {
    let n = next.map(|n| format!(r#","next":"{n}""#)).unwrap_or_default();
    Box::leak(format!(r#"{{"nodes":[{NODE}]{n},"version":{version}}}"#).into_boxed_str())
}

#[test]
fn the_following_page_is_read_after_next_at_the_pages_version_and_none_follows_the_last() {
    let f = Arc::new(Fake { seen: Mutex::new(vec![]), pages: vec![page(Some("a"), 7), page(Some("b"), 9), page(None, 9)] });
    let db = Db::new(Conn::Http(Box::new(f.clone())));
    let mut p = db.list(Notes).limit(1).send().unwrap();
    let mut n = 1;
    while let Some(more) = db.list(Notes).limit(1).continue_after(&p) {
        p = more.send().unwrap();
        n += 1;
    }
    assert_eq!(n, 3);
    let seen = f.seen.lock().unwrap().clone();
    assert!(!seen[0].contains("as_of"), "{seen:?}");
    assert!(seen[1].contains("after=a") && seen[1].contains("as_of=7") && seen[1].contains("limit=1"), "{seen:?}");
    // The version of the second page (9) is not the snapshot: the third read is at the page's version too.
    assert!(seen[2].contains("after=b") && seen[2].contains("as_of=9"), "{seen:?}");
    assert_eq!(seen.len(), 3, "no request after the last page");
}
