// SPDX-License-Identifier: Apache-2.0
//! `Decimal` (design `sdk-0.6`, 7.2): an exact decimal with a private arbitrary-precision
//! backing, so that the schema's widest `decimal(63, s)` is held without wrapping. No `i128`
//! is on the path; arithmetic returns `Result`; equality, order and hash are by numeric value
//! (`1.0` and `1.00` are equal and hash equally) while `Display` keeps the scale.

use num_bigint::{BigInt, Sign};
use num_traits::{ToPrimitive, Zero};
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};

/// The most digits a decimal holds: the widest `decimal(p, s)` of the schema language (63).
pub const MAX_DIGITS: usize = 63;

/// Why a decimal could not be made or computed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecimalError {
    /// Not `[-]digits[.digits]`.
    Syntax(String),
    /// More than `MAX_DIGITS` digits or a scale above it, or a scale that would drop a digit that is
    /// not zero ([`Decimal::try_scale_to`], [`Decimal::round_to`] with [`Rounding::Exact`]).
    TooWide(String),
}

impl fmt::Display for DecimalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecimalError::Syntax(t) => write!(f, "{t:?} is not a decimal number"),
            // A digit that a scale would drop is not a width problem: the text says so by itself.
            DecimalError::TooWide(t) if t.ends_with(" exactly") => f.write_str(t),
            DecimalError::TooWide(t) => write!(f, "{t} has more than {MAX_DIGITS} digits"),
        }
    }
}

impl std::error::Error for DecimalError {}

/// An exact decimal: `unscaled` times ten to the power of minus `scale`.
#[derive(Clone)]
pub struct Decimal {
    unscaled: BigInt,
    scale: u32,
}

fn digits(n: &BigInt) -> usize {
    if n.is_zero() {
        1
    } else {
        n.magnitude().to_string().len()
    }
}

fn pow10(n: u32) -> BigInt {
    BigInt::from(10u8).pow(n)
}

/// How `avg` rounds a quotient that does not end at the scale asked for; `Exact` refuses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rounding {
    /// Require an exact result and fail if rounding would discard non-zero digits.
    Exact,
    /// Round toward zero (truncate).
    Down,
    /// Round away from zero.
    Up,
    /// Round toward negative infinity.
    Floor,
    /// Round toward positive infinity.
    Ceiling,
    /// Round to nearest, with halfway values rounded away from zero.
    HalfUp,
    /// Round to nearest, with halfway values rounded to an even last digit (banker's rounding).
    HalfEven,
}

impl Decimal {
    fn checked(unscaled: BigInt, scale: u32) -> Result<Decimal, DecimalError> {
        if scale as usize > MAX_DIGITS || digits(&unscaled) > MAX_DIGITS {
            return Err(DecimalError::TooWide(format!("{} (scale {scale})", unscaled)));
        }
        Ok(Decimal { unscaled, scale })
    }

