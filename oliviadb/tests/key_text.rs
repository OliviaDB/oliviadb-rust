// SPDX-License-Identifier: Apache-2.0
//! The text of a key: `conformance/key-text.json`, the specification's cases, which the server and
//! every client read (check.sh pins the copy).

use oliviadb::v2::keytext::{encode, parse};
use serde_json::Value;

fn levels(case: &Value) -> Vec<Vec<String>> {
    serde_json::from_value(case["levels"].clone()).unwrap()
}

#[test]
fn the_shared_key_text_cases() {
    let cases: Value = serde_json::from_str(include_str!("conformance/key-text.json")).unwrap();
    assert_eq!(cases["version"], 1);
    let write = cases["write"].as_array().unwrap();
    for c in write {
        assert_eq!(encode(levels(c)), c["text"].as_str().unwrap());
    }
    for c in write.iter().chain(cases["read"].as_array().unwrap()) {
        assert_eq!(parse(c["text"].as_str().unwrap()).unwrap(), levels(c), "{}", c["text"]);
    }
    for bad in cases["refuse"].as_array().unwrap() {
        assert!(parse(bad.as_str().unwrap()).is_err(), "{bad}");
    }
}
