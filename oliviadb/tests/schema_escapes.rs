// SPDX-License-Identifier: Apache-2.0
//! A label with a line break or a tab is written with the schema language's escapes: the emitted
//! text is one the command line reads.

use oliviadb::schema::Schema;

#[derive(oliviadb::Node)]
#[olv(aggregate)]
#[allow(dead_code)]
struct Thing {
    #[olv(key, ty = "string(4)")]
    id: String,
    #[olv(field = 1, ty = "string(8)", label = "two\nlines\tand \"quotes\" \\")]
    name: String,
}

#[test]
fn line_breaks_and_tabs_are_escaped() {
    let text = Schema::new("esc", 1).node::<Thing>().olv().unwrap();
    assert!(text.contains(r#""two\nlines\tand \"quotes\" \\""#), "{text}");
}
