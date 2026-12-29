// SPDX-License-Identifier: Apache-2.0
//! `oliviadb::aio::AsyncDb` (feature `async`, OliviaDB/oliviadb#105, #104): requests on the
//! blocking pool, a listing as a `Stream`, one snapshot over the pages, and a loop that is not
//! blocked while a request waits. The server's answers are written here from the HTTP API's
//! listing form (`nodes`, `next`, `version`); the transport is a fake.
#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
#![cfg(feature = "async")]

use oliviadb::aio::AsyncDb;
use oliviadb::dsl::doc_fixture::Notes;
use oliviadb::dsl::{Conn, Db};
use oliviadb::{Error, Result, Transport};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Fake {
    seen: Mutex<Vec<String>>,
    delay: Duration,
    pages: Vec<&'static str>,
}

impl Transport for Fake {
    fn send(&self, _: &str, path: &str, _: Option<&str>) -> Result<(u16, String)> {
        let mut seen = self.seen.lock().unwrap();
        seen.push(path.to_string());
        let n = seen.len();
        drop(seen);
        std::thread::sleep(self.delay);
        Ok((200, self.pages[(n - 1).min(self.pages.len() - 1)].to_string()))
    }
}

fn db(f: &Arc<Fake>) -> AsyncDb {
    AsyncDb::new(Db::new(Conn::Http(Box::new(f.clone()))))
}

fn fake(delay_ms: u64, pages: Vec<&'static str>) -> Arc<Fake> {
    Arc::new(Fake { seen: Mutex::new(vec![]), delay: Duration::from_millis(delay_ms), pages })
}

const NODE: &str = r#"{"type":"Note","path":"Note/1","key":{},"fields":{},"layout":"sha256:00"}"#;

fn page(nodes: usize, next: Option<&str>, version: u64) -> &'static str {
    let ns = vec![NODE; nodes].join(",");
    let n = next.map(|n| format!(r#","next":"{n}""#)).unwrap_or_default();
    Box::leak(format!(r#"{{"nodes":[{ns}]{n},"version":{version}}}"#).into_boxed_str())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_listing_is_a_stream_of_every_page_at_the_first_pages_version() {
    let f = fake(0, vec![page(1, Some("a"), 7), page(2, None, 9)]);
    let mut s = db(&f).list(Notes);
    let mut n = 0;
    while let Some(r) = s.next().await {
        r.unwrap();
        n += 1;
    }
    assert_eq!(n, 3);
    let seen = f.seen.lock().unwrap().clone();
    assert!(!seen[0].contains("as_of"), "{seen:?}");
    assert!(seen[1].contains("as_of=7") && seen[1].contains("after=a"), "{seen:?}");
}

/// #118: `AsyncDb::pages` gives one item per page, each page's `next` is the checkpoint, no `as_of`
/// pins the pages, and a stored `next` given as `resume` goes on after it (the request carries
/// `after=<token>` and the page size as `limit`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pages_are_the_checkpoints_of_a_walk_that_resumes_after_a_stored_next() {
    let f = fake(0, vec![page(2, Some("a"), 7), page(1, Some("b"), 8), page(3, None, 9)]);
    let mut s = db(&f).pages(Notes, Some(2), None);
    let mut got = vec![];
    while let Some(p) = s.next().await {
        let p = p.unwrap();
        got.push((p.nodes.len(), p.cursor().map(|c| c.as_str().to_string())));
    }
    assert_eq!(got, [(2, Some("a".to_string())), (1, Some("b".to_string())), (3, None)]);
    let seen = f.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert!(seen.iter().all(|p| p.contains("limit=2") && !p.contains("as_of")), "{seen:?}");
    assert!(!seen[0].contains("after") && seen[1].contains("after=a") && seen[2].contains("after=b"), "{seen:?}");

    // After a crash: the stored "b" starts the walk, the first request already carries it.
    let f = fake(0, vec![page(3, None, 9)]);
    let mut s = db(&f).pages(Notes, None, Some("b"));
    assert_eq!(s.next().await.unwrap().unwrap().nodes.len(), 3);
    assert!(s.next().await.is_none());
    let seen = f.seen.lock().unwrap().clone();
    assert!(seen[0].contains("after=b"), "{seen:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_next_that_does_not_advance_ends_the_stream_with_an_error() {
    let f = fake(0, vec![page(1, Some("a"), 7)]);
    let mut s = db(&f).list(Notes);
    let mut last = None;
    while let Some(r) = s.next().await {
        last = Some(r);
    }
    assert!(matches!(last, Some(Err(Error::Decode(_)))), "the stream did not end with the decode error");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_request_does_not_block_the_runtime_and_requests_overlap() {
    let f = fake(300, vec![page(1, None, 7)]);
    let d = db(&f);
    let ticks = Arc::new(Mutex::new(0u32));
    let t2 = ticks.clone();
    let ticker = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(20)).await;
            *t2.lock().unwrap() += 1;
        }
    });
    let t0 = Instant::now();
    let rs = futures_join(&d).await;
    ticker.abort();
    assert!(rs.iter().all(|r| r.is_ok()));
    assert!(t0.elapsed() < Duration::from_millis(900), "five requests of 300 ms ran one after another: {:?}", t0.elapsed());
    assert!(*ticks.lock().unwrap() > 5, "the runtime was blocked");
}

async fn futures_join(d: &AsyncDb) -> Vec<Result<()>> {
    let hs: Vec<_> = (0..5)
        .map(|_| {
            let d = d.clone();
            tokio::spawn(async move { d.run(|db| db.list(Notes).send().map(|_| ())).await })
        })
        .collect();
    let mut out = vec![];
    for h in hs {
        out.push(h.await.unwrap());
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_stream_stops_its_thread() {
    let f = fake(0, (0..200).map(|i| page(1, Some(Box::leak(format!("k{i}").into_boxed_str())), 7)).collect());
    let mut s = db(&f).list(Notes);
    s.next().await.unwrap().unwrap();
    drop(s);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let n = f.seen.lock().unwrap().len();
    assert!(n < 100, "the producer went on reading after the stream was dropped: {n} pages");
}

// OliviaDB/oliviadb#105: a typed `send_async` needs a connection that is async all the way; over
// HTTP it refuses (naming the way out) instead of blocking the runtime's worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_async_over_a_blocking_connection_is_refused_not_blocked() {
    use oliviadb::dsl::doc_fixture::NotePath;
    let f = fake(0, vec![page(1, None, 1)]);
    let db = db(&f);
    let e = db.db().get(NotePath).send_async().await.err().unwrap();
    assert!(matches!(e, Error::Config(ref m) if m.contains("AsyncDb::native") && m.contains("AsyncDb::run")), "{e:?}");
    let e = db.db().list(Notes).send_async().await.err().unwrap();
    assert!(matches!(e, Error::Config(_)), "{e:?}");
    assert!(f.seen.lock().unwrap().is_empty(), "nothing was sent");
}
