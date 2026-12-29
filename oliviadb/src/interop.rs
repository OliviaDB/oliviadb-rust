// SPDX-License-Identifier: Apache-2.0
//! The value types of `rust_decimal`, `chrono` and `time` (features of the same names): conversions
//! from and to [`Decimal`](crate::v2::Decimal), [`Date`](crate::model::Date) and
//! [`Timestamp`](crate::model::Timestamp), and the field types of a model they make
//! (OliviaDB/oliviadb#328).
//!
//! A conversion that would lose digits is an error; an instant keeps microseconds, the digits below
//! cut off towards the earlier one, as from [`std::time::SystemTime`].

#[cfg(any(feature = "rust_decimal", feature = "chrono", feature = "time"))]
use serde_json::Value as Json;

#[cfg(any(feature = "rust_decimal", feature = "chrono", feature = "time"))]
use crate::{model::Value, Error};

#[cfg(any(feature = "chrono", feature = "time"))]
use crate::model::{Date, Timestamp};

/// A model's field of a type that converts from and to one of this library's.
#[cfg(any(feature = "rust_decimal", feature = "chrono", feature = "time"))]
macro_rules! field {
    ($t:ty, $ours:ty, $schema:expr) => {
        impl Value for $t {
            const SCHEMA: Option<&'static str> = $schema;
            fn from_wire(v: &Json) -> Result<Self, String> {
                <$t>::try_from(<$ours as Value>::from_wire(v)?).map_err(|e: Error| e.to_string())
            }
            fn to_wire(&self) -> Json {
                <$ours>::from(*self).to_wire()
            }
        }
    };
}

#[cfg(feature = "rust_decimal")]
mod decimal {
    use super::*;
    use crate::model::Numeric;
    use crate::v2::Decimal;

    impl From<rust_decimal::Decimal> for Decimal {
        fn from(d: rust_decimal::Decimal) -> Decimal {
            d.to_string().parse().expect("29 digits and a scale of 28 at most")
        }
    }
    impl TryFrom<Decimal> for rust_decimal::Decimal {
        type Error = Error;
        fn try_from(d: Decimal) -> Result<Self, Error> {
            rust_decimal::Decimal::from_str_exact(&d.to_string()).map_err(|e| Error::Decode(format!("decimal {d} as rust_decimal: {e}")))
        }
    }
    field!(rust_decimal::Decimal, Decimal, None);
    impl Numeric for rust_decimal::Decimal {
        type Amount = rust_decimal::Decimal;
    }
    impl Numeric for Option<rust_decimal::Decimal> {
        type Amount = rust_decimal::Decimal;
    }
}

#[cfg(feature = "chrono")]
mod with_chrono {
    use super::*;
    use chrono::{DateTime, NaiveDate, TimeDelta, Utc};

    fn epoch() -> NaiveDate {
        DateTime::<Utc>::UNIX_EPOCH.date_naive()
    }

    impl From<NaiveDate> for Date {
        fn from(d: NaiveDate) -> Date {
            Date { days: d.signed_duration_since(epoch()).num_days() }
        }
    }
    impl TryFrom<Date> for NaiveDate {
        type Error = Error;
        fn try_from(d: Date) -> Result<Self, Error> {
            TimeDelta::try_days(d.days).and_then(|days| epoch().checked_add_signed(days)).ok_or_else(|| Error::Decode(format!("date {d} as chrono")))
        }
    }
    impl From<DateTime<Utc>> for Timestamp {
        fn from(t: DateTime<Utc>) -> Timestamp {
            Timestamp { micros: t.timestamp_micros() }
        }
    }
    impl TryFrom<Timestamp> for DateTime<Utc> {
        type Error = Error;
        fn try_from(t: Timestamp) -> Result<Self, Error> {
            DateTime::from_timestamp_micros(t.micros).ok_or_else(|| Error::Decode(format!("timestamp {t} as chrono")))
        }
    }
    field!(NaiveDate, Date, Some("date"));
    field!(DateTime<Utc>, Timestamp, Some("timestamp"));
}

#[cfg(feature = "time")]
mod with_time {
    use super::*;
    use time::OffsetDateTime;

