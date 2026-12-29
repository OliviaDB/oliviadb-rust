// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#325: `as_of_time` sends an instant as RFC 3339 in UTC, the form the network API
//! reads for `as_of` (`network-api.md`, "Native aggregates"). The calendar cases are dates whose
//! Unix time is known from the definition of Unix time (86400 s a day, 1970-01-01T00:00:00Z = 0):
//! 951782400 is 2000-02-29T00:00:00Z (a leap day of a year divisible by 400), 4107542400 is
//! 2100-03-01T00:00:00Z (2100 is no leap year), and a time before 1970 counts back from zero.

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::dsl::doc_fixture::Notes;
use oliviadb::dsl::{rfc3339_utc, Conn, Db};
use oliviadb::{Result, Transport};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

struct Seen(Mutex<Vec<String>>);

impl Transport for Seen {
    fn send(&self, _: &str, path: &str, _: Option<&str>) -> Result<(u16, String)> {
        self.0.lock().unwrap().push(path.to_string());
        Ok((200, r#"{"nodes":[],"version":7}"#.to_string()))
    }
}

fn at(s: u64, ms: u32) -> SystemTime {
    UNIX_EPOCH + Duration::new(s, ms * 1_000_000)
}

#[test]
fn instants_as_rfc3339_in_utc_to_the_millisecond() {
    assert_eq!(rfc3339_utc(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
    assert_eq!(rfc3339_utc(at(951_782_400, 0)), "2000-02-29T00:00:00.000Z");
    assert_eq!(rfc3339_utc(at(4_107_542_400, 0)), "2100-03-01T00:00:00.000Z");
    assert_eq!(rfc3339_utc(at(86_399, 999)), "1970-01-01T23:59:59.999Z");
    // below the millisecond is cut off, not rounded up
    assert_eq!(rfc3339_utc(UNIX_EPOCH + Duration::new(1, 999_999)), "1970-01-01T00:00:01.000Z");
    // before 1970: one millisecond before the epoch, and one day before it
    assert_eq!(rfc3339_utc(UNIX_EPOCH - Duration::from_millis(1)), "1969-12-31T23:59:59.999Z");
    assert_eq!(rfc3339_utc(UNIX_EPOCH - Duration::from_secs(86_400)), "1969-12-31T00:00:00.000Z");
}

#[test]
fn a_listing_sends_the_instant() {
    let t = Arc::new(Seen(Mutex::new(vec![])));
    let db = Db::new(Conn::Http(Box::new(t.clone())));
    db.list(Notes).limit(1).as_of_time(at(951_782_400, 5)).send().unwrap();
    let p = t.0.lock().unwrap()[0].clone();
    assert!(p.contains("as_of=2000-02-29T00%3A00%3A00.005Z") || p.contains("as_of=2000-02-29T00:00:00.005Z"), "{p}");
}
