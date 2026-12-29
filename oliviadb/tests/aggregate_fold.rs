// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#233: `sum`, `min` and `max` fold each page's value as the page arrives. The
//! transport makes the pages one by one and a counting allocator measures what the client holds:
//! the peak must not grow with the number of pages, and the results are the ones of the spec
//! (`spec/native-protocol.md` 4.7: the sum of the pages' sums, the least of their minimums).

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::dsl::doc_fixture::{Note, Notes};
use oliviadb::dsl::{Conn, Db, Field};
use oliviadb::{Error, Result, Transport};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let now = LIVE.fetch_add(l.size(), Ordering::SeqCst) + l.size();
        PEAK.fetch_max(now, Ordering::SeqCst);
        System.alloc(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size(), Ordering::SeqCst);
        System.dealloc(p, l)
    }
}

#[global_allocator]
static A: Counting = Counting;

/// Page `i` of `pages`, made when asked: `value(i)` is the JSON of its aggregate value.
struct Stream {
    pages: usize,
    value: fn(usize) -> String,
    fail_at: Option<usize>,
    stuck: bool,
    sent: AtomicUsize,
}

impl Transport for Stream {
    fn send(&self, _: &str, _: &str, _: Option<&str>) -> Result<(u16, String)> {
        let i = self.sent.fetch_add(1, Ordering::SeqCst);
        if self.fail_at == Some(i) {
            return Err(Error::Decode("transport failed".into()));
        }
        let next = if self.stuck {
            "\"same\"".to_string()
        } else if i + 1 < self.pages {
            format!("\"k{}\"", i + 1)
        } else {
            "null".to_string()
        };
        let v = (self.value)(i);
        Ok((200, format!(r#"{{"count":1,"scanned":1,"next":{next},"version":9,"aggregate":{{"op":"x","field":"f","value":{v},"values":1}}}}"#)))
    }
}

fn db(pages: usize, value: fn(usize) -> String) -> (Db, std::sync::Arc<Stream>) {
    let s = std::sync::Arc::new(Stream { pages, value, fail_at: None, stuck: false, sent: AtomicUsize::new(0) });
    (Db::new(Conn::Http(Box::new(s.clone()))), s)
}

const NAME: Field<Note, String> = Field::new("name");
const QTY: Field<Note, i64> = Field::new("qty");

fn qty(i: usize) -> String {
    if i.is_multiple_of(7) {
        "null".into()
    } else {
        i.to_string()
    }
}
fn text(i: usize) -> String {
    format!("\"{}{}\"", if i.is_multiple_of(2) { '\u{E000}' } else { '\u{10000}' }, i % 1000)
}

/// The allocator's counters are global: the tests that read them run one at a time.
static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The peak of the bytes held while `f` runs, above what was held before.
fn peak_of(f: impl FnOnce()) -> usize {
    let base = LIVE.load(Ordering::SeqCst);
    PEAK.store(base, Ordering::SeqCst);
    f();
    PEAK.load(Ordering::SeqCst) - base
}

#[test]
fn the_peak_does_not_grow_with_the_pages_and_the_results_are_the_same() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    for pages in [1_000usize, 30_000] {
        let want: i64 = (0..pages).filter(|i| i % 7 != 0).map(|i| i as i64).sum();
        let mut got = (None, None, None);
        let peak = peak_of(|| {
            let (d, s) = db(pages, qty);
            got.0 = d.list(Notes).sum(QTY).unwrap();
            assert_eq!(s.sent.load(Ordering::SeqCst), pages);
            got.1 = db(pages, qty).0.list(Notes).min(QTY).unwrap();
            got.2 = db(pages, qty).0.list(Notes).max(QTY).unwrap();
        });
        assert_eq!(got.0, Some(want.into()));
        assert_eq!(got.1, Some(1));
        assert_eq!(got.2, Some(pages as i64 - 1 - ((pages as i64 - 1) % 7 == 0) as i64));
        assert!(peak < 64 * 1024, "{pages} pages: peak {peak} bytes");
    }
}

#[test]
fn text_extremes_over_many_pages_follow_utf8_byte_order() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let peak = peak_of(|| {
        let min = db(20_000, text).0.list(Notes).min(NAME).unwrap();
        let max = db(20_000, text).0.list(Notes).max(NAME).unwrap();
        // U+E000 (EF 80 80) sorts before U+10000 (F0 90 80 80); by UTF-16 units it would not.
        assert_eq!(min.as_deref(), Some("\u{E000}0"));
        assert_eq!(max.as_deref(), Some("\u{10000}999"));
    });
    assert!(peak < 64 * 1024, "peak {peak} bytes");
}

#[test]
fn a_failure_in_the_middle_a_bad_page_and_a_stuck_next_are_still_errors() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let (d, s) = db(10, qty);
    let s = std::sync::Arc::new(Stream { fail_at: Some(5), pages: s.pages, value: s.value, stuck: false, sent: AtomicUsize::new(0) });
    let d2 = Db::new(Conn::Http(Box::new(s.clone())));
    drop(d);
    assert!(matches!(d2.list(Notes).sum(QTY), Err(Error::Decode(m)) if m == "transport failed"));
    assert_eq!(s.sent.load(Ordering::SeqCst), 6);
    // a wrong-typed value on page 1 is reported after the last page, so a later failure wins
    let bad = |i: usize| if i == 1 { "\"x\"".to_string() } else { "1".to_string() };
    let (d, _) = db(3, bad);
    assert!(matches!(d.list(Notes).sum(QTY), Err(Error::Decode(m)) if m.contains("bad value")));
    let late = std::sync::Arc::new(Stream { fail_at: Some(2), pages: 3, value: bad, stuck: false, sent: AtomicUsize::new(0) });
    let d = Db::new(Conn::Http(Box::new(late)));
    assert!(matches!(d.list(Notes).sum(QTY), Err(Error::Decode(m)) if m == "transport failed"));
    let stuck = std::sync::Arc::new(Stream { fail_at: None, pages: 10, value: qty, stuck: true, sent: AtomicUsize::new(0) });
    let d = Db::new(Conn::Http(Box::new(stuck.clone())));
    assert!(matches!(d.list(Notes).max(QTY), Err(Error::Decode(m)) if m.contains("did not advance")));
    assert_eq!(stuck.sent.load(Ordering::SeqCst), 2);
}
