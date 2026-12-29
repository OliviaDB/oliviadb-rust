// SPDX-License-Identifier: Apache-2.0
//! `sum`, `min` and `max` of a listing combine the pages' answers (`spec/native-protocol.md` 4.7).
//! The answers are written here as the spec shows them; the transport is a fake. A `next` that
//! does not advance is an error that names it (the Python client's behaviour), and text `min` and
//! `max` follow the server's order, UTF-8 bytes (U+E000 sorts before U+10000).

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

fn page(op: &str, field: &str, value: &str, next: Option<&str>) -> String {
    let n = next.map_or("null".to_string(), |n| format!("\"{n}\""));
    format!(r#"{{"count":2,"scanned":2,"next":{n},"version":9,"aggregate":{{"op":"{op}","field":"{field}","value":{value},"values":1}}}}"#)
}

fn db(pages: Vec<String>) -> (Db, Arc<Fake>) {
    let f = Arc::new(Fake { seen: Mutex::new(vec![]), pages });
    (Db::new(Conn::Http(Box::new(f.clone()))), f)
}

const NAME: Field<Note, String> = Field::new("name");
const QTY: Field<Note, i64> = Field::new("qty");

#[test]
fn text_min_and_max_follow_utf8_byte_order_across_pages() {
    let bmp = "\"\u{E000}\"";
    let supplementary = "\"\u{10000}\"";
    let (d, _) = db(vec![page("min", "name", supplementary, Some("k")), page("min", "name", bmp, None)]);
    assert_eq!(d.list(Notes).min(NAME).unwrap().as_deref(), Some("\u{E000}"));
    let (d, _) = db(vec![page("max", "name", bmp, Some("k")), page("max", "name", supplementary, None)]);
    assert_eq!(d.list(Notes).max(NAME).unwrap().as_deref(), Some("\u{10000}"));
}

#[test]
fn a_next_that_does_not_advance_is_an_error_naming_it() {
    for op in ["sum", "min", "max"] {
        let same = page(op, "qty", "1", Some("k"));
        let (d, f) = db(vec![same.clone(), same.clone(), same]);
        let e = match op {
            "sum" => d.list(Notes).sum(QTY).map(|_| ()),
            "min" => d.list(Notes).min(QTY).map(|_| ()),
            _ => d.list(Notes).max(QTY).map(|_| ()),
        }
        .unwrap_err();
        assert!(matches!(&e, Error::Decode(m) if m.contains("did not advance")), "{op}: {e:?}");
        assert_eq!(f.seen.lock().unwrap().len(), 2, "{op}: stopped at the repeat");
    }
}
