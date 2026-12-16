// SPDX-License-Identifier: Apache-2.0
//! Errors: the server's problem documents (RFC 9457) and what can go wrong on the way.

use crate::num::Version;
use serde::Deserialize;
use std::fmt;

/// A member that is text, or nothing when it is of another type: a member of an unexpected shape
/// must not make the whole problem unreadable.
fn lenient_text<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<String>, D::Error> {
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::String(s) => Some(s),
        _ => None,
    })
}

fn lenient_number<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<u64>, D::Error> {
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::Number(n) => n.as_u64(),
        serde_json::Value::String(s) => s.parse().ok(),
        _ => None,
    })
}

/// A refusal or failure as the server describes it (`application/problem+json`, RFC 9457,
/// with OliviaDB's members `retryable` and `version`).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Problem {
    /// The problem type, a URL such as `https://olivia-db.com/problems/conflict`.
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub title: String,
    /// The HTTP status (set from the response when the document leaves it out).
    #[serde(default)]
    pub status: u16,
    #[serde(default)]
    pub detail: String,
    /// The request was **not done**: the same request may succeed later (after
    /// `Retry-After`, or on the node the answer names). Nothing else is retried.
    #[serde(default)]
    pub retryable: bool,
    /// An outcome-unknown write (504): the version the write is in on the node that
    /// answered. Read before sending the write again.
    #[serde(default)]
    pub version: Option<Version>,
    /// The members only some refusals carry (see the accessors [`Problem::index`] and the
    /// others), boxed so that an [`Error`] stays small.
    #[serde(flatten, default)]
    pub members: Option<Box<Members>>,
}

/// The members of a problem that name what it is about.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Members {
    /// A node that is not the primary names the primary when it knows it.
    #[serde(default, deserialize_with = "lenient_text")]
    pub primary: Option<String>,
    /// The index a refusal names (a unique index that already holds the key, an unknown index).
    #[serde(default, deserialize_with = "lenient_text")]
    pub index: Option<String>,
    /// The node that already holds the key (a conflict on insert).
    #[serde(default, deserialize_with = "lenient_text")]
    pub existing: Option<String>,
    /// The grant that refused the request (403).
    #[serde(default, deserialize_with = "lenient_text")]
    pub grant: Option<String>,
    /// The limit that was exceeded (a listing above the grant's `limit`).
    #[serde(default, deserialize_with = "lenient_number")]
    pub limit: Option<u64>,
    /// The field a validation failure is about.
    #[serde(default, deserialize_with = "lenient_text")]
    pub field: Option<String>,
    /// The target a reference points to that does not exist, or that blocks a delete.
    #[serde(default, deserialize_with = "lenient_text")]
    pub target: Option<String>,
}

/// What kind of refusal or failure a call ended in: the cases a caller handles apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    /// 404: no such node, index entry or route.
    NotFound,
    /// 409: the node exists already, a unique index holds the key, a reference blocks the delete.
    Conflict,
    /// 412: the node changed since the version the write named (`expected_version`).
    PreconditionFailed,
    /// 403: no grant covers the request.
    Forbidden,
    /// 400 or 422: the request is not valid.
    InvalidRequest,
    /// 429 or 503: the request was not done; sending it again, later or to another node, is safe.
    Unavailable,
    /// 504 `outcome-unknown`, or a connection lost after a write was sent: the write may or may
    /// not have been applied. Read before sending it again.
    OutcomeUnknown,
    /// Anything else the server answered with.
    Other,
}

impl Problem {
    /// The last part of the problem type (`conflict`, `outcome-unknown`, ...).
    pub fn short_kind(&self) -> &str {
        self.kind.rsplit('/').next().unwrap_or("")
    }

    fn member<T>(&self, f: impl Fn(&Members) -> Option<T>) -> Option<T> {
        self.members.as_deref().and_then(f)
    }

    /// A node that is not the primary names the primary when it knows it.
    pub fn primary(&self) -> Option<&str> {
        self.members.as_deref().and_then(|m| m.primary.as_deref())
    }

    /// The index a refusal names (a unique index that already holds the key, an unknown index).
    pub fn index(&self) -> Option<&str> {
        self.members.as_deref().and_then(|m| m.index.as_deref())
    }

    /// The node that already holds the key (a conflict on insert).
    pub fn existing(&self) -> Option<&str> {
        self.members.as_deref().and_then(|m| m.existing.as_deref())
    }

    /// The grant that refused the request (403).
    pub fn grant(&self) -> Option<&str> {
        self.members.as_deref().and_then(|m| m.grant.as_deref())
    }

    /// The limit that was exceeded (a listing above the grant's `limit`).
    pub fn limit(&self) -> Option<u64> {
        self.member(|m| m.limit)
    }

