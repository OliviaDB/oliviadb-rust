// SPDX-License-Identifier: Apache-2.0
//! `v2::Decimal` against the arithmetic cases of the specification:
//! `conformance/decimal-arithmetic.json` (kept here as a copy; `check.sh` pins its hash).

use oliviadb::v2::{Decimal, Rounding};

fn number(text: &serde_json::Value) -> Decimal {
    Decimal::parse(text.as_str().unwrap()).unwrap()
}

fn mode(name: &str) -> Rounding {
    match name {
        "exact" => Rounding::Exact,
        "down" => Rounding::Down,
        "up" => Rounding::Up,
        "floor" => Rounding::Floor,
        "ceiling" => Rounding::Ceiling,
        "half-up" => Rounding::HalfUp,
        "half-even" => Rounding::HalfEven,
        other => panic!("unknown mode {other}"),
    }
}

fn cases() -> serde_json::Value {
    serde_json::from_str(include_str!("conformance/decimal-arithmetic.json")).unwrap()
}

#[test]
fn multiply() {
    for case in cases()["multiply"].as_array().unwrap() {
        let product = number(&case["a"]).try_mul(&number(&case["b"])).unwrap();
        assert_eq!(product.to_string(), case["product"].as_str().unwrap(), "{case}");
    }
}

#[test]
fn round() {
    for case in cases()["round"].as_array().unwrap() {
        let scale = case["scale"].as_u64().unwrap() as u32;
        let rounded = number(&case["value"]).round_to(scale, mode(case["mode"].as_str().unwrap()));
        match case["result"].as_str() {
            Some(result) => assert_eq!(rounded.unwrap().to_string(), result, "{case}"),
            None => assert!(rounded.is_err(), "{case}"),
        }
    }
}

#[test]
fn a_product_wider_than_a_field_is_refused() {
    let wide = Decimal::parse(&"9".repeat(40)).unwrap();
    assert!(wide.try_mul(&wide).is_err());
}

#[test]
fn a_dropped_digit_is_not_called_a_width() {
    let message = Decimal::parse("1.5").unwrap().round_to(0, Rounding::Exact).unwrap_err().to_string();
    assert_eq!(message, "1.5 does not fit scale 0 exactly");
}