    /// The Julian day of 1970-01-01.
    const EPOCH: i64 = 2_440_588;

    impl From<time::Date> for Date {
        fn from(d: time::Date) -> Date {
            Date { days: i64::from(d.to_julian_day()) - EPOCH }
        }
    }
    impl TryFrom<Date> for time::Date {
        type Error = Error;
        fn try_from(d: Date) -> Result<Self, Error> {
            let day = d.days.checked_add(EPOCH).and_then(|j| i32::try_from(j).ok());
            day.and_then(|j| time::Date::from_julian_day(j).ok()).ok_or_else(|| Error::Decode(format!("date {d} as time")))
        }
    }
    impl From<OffsetDateTime> for Timestamp {
        fn from(t: OffsetDateTime) -> Timestamp {
            Timestamp { micros: t.unix_timestamp_nanos().div_euclid(1000) as i64 }
        }
    }
    impl TryFrom<Timestamp> for OffsetDateTime {
        type Error = Error;
        fn try_from(t: Timestamp) -> Result<Self, Error> {
            OffsetDateTime::from_unix_timestamp_nanos(i128::from(t.micros) * 1000).map_err(|e| Error::Decode(format!("timestamp {t} as time: {e}")))
        }
    }
    field!(time::Date, Date, Some("date"));
    field!(OffsetDateTime, Timestamp, Some("timestamp"));
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "rust_decimal")]
    #[test]
    fn rust_decimal_keeps_every_digit_or_refuses() {
        use crate::model::Value;
        use crate::v2::Decimal;
        for text in ["0", "-5.00", "1234567890.0123456789", "79228162514264337593543950335"] {
            let theirs = rust_decimal::Decimal::from_str_exact(text).unwrap();
            assert_eq!(Decimal::from(theirs).to_string(), text);
            assert_eq!(<rust_decimal::Decimal as Value>::from_wire(&Value::to_wire(&theirs)).unwrap(), theirs);
        }
        for wide in ["79228162514264337593543950336", "0.00000000000000000000000000001"] {
            assert!(rust_decimal::Decimal::try_from(wide.parse::<Decimal>().unwrap()).is_err(), "{wide}");
        }
    }

    /// POSIX: 2000-01-01T00:00:00Z is 946684800 seconds, 10957 days, after the epoch.
    #[cfg(feature = "chrono")]
    #[test]
    fn chrono_dates_and_instants() {
        use crate::model::{Date, Timestamp, Value};
        use chrono::{DateTime, NaiveDate, Utc};
        let day = NaiveDate::from_ymd_opt(2000, 1, 1).unwrap();
        assert_eq!(Date::from(day).days, 10_957);
        assert_eq!(NaiveDate::from_wire(&Value::to_wire(&day)).unwrap(), day);
        let at = DateTime::<Utc>::from_timestamp(946_684_800, 1_999).unwrap();
        assert_eq!(Timestamp::from(at).micros, 946_684_800_000_001);
        let before = DateTime::<Utc>::from_timestamp(-1, 999_999_999).unwrap();
        assert_eq!(Timestamp::from(before).micros, -1);
        assert_eq!(DateTime::<Utc>::from_wire(&Value::to_wire(&before)).unwrap().timestamp_micros(), -1);
    }

    #[cfg(feature = "time")]
    #[test]
    fn time_dates_and_instants() {
        use crate::model::{Date, Timestamp, Value};
        use time::{Month, OffsetDateTime};
        let day = time::Date::from_calendar_date(2000, Month::January, 1).unwrap();
        assert_eq!(Date::from(day).days, 10_957);
        assert_eq!(<time::Date as Value>::from_wire(&Value::to_wire(&day)).unwrap(), day);
        let at = OffsetDateTime::from_unix_timestamp_nanos(946_684_800_000_001_999).unwrap();
        assert_eq!(Timestamp::from(at).micros, 946_684_800_000_001);
        let before = OffsetDateTime::from_unix_timestamp_nanos(-1).unwrap();
        assert_eq!(Timestamp::from(before).micros, -1);
        assert!(<OffsetDateTime as Value>::from_wire(&Value::to_wire(&before)).is_ok());
    }
}
