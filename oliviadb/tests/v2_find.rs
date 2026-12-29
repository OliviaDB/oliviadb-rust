// SPDX-License-Identifier: Apache-2.0
//! `v2::Find` (OliviaDB/oliviadb#114): the question is the fields and their values; the answer
//! of `GET /v1/find` (a lookup's, shape of `spec/native-protocol.md`) reads into the model.

use oliviadb::v2::{Find, WireError};
use serde_json::{json, Value};

fn root(v: &Value) -> Result<String, WireError> {
    v["key"]["id"].as_str().map(String::from).ok_or_else(|| WireError("id".into()))
}

#[test]
fn a_find_reads_hits_with_and_without_a_root() {
    let f = Find::new("Customer/Card", &["pan"], vec!["4111".into()], root);
    assert_eq!((f.type_path(), f.by(), f.key()), ("Customer/Card", &["pan"][..], &["4111".to_string()][..]));
    let a = f
        .answer(&json!({"index": "card_by_pan", "version": "7", "next": "ab",
            "results": [{"path": "Customer/C1/Card/1", "record": "Customer/C1", "root": {"key": {"id": "C1"}, "fields": {}}},
                        {"path": "Customer/C2/Card/1", "record": "Customer/C2"}]}))
        .unwrap();
    assert_eq!(a.index, "card_by_pan");
    assert_eq!(a.next.as_deref(), Some("ab"));
    assert_eq!((a.hits[0].root.as_deref(), a.hits[1].root.as_deref()), (Some("C1"), None));
    assert_eq!(a.hits[1].path, "Customer/C2/Card/1");
    assert!(f.answer(&json!({"index": "x"})).unwrap_err().to_string().contains("results"));
}

#[test]
fn a_find_reads_canonical_v2_shape() {
    // OliviaDB/oliviadb#565, server shape.rs (GET /v1/find/<type>?shape=v2): items[] with node.
    let f = Find::new("Customer/Card", &["pan"], vec!["4111".into()], root);
    let a = f
        .answer(&json!({"index": "card_by_pan", "version": "7", "next": "ab",
            "items": [{"path": "Customer/C1/Card/1", "record": "Customer/C1", "node": {"key": {"id": "C1"}, "fields": {}}},
                      {"path": "Customer/C2/Card/1", "record": "Customer/C2"}]}))
        .unwrap();
    assert_eq!(a.index, "card_by_pan");
    assert_eq!(a.next.as_deref(), Some("ab"));
    assert_eq!((a.hits[0].root.as_deref(), a.hits[1].root.as_deref()), (Some("C1"), None));
    assert_eq!(a.hits[1].path, "Customer/C2/Card/1");
}
