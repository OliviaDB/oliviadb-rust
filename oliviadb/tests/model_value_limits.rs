// SPDX-License-Identifier: Apache-2.0
//! Validating `TryFrom` and `FromStr` derived on `#[derive(oliviadb::Value)]` newtypes with
//! `#[olv(ty = "...")]` (OliviaDB/oliviadb#632), without conflicting with user-written impls on
//! plain or `no_try_from` newtypes.
#![cfg(feature = "derive")]

use oliviadb::model::{Decimal, Value, ValueError};
use std::str::FromStr;

#[derive(oliviadb::Value, Debug, PartialEq, Clone)]
#[olv(ty = "string(8)")]
struct ShortName(String);

#[derive(oliviadb::Value, Debug, PartialEq, Clone)]
#[olv(ty = "string(4 chars)")]
struct FourChars(String);

#[derive(oliviadb::Value, Debug, PartialEq, Clone)]
#[olv(ty = "bytes(4)")]
struct Tag4(Vec<u8>);

#[derive(oliviadb::Value, Debug, PartialEq, Clone)]
#[olv(ty = "decimal(5, 2)")]
struct SmallAmount(Decimal);

#[derive(oliviadb::Value, Debug, PartialEq, Clone, Copy)]
#[olv(ty = "uint8")]
struct Percent(i32);

/// A plain `#[derive(Value)]` newtype emits no `TryFrom`/`FromStr`, so a user's own impl compiles.
#[derive(oliviadb::Value, Debug, PartialEq, Clone)]
struct HandValidated(String);

impl TryFrom<String> for HandValidated {
    type Error = &'static str;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        if s.contains('@') {
            Ok(Self(s))
        } else {
            Err("missing @")
        }
    }
}

impl FromStr for HandValidated {
    type Err = &'static str;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::try_from(s.to_string())
    }
}

/// `no_try_from` keeps schema type inference and wire validation while allowing a user's own impl.
#[derive(oliviadb::Value, Debug, PartialEq, Clone)]
#[olv(ty = "string(32)", no_try_from)]
struct CustomTyped(String);

impl TryFrom<String> for CustomTyped {
    type Error = &'static str;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        if s.is_empty() {
            Err("empty")
        } else {
            Ok(Self(s))
        }
    }
}

#[derive(oliviadb::Node, Debug)]
#[olv(aggregate, model)]
struct Record {
    #[olv(key, ty = "string(12)")]
    id: String,
    #[olv(field)]
    name: ShortName,
    #[olv(field)]
    code: FourChars,
    #[olv(field)]
    tag: Tag4,
    #[olv(field)]
    amount: SmallAmount,
    #[olv(field)]
    pct: Percent,
    #[olv(field)]
    custom: CustomTyped,
}

#[test]
fn string_byte_and_char_limits_are_checked_by_try_from_from_str_and_wire() {
    assert_eq!(ShortName::SCHEMA, Some("string(8)"));
    assert_eq!(ShortName::try_from("12345678").unwrap(), ShortName("12345678".into()));
    assert_eq!(ShortName::try_from("ok".to_string()).unwrap(), ShortName("ok".into()));
    assert_eq!("abc".parse::<ShortName>().unwrap(), ShortName("abc".into()));

    // 9 ASCII bytes > 8
    let err: ValueError = ShortName::try_from("123456789").unwrap_err();
    assert!(err.to_string().contains("9") && err.to_string().contains("8"), "{err}");
    // 4 multi-byte chars = 8 UTF-8 bytes fits; 5 = 10 UTF-8 bytes fails.
    assert!(ShortName::try_from("éééé").is_ok());
    assert!(ShortName::try_from("ééééé").is_err());
    assert!(ShortName::from_wire(&serde_json::json!("123456789")).is_err());

    // `string(4 chars)` counts Unicode scalar values, not UTF-8 bytes.
    assert_eq!(FourChars::SCHEMA, Some("string(4 chars)"));
    assert_eq!("éééé".parse::<FourChars>().unwrap(), FourChars("éééé".into()));
    let err = "ééééé".parse::<FourChars>().unwrap_err();
    assert!(err.to_string().contains("5") && err.to_string().contains("4"), "{err}");
    assert!(FourChars::from_wire(&serde_json::json!("ééééé")).is_err());
}

