// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#341: a checked constructor of `dsl::Decimal`. `decimal(p,s)` has a precision of 1 to 63 and
//! a scale of at most the precision (`spec/schema.md`), so no field holds more than 63 fraction digits.

use oliviadb::dsl::Decimal;
use oliviadb::v2;

#[test]
fn a_scale_no_field_has_is_refused() {
    assert_eq!(Decimal::checked_new(5, 2).unwrap().to_string(), "0.05");
    assert_eq!(Decimal::checked_new(-1, 63).unwrap(), format!("-0.{:0>63}", 1).parse().unwrap());
    for scale in [64, 150, u32::MAX] {
        assert!(Decimal::checked_new(1, scale).is_err(), "{scale}");
    }
    // Parsing a string with more than 63 fraction digits must also be refused (`spec/schema.md`).
    assert!(format!("0.{}1", "0".repeat(63)).parse::<Decimal>().is_err());
    assert!(format!("0.{}2", "0".repeat(149)).parse::<Decimal>().is_err());
    // Trailing dot without fraction digits is not a valid decimal.
    assert!("5.".parse::<Decimal>().is_err());
}

#[test]
fn dsl_and_v2_decimal_convert_both_ways() {
    let v2d = v2::Decimal::parse("-12.50").unwrap();
    let dsl_d = Decimal::try_from(v2d.clone()).unwrap();
    assert_eq!(dsl_d.to_string(), "-12.50");
    let back = v2::Decimal::try_from(dsl_d).unwrap();
    assert_eq!(back.to_string(), "-12.50");
    assert_eq!(back, v2d);
    // A v2 decimal wider than i128 (39 digits) fails conversion to dsl::Decimal cleanly.
    let wide = v2::Decimal::parse(&"9".repeat(39)).unwrap();
    assert!(Decimal::try_from(wide).is_err());
    // A legacy dsl::Decimal with an impossible scale (> 63) fails conversion to v2::Decimal cleanly.
    let bad = Decimal { unscaled: 2, scale: 150 };
    assert!(v2::Decimal::try_from(bad).is_err());
}