    /// `[-]digits[.digits]`: the length is checked before anything is allocated, and a value
    /// with more than `MAX_DIGITS` digits is refused. `-0.00` is zero (no negative zero).
    pub fn parse(text: &str) -> Result<Decimal, DecimalError> {
        let syntax = || DecimalError::Syntax(text.chars().take(80).collect());
        if text.len() > 2 * MAX_DIGITS + 4 {
            return Err(DecimalError::TooWide(text.chars().take(32).collect::<String>() + "..."));
        }
        let (neg, rest) = match text.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, text),
        };
        let (int, frac) = rest.split_once('.').unwrap_or((rest, ""));
        let ok = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
        if int.is_empty() || !ok(int) || !ok(frac) || (rest.contains('.') && frac.is_empty()) {
            return Err(syntax());
        }
        let all = format!("{int}{frac}");
        let mut n = BigInt::parse_bytes(all.as_bytes(), 10).ok_or_else(syntax)?;
        if neg {
            n = -n;
        }
        Decimal::checked(n, frac.len() as u32)
    }

    /// Creates an exact decimal from a 64-bit signed integer with scale 0.
    ///
    /// ```
    /// use oliviadb::v2::Decimal;
    /// let a = Decimal::parse("12.50").unwrap();
    /// let b = Decimal::from_i64(2);
    /// assert_eq!(a.try_add(&b).unwrap().to_string(), "14.50");
    /// ```
    pub fn from_i64(v: i64) -> Decimal {
        Decimal { unscaled: BigInt::from(v), scale: 0 }
    }

    /// From a sign, the decimal digits of the magnitude and the scale.
    pub fn from_digits(negative: bool, magnitude: &str, scale: u32) -> Result<Decimal, DecimalError> {
        if magnitude.is_empty() || !magnitude.bytes().all(|b| b.is_ascii_digit()) {
            return Err(DecimalError::Syntax(magnitude.chars().take(80).collect()));
        }
        if magnitude.len() > 2 * MAX_DIGITS {
            return Err(DecimalError::TooWide(magnitude.chars().take(32).collect::<String>() + "..."));
        }
        let mut n = BigInt::parse_bytes(magnitude.as_bytes(), 10).unwrap();
        if negative {
            n = -n;
        }
        Decimal::checked(n, scale)
    }

    /// Returns the number of fractional decimal places.
    pub fn scale(&self) -> u32 {
        self.scale
    }

    /// Returns `true` when this decimal equals zero (regardless of scale).
    pub fn is_zero(&self) -> bool {
        self.unscaled.is_zero()
    }

    fn aligned(&self, other: &Decimal) -> (BigInt, BigInt, u32) {
        let s = self.scale.max(other.scale);
        (&self.unscaled * pow10(s - self.scale), &other.unscaled * pow10(s - other.scale), s)
    }

    /// Adds `o` with exact arithmetic, returning [`DecimalError::TooWide`] if the result exceeds the maximum supported digit width (63 digits).
    pub fn try_add(&self, o: &Decimal) -> Result<Decimal, DecimalError> {
        let (a, b, s) = self.aligned(o);
        Decimal::checked(a + b, s)
    }

    /// Subtracts `o` with exact arithmetic, returning [`DecimalError::TooWide`] if the result exceeds the maximum supported digit width (63 digits).
    pub fn try_sub(&self, o: &Decimal) -> Result<Decimal, DecimalError> {
        let (a, b, s) = self.aligned(o);
        Decimal::checked(a - b, s)
    }

    /// Negates this decimal, returning [`DecimalError::TooWide`] on digit overflow.
    pub fn try_neg(&self) -> Result<Decimal, DecimalError> {
        Decimal::checked(-self.unscaled.clone(), self.scale)
    }

    /// The product, exact: the scales add. Returns [`DecimalError::TooWide`] if the result exceeds the
    /// maximum supported digit width (63 digits).
    ///
    /// ```
    /// use oliviadb::v2::Decimal;
    /// let price = Decimal::parse("19.99").unwrap();
    /// assert_eq!(price.try_mul(&Decimal::from_i64(3)).unwrap().to_string(), "59.97");
    /// ```
    pub fn try_mul(&self, o: &Decimal) -> Result<Decimal, DecimalError> {
        Decimal::checked(&self.unscaled * &o.unscaled, self.scale + o.scale)
    }

    /// The value at `scale`, rounded by `mode` where digits are dropped. [`Rounding::Exact`] refuses
    /// to drop a digit that is not zero, as [`try_scale_to`](Self::try_scale_to) does.
    ///
    /// ```
    /// use oliviadb::v2::{Decimal, Rounding};
    /// let net = Decimal::parse("58.023").unwrap().round_to(2, Rounding::HalfUp).unwrap();
    /// assert_eq!(net.to_string(), "58.02");
    /// ```
    pub fn round_to(&self, scale: u32, mode: Rounding) -> Result<Decimal, DecimalError> {
        if scale >= self.scale {
            return self.try_scale_to(scale);
        }
        self.quotient(1, scale, mode).unwrap_or_else(|| Err(DecimalError::TooWide(format!("{self} does not fit scale {scale} exactly"))))
    }

    /// The same value at `scale`. Raising the scale is exact; lowering it is refused when it
    /// would drop a non-zero digit (no rounding is chosen for the caller).
    pub fn try_scale_to(&self, scale: u32) -> Result<Decimal, DecimalError> {
        if scale >= self.scale {
            return Decimal::checked(&self.unscaled * pow10(scale - self.scale), scale);
        }
        let f = pow10(self.scale - scale);
        let (q, r) = (&self.unscaled / &f, &self.unscaled % &f);
        if !r.is_zero() {
            return Err(DecimalError::TooWide(format!("{self} does not fit scale {scale} exactly")));
        }
        Decimal::checked(q, scale)
    }

    /// `self / n` at `scale` places, rounded once, from the integers. `None`: `Exact` was asked and the
    /// quotient does not end there.
    pub(crate) fn quotient(&self, n: u64, scale: u32, mode: Rounding) -> Option<Result<Decimal, DecimalError>> {
        let up = scale.saturating_sub(self.scale);
        let down = self.scale.saturating_sub(scale);
        if scale as usize > MAX_DIGITS {
            return Some(Err(DecimalError::TooWide(format!("scale {scale}"))));
        }
        let num = &self.unscaled * pow10(up);
        let den = BigInt::from(n) * pow10(down);
        let (mut q, r) = (&num / &den, &num % &den);
        if !r.is_zero() {
            let negative = self.unscaled < BigInt::from(0u8);
            let twice = if negative { -&r } else { r.clone() } * 2u8;
            let odd = !(&q % BigInt::from(2u8)).is_zero();
            let away = match mode {
                Rounding::Exact => return None,
                Rounding::Down => false,
                Rounding::Up => true,
                Rounding::Floor => negative,
                Rounding::Ceiling => !negative,
                Rounding::HalfUp => twice >= den,
                Rounding::HalfEven => twice > den || (twice == den && odd),
            };
            if away {
                q += if negative { BigInt::from(-1) } else { BigInt::from(1u8) };
            }
        }
        Some(Decimal::checked(q, scale))
    }

    /// The value with trailing zeros removed: the form equality and hash use.
    fn normal(&self) -> (BigInt, u32) {
        let (mut n, mut s) = (self.unscaled.clone(), self.scale);
        let ten = BigInt::from(10u8);
        while s > 0 && !n.is_zero() && (&n % &ten).is_zero() {
            n /= &ten;
            s -= 1;
        }
        if n.is_zero() {
            s = 0;
        }
        (n, s)
    }
}