#[test]
fn bytes_decimal_and_integer_limits_are_checked() {
    assert_eq!(Tag4::SCHEMA, Some("bytes(4)"));
    assert_eq!(Tag4::try_from(&[1u8, 2, 3, 4][..]).unwrap(), Tag4(vec![1, 2, 3, 4]));
    assert_eq!(Tag4::try_from(vec![9, 8, 7, 6]).unwrap(), Tag4(vec![9, 8, 7, 6]));
    assert!(Tag4::try_from(vec![1, 2, 3]).is_err());
    assert!(Tag4::try_from(&[1u8, 2, 3, 4, 5][..]).is_err());
    assert!(Tag4::from_wire(&serde_json::json!("010203")).is_err());

    assert_eq!(SmallAmount::SCHEMA, Some("decimal(5, 2)"));
    assert_eq!("999.99".parse::<SmallAmount>().unwrap().0, Decimal::parse("999.99").unwrap());
    assert_eq!("-999.99".parse::<SmallAmount>().unwrap().0, Decimal::parse("-999.99").unwrap());
    assert_eq!("12.3".parse::<SmallAmount>().unwrap().0, Decimal::parse("12.3").unwrap());
    assert_eq!("0.00".parse::<SmallAmount>().unwrap().0, Decimal::parse("0.00").unwrap());
    assert!(SmallAmount::try_from(Decimal::parse("1000.00").unwrap()).is_err());
    assert!(SmallAmount::try_from(Decimal::parse("12.345").unwrap()).is_err());
    assert!("not-a-number".parse::<SmallAmount>().is_err());
    assert!(SmallAmount::from_wire(&serde_json::json!("1000.00")).is_err());

    assert_eq!(Percent::SCHEMA, Some("uint8"));
    assert_eq!(Percent::try_from(0).unwrap(), Percent(0));
    assert_eq!(Percent::try_from(255).unwrap(), Percent(255));
    assert_eq!("42".parse::<Percent>().unwrap(), Percent(42));
    assert!(Percent::try_from(-1).is_err());
    assert!(Percent::try_from(256).is_err());
    assert!("300".parse::<Percent>().is_err());
    assert!(Percent::from_wire(&serde_json::json!(256)).is_err());
}

#[test]
fn user_impls_and_schema_inference_work_without_conflict() {
    assert_eq!(HandValidated::try_from("a@b".to_string()).unwrap(), HandValidated("a@b".into()));
    assert_eq!(HandValidated::try_from("nope".to_string()), Err("missing @"));
    assert_eq!("a@b".parse::<HandValidated>().unwrap(), HandValidated("a@b".into()));

    assert_eq!(CustomTyped::SCHEMA, Some("string(32)"));
    assert_eq!(CustomTyped::try_from("ok".to_string()).unwrap(), CustomTyped("ok".into()));
    assert_eq!(CustomTyped::try_from(String::new()), Err("empty"));
    assert!(CustomTyped::from_wire(&serde_json::json!("x".repeat(33))).is_err());

    let olv = oliviadb::schema::Schema::new("vals", 1).node::<Record>().olv().unwrap();
    assert!(olv.contains("name: string(8)"), "{olv}");
    assert!(olv.contains("code: string(4 chars)"), "{olv}");
    assert!(olv.contains("tag: bytes(4)"), "{olv}");
    assert!(olv.contains("amount: decimal(5, 2)"), "{olv}");
    assert!(olv.contains("pct: uint8"), "{olv}");
    assert!(olv.contains("custom: string(32)"), "{olv}");
}
