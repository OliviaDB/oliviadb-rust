// SPDX-License-Identifier: Apache-2.0
//! What the parsers of dates, timestamps and decimals take and refuse (OliviaDB/oliviadb#341):
//! `conformance/value-parse.json` of the specification, kept here as a copy (check.sh verifies the
//! copy's SHA-256 against the specification's). The expected numbers were computed with Python's
//! datetime and decimal.

use oliviadb::dsl::{Date, Decimal, Timestamp};
use serde_json::Value;

fn cases(kind: &str, list: &str) -> Vec<Value> {
    let doc: Value = serde_json::from_str(include_str!("conformance/value-parse.json")).unwrap();
    assert_eq!(doc["version"], 1, "a conformance version this client does not know");
    let cases = doc[kind][list].as_array().unwrap().clone();
    assert!(!cases.is_empty(), "{kind} {list}");
    cases
}

fn text(c: &Value) -> &str {
    c["text"].as_str().unwrap_or_else(|| c.as_str().unwrap())
}

#[test]
fn dates_parse_as_the_table_says() {
    for c in cases("date", "accept") {
        assert_eq!(text(&c).parse::<Date>().unwrap().days, c["days"].as_i64().unwrap(), "{c}");
    }
    for c in cases("date", "refuse") {
        assert!(text(&c).parse::<Date>().is_err(), "{c}");
    }
}

#[test]
fn timestamps_parse_as_the_table_says() {
    for c in cases("timestamp", "accept") {
        assert_eq!(text(&c).parse::<Timestamp>().unwrap().micros.to_string(), c["micros"].as_str().unwrap(), "{c}");
    }
    for c in cases("timestamp", "refuse") {
        assert!(text(&c).parse::<Timestamp>().is_err(), "{c}");
    }
}

#[test]
fn both_decimal_types_parse_as_the_table_says() {
    for c in cases("decimal", "accept") {
        let (u, s): (i128, u32) = (c["unscaled"].as_str().unwrap().parse().unwrap(), c["scale"].as_u64().unwrap() as u32);
        let d: Decimal = text(&c).parse().unwrap();
        assert_eq!((d.unscaled, d.scale), (u, s), "{c}");
        // The v2 type shows the value it read at the scale it read.
        assert_eq!(oliviadb::v2::Decimal::parse(text(&c)).unwrap().to_string(), text(&c), "{c}");
    }
    for c in cases("decimal", "refuse") {
        assert!(text(&c).parse::<Decimal>().is_err(), "{c}");
        assert!(oliviadb::v2::Decimal::parse(text(&c)).is_err(), "{c}");
    }
}
