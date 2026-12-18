// SPDX-License-Identifier: Apache-2.0
//! `Reported<T>` (design `sdk-0.6`, section 8): what a write result holds when a value may
//! not be available. It is an enum and not a `Result`: an omitted or unreported value is not an
//! error, and the commit it belongs to is applied whatever it holds.

use std::fmt;

/// A value of a write's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reported<T> {
    /// The server reported it and it decoded.
    Value(T),
    /// The answer carried no per-operation results (`results_omitted`): the commit is applied.
    Omitted,
    /// The server reported it and the SDK could not decode it; the text says why.
    Undecodable(String),
    /// The protocol does not report it for this operation.
    Unreported,
}

impl<T> Reported<T> {
    /// The value, or `None` for the three cases that hold none.
    pub fn value(self) -> Option<T> {
        match self {
            Reported::Value(v) => Some(v),
            _ => None,
        }
    }

    /// A reference to the value, if there is one.
    pub fn as_value(&self) -> Option<&T> {
        match self {
            Reported::Value(v) => Some(v),
            _ => None,
        }
    }

    /// Maps the value; the other cases are kept as they are.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Reported<U> {
        match self {
            Reported::Value(v) => Reported::Value(f(v)),
            Reported::Omitted => Reported::Omitted,
            Reported::Undecodable(e) => Reported::Undecodable(e),
            Reported::Unreported => Reported::Unreported,
        }
    }
}

impl<T> fmt::Display for Reported<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reported::Value(_) => f.write_str("reported"),
            Reported::Omitted => f.write_str("results omitted by the server (the commit is applied)"),
            Reported::Undecodable(e) => write!(f, "reported but undecodable: {e}"),
            Reported::Unreported => f.write_str("not reported for this operation"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_reported_value_is_a_value() {
        assert_eq!(Reported::Value(3).value(), Some(3));
        assert_eq!(Reported::<i32>::Omitted.value(), None);
        assert_eq!(Reported::<i32>::Unreported.as_value(), None);
        assert_eq!(Reported::<i32>::Undecodable("x".into()).map(|v| v + 1), Reported::Undecodable("x".into()));
        assert_eq!(Reported::Value(1).map(|v| v + 1), Reported::Value(2));
        assert!(Reported::<i32>::Omitted.to_string().contains("applied"));
    }
}