    /// The field a validation failure is about.
    pub fn field(&self) -> Option<&str> {
        self.members.as_deref().and_then(|m| m.field.as_deref())
    }

    /// The target a reference points to that does not exist, or that blocks a delete.
    pub fn target(&self) -> Option<&str> {
        self.members.as_deref().and_then(|m| m.target.as_deref())
    }

    /// The kind of this problem, from its status and type.
    pub fn error_kind(&self) -> ErrorKind {
        if self.short_kind() == "outcome-unknown" || (self.status == 504 && !self.retryable) {
            return ErrorKind::OutcomeUnknown;
        }
        match self.status {
            404 => ErrorKind::NotFound,
            409 => ErrorKind::Conflict,
            412 => ErrorKind::PreconditionFailed,
            403 => ErrorKind::Forbidden,
            400 | 422 => ErrorKind::InvalidRequest,
            429 | 503 => ErrorKind::Unavailable,
            _ => ErrorKind::Other,
        }
    }

    /// A body that is not a problem document becomes one with the body as detail.
    pub(crate) fn from_response(status: u16, body: &str) -> Problem {
        let mut p: Problem = serde_json::from_str(body).unwrap_or_default();
        p.status = status;
        if p.kind.is_empty() && p.detail.is_empty() && p.title.is_empty() {
            p.kind = "about:blank".into();
            p.detail = body.to_string();
        }
        p
    }
}

/// Why a connection failed: the text of the failure, and the `std::io::Error` behind it when there
/// was one (`Error::source()` of [`Error::Connect`] and [`Error::Io`] gives it, so that a caller can
/// read its [`std::io::ErrorKind`]).
#[derive(Debug)]
pub struct Cause {
    text: String,
    io: Option<std::io::Error>,
}

impl Cause {
    /// An I/O failure, with `context` in front of its text (`"host:port"`, `"TLS handshake"`).
    pub fn io_in(context: impl fmt::Display, e: std::io::Error) -> Cause {
        Cause { text: format!("{context}: {e}"), io: Some(e) }
    }
    /// The `std::io::Error` behind this failure, when it was one.
    pub fn io_error(&self) -> Option<&std::io::Error> {
        self.io.as_ref()
    }
}

/// The text of the failure, so that code that read the string of `Connect(String)` and `Io(String)`
/// (`m.contains(..)`) still reads it.
impl std::ops::Deref for Cause {
    type Target = str;
    fn deref(&self) -> &str {
        &self.text
    }
}

impl fmt::Display for Cause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::error::Error for Cause {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.io.as_ref().map(|e| e as &(dyn std::error::Error + 'static))
    }
}

impl From<String> for Cause {
    fn from(text: String) -> Cause {
        Cause { text, io: None }
    }
}

impl From<&str> for Cause {
    fn from(text: &str) -> Cause {
        Cause { text: text.into(), io: None }
    }
}

impl From<std::io::Error> for Cause {
    fn from(e: std::io::Error) -> Cause {
        Cause { text: e.to_string(), io: Some(e) }
    }
}

/// Everything a call can fail with. New variants are not a breaking change (`#[non_exhaustive]`):
/// match with a `_` arm, or on [`Error::kind`].
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The server answered with an error status (after the retries the contract allows).
    Api(Problem),
    /// No node could be reached: the request was **not sent** (no connection, name not
    /// resolved, connect timeout). Safe to send again.
    Connect(Cause),
    /// The client was closed by the program ([`Native::close`](crate::native::Native::close)): the
    /// request was **not sent**, nothing happened. It is not an outcome-unknown error; send the
    /// request again on a new connection.
    Closed,
    /// The connection failed after the request may have been sent (reset, timeout waiting
    /// for the answer). For a write the outcome is unknown: read before sending it again.
    Io(Cause),
    /// The response did not have the expected shape.
    Decode(String),
    /// The client was set up wrongly (no node, an unreadable CA file, ...).
    Config(String),
    /// A node written with a layout that conflicts with the generated code's (`dsl`): another type
    /// under the same field number, or a layout the connection cannot describe.
    SchemaMismatch(String),
}

impl Error {
    /// A failure to connect (nothing was sent).
    pub fn connect(c: impl Into<Cause>) -> Error {
        Error::Connect(c.into())
    }
    /// A failure after the request may have been sent.
    pub fn io(c: impl Into<Cause>) -> Error {
        Error::Io(c.into())
    }

    /// Whether this is the 403 of a read as of a version (or time) on a profile that does not say
    /// `as_of allowed`: the read can be made again without `as_of` and sees the current data
    /// (OliviaDB/oliviadb#252).
    pub fn refuses_as_of(&self) -> bool {
        matches!(self, Error::Api(p) if p.status == 403 && p.detail.contains("does not allow reads as of a time"))
    }

