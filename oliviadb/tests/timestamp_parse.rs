// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#341: `Timestamp` text and `SystemTime`. RFC 3339 section 5.6 allows `t` and
//! `z` in lower case and any number of fraction digits (`time-secfrac = "." 1*DIGIT`). Unix time
//! (86400 s a day, 1970-01-01T00:00:00Z = 0): 2000-02-29T00:00:00Z is 951782400.

use oliviadb::dsl::Timestamp;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[test]
fn lower_case_t_and_z() {
    let t: Timestamp = "2000-02-29t00:00:00z".parse().unwrap();
    assert_eq!(t.micros, 951_782_400_000_000);
}

#[test]
fn fraction_digits_past_the_sixth_are_cut_off() {
    let t: Timestamp = "2000-02-29T00:00:00.123456789Z".parse().unwrap();
    assert_eq!(t.micros, 951_782_400_123_456);
    // RFC 3339 section 5.6: `time-secfrac = "." 1*DIGIT` requires at least one digit.
    assert!("2000-02-29T00:00:00.Z".parse::<Timestamp>().is_err());
    assert!("2000-02-29T00:00:00.12x4Z".parse::<Timestamp>().is_err());
    // RFC 3339 section 5.6: `time-hour / time-minute / time-second` are 2DIGIT only (no sign).
    assert!("2026-01-01T+1:00:00Z".parse::<Timestamp>().is_err());
    assert!("2026-01-01T00:+2:00Z".parse::<Timestamp>().is_err());
    assert!("2026-01-01T00:00:+3Z".parse::<Timestamp>().is_err());
}

#[test]
fn system_time_both_ways() {
    let st = UNIX_EPOCH + Duration::new(951_782_400, 5_000);
    let t = Timestamp::from(st);
    assert_eq!(t.micros, 951_782_400_000_005);
    assert_eq!(SystemTime::from(t), st);
    let before = UNIX_EPOCH - Duration::from_micros(1_500_000);
    assert_eq!(Timestamp::from(before).micros, -1_500_000);
    assert_eq!(SystemTime::from(Timestamp { micros: -1_500_000 }), before);
    assert!(Timestamp::now().micros > 1_700_000_000_000_000);
}

/// Every SDK refuses the same texts (RFC 3339 5.6; OliviaDB/oliviadb#341).
#[test]
fn impossible_and_incomplete_times_are_refused() {
    for text in [
        "2026-12-16T24:00:00Z",
        "2026-02-31T10:00:00Z",
        "2026-12-16T10:00:00",
        "2026-12-16 10:00:00Z",
        "2026-12-16T10:00Z",
        "20261216T100000Z",
        "2026-12-16T10:00:00+24:00",
    ] {
        assert!(text.parse::<oliviadb::dsl::Timestamp>().is_err(), "{text}");
    }
}