impl PartialEq for Decimal {
    fn eq(&self, o: &Decimal) -> bool {
        self.cmp(o) == Ordering::Equal
    }
}
impl Eq for Decimal {}

impl Ord for Decimal {
    fn cmp(&self, o: &Decimal) -> Ordering {
        let (a, b, _) = self.aligned(o);
        a.cmp(&b)
    }
}
impl PartialOrd for Decimal {
    fn partial_cmp(&self, o: &Decimal) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Hash for Decimal {
    fn hash<H: Hasher>(&self, h: &mut H) {
        let (n, s) = self.normal();
        n.hash(h);
        s.hash(h);
    }
}

impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mag = self.unscaled.magnitude().to_string();
        let neg = self.unscaled.sign() == Sign::Minus;
        let s = self.scale as usize;
        let padded = if mag.len() <= s { format!("{}{mag}", "0".repeat(s + 1 - mag.len())) } else { mag };
        let (i, d) = padded.split_at(padded.len() - s);
        write!(f, "{}{i}", if neg { "-" } else { "" })?;
        if s > 0 {
            write!(f, ".{d}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Decimal({self})")
    }
}

impl std::str::FromStr for Decimal {
    type Err = DecimalError;
    fn from_str(s: &str) -> Result<Decimal, DecimalError> {
        Decimal::parse(s)
    }
}

