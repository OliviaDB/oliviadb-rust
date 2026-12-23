// SPDX-License-Identifier: Apache-2.0
//! Percent escapes that are not UTF-8 are refused in a reference's key parts (OliviaDB/oliviadb#572).

use oliviadb::dsl::Ref;
use oliviadb::v2::{self, Wire};

struct Note;

#[test]
fn escapes_that_are_not_utf8_are_refused() {
    for text in ["C1/%E2%28", "C1/%C3", "bad%zz"] {
        assert!(Ref::<Note>::new(text).key_parts().is_empty(), "{text}");
        assert!(<v2::Ref<Note> as Wire>::from_wire(&serde_json::json!(text)).is_err(), "{text}");
    }
    assert_eq!(Ref::<Note>::new("M%201,x/%C3%A9").key_parts(), ["M 1", "x", "\u{e9}"]);
    assert!(<v2::Ref<Note> as Wire>::from_wire(&serde_json::json!("M%201,x/c%2C1")).is_ok());
}