    /// The HTTP status of a refusal.
    pub fn status(&self) -> Option<u16> {
        match self {
            Error::Api(p) => Some(p.status),
            _ => None,
        }
    }

    /// The problem document of a refusal.
    pub fn problem(&self) -> Option<&Problem> {
        match self {
            Error::Api(p) => Some(p),
            _ => None,
        }
    }

    /// The kind of failure: [`ErrorKind::NotFound`] and the others for a refusal,
    /// [`ErrorKind::OutcomeUnknown`] for a write whose connection was lost after sending,
    /// [`ErrorKind::Unavailable`] for a request that was not sent. A failure of another kind
    /// (decoding, configuration) is [`ErrorKind::Other`].
    pub fn kind(&self) -> ErrorKind {
        match self {
            Error::Api(p) => p.error_kind(),
            Error::Connect(_) | Error::Closed => ErrorKind::Unavailable,
            Error::Io(_) => ErrorKind::OutcomeUnknown,
            _ => ErrorKind::Other,
        }
    }

    /// 404.
    pub fn is_not_found(&self) -> bool {
        self.kind() == ErrorKind::NotFound
    }

    /// 409.
    pub fn is_conflict(&self) -> bool {
        self.kind() == ErrorKind::Conflict
    }

    /// 412: the node changed since the version the write named.
    pub fn is_precondition_failed(&self) -> bool {
        self.kind() == ErrorKind::PreconditionFailed
    }

    /// The index the problem names (`Problem::index`).
    pub fn index(&self) -> Option<&str> {
        self.problem().and_then(|p| p.index())
    }

    /// The node that already holds the key (`Problem::existing`).
    pub fn existing(&self) -> Option<&str> {
        self.problem().and_then(|p| p.existing())
    }

    /// The grant that refused the request (`Problem::grant`).
    pub fn grant(&self) -> Option<&str> {
        self.problem().and_then(|p| p.grant())
    }

    /// The limit that was exceeded (`Problem::limit`).
    pub fn limit(&self) -> Option<u64> {
        self.problem().and_then(|p| p.limit())
    }

    /// The field the problem is about (`Problem::field`).
    pub fn field(&self) -> Option<&str> {
        self.problem().and_then(|p| p.field())
    }

    /// The reference target the problem names (`Problem::target`).
    pub fn target(&self) -> Option<&str> {
        self.problem().and_then(|p| p.target())
    }

    /// Whether sending the same request again cannot apply it twice: a retryable answer
    /// (429, 503, REMEMBER's 504) or a request that was not sent.
    pub fn retryable(&self) -> bool {
        match self {
            Error::Api(p) => p.retryable,
            Error::Connect(_) | Error::Closed => true,
            Error::Io(_) | Error::Decode(_) | Error::Config(_) | Error::SchemaMismatch(_) => false,
        }
    }

    /// A write that may or may not have been applied: 504 `outcome-unknown` (not
    /// retryable), or a connection lost after sending.
    pub fn outcome_unknown(&self) -> bool {
        match self {
            Error::Api(p) => p.status == 504 && !p.retryable,
            Error::Io(_) => true,
            _ => false,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Api(p) => write!(f, "{} {}: {}", p.status, p.short_kind(), p.detail),
            Error::Connect(e) => write!(f, "not sent: {e}"),
            Error::Closed => f.write_str("not sent: the client was closed"),
            Error::Io(e) => write!(f, "connection failed after sending: {e}"),
            Error::Decode(e) => write!(f, "decode: {e}"),
            Error::Config(e) => write!(f, "configuration: {e}"),
            Error::SchemaMismatch(e) => write!(f, "schema mismatch: {e}"),
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}: {}", self.status, self.short_kind(), self.detail)
    }
}

impl std::error::Error for Problem {}

impl std::error::Error for Error {
    /// The server's problem document of an [`Error::Api`], so that `anyhow` and `eyre` reports
    /// show the chain. The variants of a failure on the way give their [`Cause`], whose source is the
    /// `std::io::Error` behind it when there was one.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Api(p) => Some(p as &(dyn std::error::Error + 'static)),
            Error::Connect(c) | Error::Io(c) => Some(c as &(dyn std::error::Error + 'static)),
            _ => None,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error as _;

    #[test]
    fn an_api_error_has_the_problem_as_its_source() {
        // OliviaDB/oliviadb#108: an error report (anyhow, eyre) walks `source()`.
        let p = Problem::from_response(409, r#"{"type":"https://olivia-db.com/problems/conflict","detail":"exists"}"#);
        let e = Error::Api(p);
        let src = e.source().expect("a source");
        assert_eq!(src.to_string(), "409 conflict: exists");
        assert!(Error::Closed.source().is_none());
    }
}
