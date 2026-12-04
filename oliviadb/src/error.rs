// SPDX-License-Identifier: Apache-2.0
//! Errors: the server's problem documents (RFC 9457) and what can go wrong on the way.

use crate::num::Version;
use serde::Deserialize;
use std::fmt;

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
    /// A node that is not the primary names the primary when it knows it.
    #[serde(default)]
    pub primary: Option<String>,
}

impl Problem {
    /// The last part of the problem type (`conflict`, `outcome-unknown`, ...).
    pub fn short_kind(&self) -> &str {
        self.kind.rsplit('/').next().unwrap_or("")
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

/// Everything a call can fail with.
#[derive(Debug)]
pub enum Error {
    /// The server answered with an error status (after the retries the contract allows).
    Api(Problem),
    /// No node could be reached: the request was **not sent** (no connection, name not
    /// resolved, connect timeout). Safe to send again.
    Connect(String),
    /// The connection failed after the request may have been sent (reset, timeout waiting
    /// for the answer). For a write the outcome is unknown: read before sending it again.
    Io(String),
    /// The response did not have the expected shape.
    Decode(String),
    /// The client was set up wrongly (no node, an unreadable CA file, ...).
    Config(String),
    /// A node written with a layout that conflicts with the generated code's (`dsl`): another type
    /// under the same field number, or a layout the connection cannot describe.
    SchemaMismatch(String),
}

impl Error {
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

    /// Whether sending the same request again cannot apply it twice: a retryable answer
    /// (429, 503, REMEMBER's 504) or a request that was not sent.
    pub fn retryable(&self) -> bool {
        match self {
            Error::Api(p) => p.retryable,
            Error::Connect(_) => true,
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
            Error::Io(e) => write!(f, "connection failed after sending: {e}"),
            Error::Decode(e) => write!(f, "decode: {e}"),
            Error::Config(e) => write!(f, "configuration: {e}"),
            Error::SchemaMismatch(e) => write!(f, "schema mismatch: {e}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