impl TryFrom<crate::dsl::Decimal> for Decimal {
    type Error = DecimalError;
    fn try_from(d: crate::dsl::Decimal) -> Result<Decimal, DecimalError> {
        Decimal::checked(BigInt::from(d.unscaled), d.scale)
    }
}

impl TryFrom<Decimal> for crate::dsl::Decimal {
    type Error = crate::error::Error;
    fn try_from(d: Decimal) -> crate::error::Result<crate::dsl::Decimal> {
        let unscaled = d.unscaled.to_i128().ok_or_else(|| crate::error::Error::Config(format!("decimal {d} does not fit in dsl::Decimal (i128)")))?;
        crate::dsl::Decimal::checked_new(unscaled, d.scale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::hash_map::DefaultHasher;

    fn d(t: &str) -> Decimal {
        Decimal::parse(t).unwrap()
    }
    fn h(x: &Decimal) -> u64 {
        let mut s = DefaultHasher::new();
        x.hash(&mut s);
        s.finish()
    }

    // Vectors written by hand: 38, 39, 50 and 63 digits are past i128 from 39 on (i128 holds 38).
    #[test]
    fn wide_values_round_trip() {
        for n in [38usize, 39, 50, 63] {
            let t = format!("9{}", "1".repeat(n - 1));
            assert_eq!(d(&t).to_string(), t);
            let neg = format!("-{t}.25");
            if n + 2 <= MAX_DIGITS {
                assert_eq!(d(&neg).to_string(), neg);
            }
        }
        assert!(matches!(Decimal::parse(&"9".repeat(64)), Err(DecimalError::TooWide(_))));
        assert!(matches!(Decimal::parse(&"9".repeat(500)), Err(DecimalError::TooWide(_))));
    }

    #[test]
    fn equal_values_at_different_scales() {
        assert_eq!(d("1.0"), d("1.00"));
        assert_eq!(h(&d("1.0")), h(&d("1.00")));
        assert_eq!(d("1.00").to_string(), "1.00");
        assert_eq!(d("0.00"), d("-0.00"));
        assert_eq!(h(&d("0.00")), h(&d("-0")));
        assert!(d("1.01") > d("1.0"));
        assert!(d("-2") < d("-1.999"));
        assert_ne!(d("10"), d("1"));
        assert_eq!(h(&d("100")), h(&d("100.000")));
    }

    #[test]
    fn arithmetic_is_checked() {
        assert_eq!(d("1.5").try_add(&d("2.25")).unwrap().to_string(), "3.75");
        assert_eq!(d("1").try_sub(&d("2.50")).unwrap().to_string(), "-1.50");
        assert_eq!(d("-0.5").try_neg().unwrap().to_string(), "0.5");
        let max = "9".repeat(63);
        assert!(d(&max).try_add(&d("1")).is_err());
        assert!(d(&max).try_add(&d("0")).is_ok());
        assert!(d(&format!("-{max}")).try_sub(&d("1")).is_err());
        assert_eq!(d("1.5").try_scale_to(3).unwrap().to_string(), "1.500");
        assert_eq!(d("1.500").try_scale_to(1).unwrap().to_string(), "1.5");
        assert!(d("1.55").try_scale_to(1).is_err());
    }

    #[test]
    fn syntax() {
        for bad in ["", ".5", "5.", "1e3", "+1", "--1", "1.2.3", "a", "1 "] {
            assert!(matches!(Decimal::parse(bad), Err(DecimalError::Syntax(_))), "{bad}");
        }
        assert_eq!(Decimal::from_i64(-7).to_string(), "-7");
        assert_eq!(Decimal::from_digits(true, "5", 3).unwrap().to_string(), "-0.005");
    }
}
