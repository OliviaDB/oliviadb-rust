// SPDX-License-Identifier: Apache-2.0
//! The cross-language conformance cases of the specification (OliviaDB/oliviadb#150):
//! `conformance/value-text.json`, kept here as a copy because CI has no checkout of the
//! specification (check.sh verifies the copy's SHA-256 against the specification's). The
//! expected texts were computed outside OliviaDB (Python's decimal and datetime).

use oliviadb::native::{date_text, decimal_text, timestamp_text};
use serde_json::Value;

fn cases() -> Value {
    let doc: Value = serde_json::from_str(include_str!("conformance/value-text.json")).unwrap();
    assert_eq!(doc["version"], 1, "a conformance version this client does not know");
    doc
}

#[test]
fn decimal_text_conforms() {
    for c in cases()["decimal"].as_array().unwrap() {
        let u: i128 = c["unscaled"].as_str().unwrap().parse().unwrap();
        assert_eq!(decimal_text(u, c["scale"].as_u64().unwrap() as u32), c["text"].as_str().unwrap(), "{c}");
    }
}

#[test]
fn date_text_conforms() {
    for c in cases()["date"].as_array().unwrap() {
        assert_eq!(date_text(c["days"].as_i64().unwrap()), c["text"].as_str().unwrap(), "{c}");
    }
}

#[test]
fn timestamp_text_conforms() {
    for c in cases()["timestamp"].as_array().unwrap() {
        let us: i64 = c["micros"].as_str().unwrap().parse().unwrap();
        assert_eq!(timestamp_text(us), c["text"].as_str().unwrap(), "{c}");
    }
}
