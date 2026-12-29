// SPDX-License-Identifier: Apache-2.0
//! Errors: the server's problem documents (RFC 9457) and what can go wrong on the way.

use crate::num::Version;
use serde::Deserialize;
use serde_json::Value;
use std::fmt;

pub(crate) const EMPTY_KEY: &str = "a key part is not empty";
pub(crate) const NOT_A_CURSOR: &str =
    "this text is not a cursor of this listing: it is of another listing, index, bounds, order or condition, or it was changed";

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

/// A member that is text or a number (a version, `since`), kept as text.
fn lenient_scalar<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<String>, D::Error> {
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::String(s) => Some(s),
        serde_json::Value::Number(n) => Some(n.to_string()),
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
    /// Short, human-readable summary of the problem type (RFC 9457 `title`).
    #[serde(default)]
    pub title: String,
    /// The HTTP status (set from the response when the document leaves it out).
    #[serde(default)]
    pub status: u16,
    /// Human-readable explanation specific to this occurrence of the problem (RFC 9457 `detail`).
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
    /// The place in the transaction's `ops` of the operation the problem is about (a single write is
    /// operation 0; OliviaDB/oliviadb#326).
    #[serde(default, deserialize_with = "lenient_number")]
    pub op_index: Option<u64>,
    /// The node the problem is about.
    #[serde(default, deserialize_with = "lenient_text")]
    pub path: Option<String>,
    /// The handle of the write the problem is about.
    #[serde(default, deserialize_with = "lenient_text")]
    pub txn_id: Option<String>,
    /// What the problem is, in a word, where its status says too little (`node-missing`,
    /// `parent-missing`, `exists`, `unique-index`, `referenced`, `alias`, `changed`).
    #[serde(default, deserialize_with = "lenient_text")]
    pub reason: Option<String>,
    /// `where` or `after`: which condition list of the operation failed.
    #[serde(default, deserialize_with = "lenient_text")]
    pub phase: Option<String>,
    /// The name the caller gave the condition that failed.
    #[serde(default, deserialize_with = "lenient_text")]
    pub condition_name: Option<String>,
    /// The place, in its `where` or `after` list (`phase`), of the condition that failed.
    #[serde(default, deserialize_with = "lenient_number", rename = "condition")]
    pub condition_index: Option<u64>,
    /// The version an `if_version` guard named (`reason` `changed`).
    #[serde(default, deserialize_with = "lenient_scalar")]
    pub since: Option<String>,
    /// The position of a change stream the problem is about (`stream-paused`: where to resume;
    /// `position-expired`: the one refused).
    #[serde(default, deserialize_with = "lenient_text")]
    pub position: Option<String>,
    /// The oldest position the server accepts (`position-expired`; spec `native-protocol.md` 4).
    #[serde(default, deserialize_with = "lenient_text")]
    pub oldest_position: Option<String>,
    /// `node` or `aggregate`: what the version guard covered.
    #[serde(default, deserialize_with = "lenient_text")]
    pub scope: Option<String>,
    /// The condition of the request that did not hold, filled by the version 2 handle
    /// ([`Error::failed`]).
    #[serde(skip)]
    pub failed: Option<Value>,
    /// The refused condition is one the schema declares (asked for with `require`).
    #[serde(default)]
    pub declared: Value,
    /// Every `exists` and `unique-index` conflict of the transaction.
    #[serde(default)]
    pub conflicts: Value,
    /// The revision a state write named (409, version conflict).
    #[serde(default, deserialize_with = "lenient_number")]
    pub expected_revision: Option<u64>,
    /// The revision the document has (409, version conflict of a state write).
    #[serde(default, deserialize_with = "lenient_number")]
    pub actual_revision: Option<u64>,
}

/// One conflict of a refused transaction ([`Problem::conflicts`]; spec `native-protocol.md` 4.11).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct Conflict {
    /// The place of the operation in the transaction.
    #[serde(default, deserialize_with = "lenient_number")]
    pub op_index: Option<u64>,
    /// `exists` or `unique-index`.
    #[serde(default, deserialize_with = "lenient_text")]
    pub reason: Option<String>,
    /// The node the operation writes.
    #[serde(default, deserialize_with = "lenient_text")]
    pub path: Option<String>,
    /// The node that holds the key.
    #[serde(default, deserialize_with = "lenient_text")]
    pub existing: Option<String>,
    /// The unique index, for `unique-index`.
    #[serde(default, deserialize_with = "lenient_text")]
    pub index: Option<String>,
}

/// Why a write was refused, by the problem's type and `reason` (OliviaDB/oliviadb#326). Match on it
/// with [`Error::refusal`]; an answer that is none of these gives `None` (use [`Error::kind`]).
/// The members borrow from the problem.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Refusal<'a> {
    /// 412 `condition-failed`: a `where` or `after` of the operation did not hold.
    Condition {
        /// Optional name of the failed condition.
        name: Option<&'a str>,
        /// Condition phase (`"where"` or `"after"`).
        phase: Option<&'a str>,
        /// Zero-based index of the failed operation in the transaction.
        op_index: Option<u64>,
        /// Canonical path of the node that failed the condition.
        path: Option<&'a str>,
    },
    /// 412 `precondition-failed`, reason `changed`: the node (or with scope `aggregate` its subtree)
    /// changed since the version `since`.
    Stale {
        /// Version named by the failed guard.
        since: Option<&'a str>,
        /// Scope covered by the guard (`"node"` or `"aggregate"`).
        scope: Option<&'a str>,
        /// Zero-based index of the failed operation in the transaction.
        op_index: Option<u64>,
        /// Canonical path of the changed node.
        path: Option<&'a str>,
    },
    /// 412 `precondition-failed` of a `check` or an `unchanged` that names a field.
    CheckFailed {
        /// Name of the field whose check did not hold.
        field: Option<&'a str>,
        /// Zero-based index of the failed operation in the transaction.
        op_index: Option<u64>,
        /// Canonical path of the checked node.
        path: Option<&'a str>,
    },
    /// 412 `not-yet-visible`: the `as_of` is still to come; ask again once it has passed.
    NotYetVisible,
    /// 410: the version is older than the history kept.
    Gone,
    /// 409, reason `exists`: a node with this key is there already.
    Exists {
        /// Canonical path of the existing node holding the key.
        existing: Option<&'a str>,
        /// Zero-based index of the conflicting operation in the transaction.
        op_index: Option<u64>,
        /// Canonical path of the node the operation attempted to insert.
        path: Option<&'a str>,
    },
    /// 409, reason `unique-index`: a unique index holds the key; `path` is the node written, `existing`
    /// the node that holds the key (spec native-protocol.md 4.11).
    Unique {
        /// Name of the unique index that rejected the write.
        index: Option<&'a str>,
        /// Canonical path of the node already holding the index key.
        existing: Option<&'a str>,
        /// Zero-based index of the conflicting operation in the transaction.
        op_index: Option<u64>,
        /// Canonical path of the node being written.
        path: Option<&'a str>,
    },
    /// 409, reason `referenced`: a reference blocks the delete.
    Referenced {
        /// Canonical path of the referencing node or target blocking the delete.
        target: Option<&'a str>,
        /// Zero-based index of the blocked delete operation in the transaction.
        op_index: Option<u64>,
    },
    /// 409 `idempotency-conflict`: the key was used with another request.
    IdempotencyConflict,
    /// 404: the node (`reason` `node-missing`) or its parent (`parent-missing`) is not there.
    NotFound {
        /// Server reason token (`"node-missing"` or `"parent-missing"`).
        reason: Option<&'a str>,
        /// Zero-based index of the operation that missed a node.
        op_index: Option<u64>,
        /// Canonical path of the missing node or parent.
        path: Option<&'a str>,
    },
    /// 403: no grant covers the request.
    Forbidden {
        /// Name of the grant that refused the request, if reported.
        grant: Option<&'a str>,
    },
    /// 413 `txn-too-large`.
    TooLarge {
        /// Server limit that was exceeded, if reported.
        limit: Option<u64>,
    },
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
    /// 401: the credential does not authenticate. Sending it again fails again.
    Unauthenticated,
    /// 403: no grant covers the request.
    Forbidden,
    /// 413: the request or the transaction is larger than allowed; nothing was written.
    TooLarge,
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

    /// On a version conflict of a state write: the revision the write named.
    pub fn expected_revision(&self) -> Option<u64> {
        self.member(|m| m.expected_revision)
    }

    /// On a version conflict of a state write: the revision the document has.
    pub fn actual_revision(&self) -> Option<u64> {
        self.member(|m| m.actual_revision)
    }

    /// The field a validation failure is about.
    pub fn field(&self) -> Option<&str> {
        self.members.as_deref().and_then(|m| m.field.as_deref())
    }

    /// The target a reference points to that does not exist, or that blocks a delete.
    pub fn target(&self) -> Option<&str> {
        self.members.as_deref().and_then(|m| m.target.as_deref())
    }

    /// The place of the refused operation in a transaction (`op_index`), when the problem names one.
    pub fn op_index(&self) -> Option<usize> {
        self.member(|m| m.op_index).and_then(|n| usize::try_from(n).ok())
    }

    /// The node the problem is about.
    pub fn path(&self) -> Option<&str> {
        self.members.as_deref().and_then(|m| m.path.as_deref())
    }

    /// Why the server refused, in its stable word (`reason`; a word this client does not know is
    /// returned as it is). Branch on the problem type and this, never on the detail.
    pub fn reason(&self) -> Option<&str> {
        self.members.as_deref().and_then(|m| m.reason.as_deref())
    }

    /// `where` or `after`: which condition list failed (412 `condition-failed`).
    pub fn phase(&self) -> Option<&str> {
        self.members.as_deref().and_then(|m| m.phase.as_deref())
    }

    /// The name the caller gave the condition that failed.
    pub fn condition_name(&self) -> Option<&str> {
        self.members.as_deref().and_then(|m| m.condition_name.as_deref())
    }

    /// The place, in its `where` or `after` list ([`Problem::phase`]), of the condition that failed.
    pub fn condition_index(&self) -> Option<u64> {
        self.member(|m| m.condition_index)
    }

    /// The version an `if_version` guard named (412 `changed`).
    pub fn since(&self) -> Option<&str> {
        self.members.as_deref().and_then(|m| m.since.as_deref())
    }

    /// What the version guard covered: `node` or `aggregate`.
    pub fn scope(&self) -> Option<&str> {
        self.members.as_deref().and_then(|m| m.scope.as_deref())
    }

    /// Every `exists` and `unique-index` conflict of the refused transaction, in the order of its
    /// operations, at most 32; empty when the server does not send them (capability
    /// `errors.conflicts`). The problem's own `index` and `existing` are those of the first.
    pub fn conflicts(&self) -> Vec<Conflict> {
        let list = self.members.as_deref().and_then(|m| m.conflicts.as_array());
        list.map_or_else(Vec::new, |l| l.iter().filter_map(|c| serde_json::from_value(c.clone()).ok()).collect())
    }

    /// Whether the condition that did not hold is one the schema declares (asked for with `require`).
    pub fn declared(&self) -> bool {
        self.members.as_deref().is_some_and(|m| m.declared == Value::Bool(true))
    }

    /// Why the write was refused, when the status, type and `reason` say it ([`Refusal`]).
    pub fn refusal(&self) -> Option<Refusal<'_>> {
        let (op_index, path) = (self.member(|m| m.op_index), self.path());
        let reason = self.reason();
        Some(match (self.status, self.short_kind(), reason) {
            (412, "condition-failed", _) => Refusal::Condition { name: self.condition_name(), phase: self.phase(), op_index, path },
            (412, "not-yet-visible", _) => Refusal::NotYetVisible,
            (412, _, Some("changed")) => Refusal::Stale { since: self.since(), scope: self.scope(), op_index, path },
            (412, _, _) => Refusal::CheckFailed { field: self.field(), op_index, path },
            (410, _, _) => Refusal::Gone,
            (409, "idempotency-conflict", _) => Refusal::IdempotencyConflict,
            (409, _, Some("exists")) => Refusal::Exists { existing: self.existing(), op_index, path },
            (409, _, Some("unique-index")) => Refusal::Unique { index: self.index(), existing: self.existing(), op_index, path },
            (409, _, Some("referenced")) => Refusal::Referenced { target: self.target(), op_index },
            (404, _, _) => Refusal::NotFound { reason, op_index, path },
            (403, _, _) => Refusal::Forbidden { grant: self.grant() },
            (413, "txn-too-large", _) => Refusal::TooLarge { limit: self.limit() },
            _ => return None,
        })
    }

    /// The kind of this problem, from its status and type.
    pub fn error_kind(&self) -> ErrorKind {
        if self.short_kind() == "outcome-unknown" || self.status == 504 {
            return ErrorKind::OutcomeUnknown;
        }
        match self.status {
            404 => ErrorKind::NotFound,
            409 => ErrorKind::Conflict,
            412 => ErrorKind::PreconditionFailed,
            401 => ErrorKind::Unauthenticated,
            403 => ErrorKind::Forbidden,
            413 => ErrorKind::TooLarge,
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
    txn_id: Option<String>,
    io: Option<std::io::Error>,
}

impl Cause {
    /// An I/O failure, with `context` in front of its text (`"host:port"`, `"TLS handshake"`).
    pub fn io_in(context: impl fmt::Display, e: std::io::Error) -> Cause {
        Cause { text: format!("{context}: {e}"), io: Some(e), txn_id: None }
    }
    /// A failure of the connection that the same request would meet again (spec
    /// `transport-errors.md`): a certificate, or a peer that does not speak TLS (or does, to a
    /// plain connection).
    pub(crate) fn final_failure(&self) -> bool {
        let inner = self.io.as_ref().and_then(|e| e.get_ref());
        #[cfg(feature = "tls")]
        let tls = {
            use rustls::Error as T;
            matches!(
                inner.and_then(|e| e.downcast_ref::<T>()),
                Some(T::InvalidCertificate(_) | T::InvalidMessage(_) | T::PeerIncompatible(_) | T::NoApplicationProtocol)
            )
        };
        #[cfg(not(feature = "tls"))]
        let tls = false;
        tls || inner.is_some_and(|e| e.is::<TlsAlert>())
    }
    /// More text after the failure's own.
    #[cfg(feature = "tls")]
    pub(crate) fn append(&mut self, more: &str) {
        self.text.push_str(more);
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
        Cause { text, io: None, txn_id: None }
    }
}

impl From<&str> for Cause {
    fn from(text: &str) -> Cause {
        Cause { text: text.into(), io: None, txn_id: None }
    }
}

impl From<std::io::Error> for Cause {
    fn from(e: std::io::Error) -> Cause {
        Cause { text: e.to_string(), io: Some(e), txn_id: None }
    }
}

/// The peer of a plain connection answered with a TLS alert.
#[derive(Debug)]
pub(crate) struct TlsAlert;

impl fmt::Display for TlsAlert {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the peer answered with a TLS alert (is this a TLS port? use connect_tls)")
    }
}

impl std::error::Error for TlsAlert {}

/// Everything a call can fail with. New variants are not a breaking change (`#[non_exhaustive]`):
/// match with a `_` arm, or on [`Error::kind`].
///
/// ```
/// use oliviadb::{Error, ErrorKind, Problem};
///
/// let err = Error::Api(Problem {
///     kind: "https://olivia-db.com/problems/conflict".into(),
///     status: 409,
///     title: "Conflict".into(),
///     ..Default::default()
/// });
/// assert_eq!(err.kind(), ErrorKind::Conflict);
/// ```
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
    /// The server is older than the call needs; nothing was written.
    NotSupported(String),
    /// The token function ([`TokenSource`](crate::TokenSource)) gave no token: the request was
    /// **not sent**.
    Token(Cause),
    /// [`model`](crate::model): a collection the read did not fetch, or a receipt of a transaction
    /// that has not committed.
    NotLoaded(String),
    /// [`model`](crate::model): a node under a guard of a read, save, update or delete changed.
    ConcurrentUpdate(Box<Problem>),
    /// [`model`](crate::model): this value was not read by this handle, or is older than a write of it.
    StaleEntity(String),
    /// [`model`](crate::model): a read after a write of the same run.
    ReadAfterWrite(String),
    /// [`model`](crate::model): a second `save` or `update` of one node in one run.
    DuplicateWrite(String),
    /// [`model`](crate::model): no answer came, also not to the same request under the same key:
    /// `txn_result(key)` says what happened.
    OutcomeUnknown {
        /// Idempotency key supplied for the ambiguous transaction, if any.
        key: Option<String>,
        /// Underlying transport or timeout error.
        cause: Box<Error>,
    },
    /// [`model`](crate::model): the work under this key has committed and was not run. After a restart
    /// this is the success path.
    AlreadyCommitted {
        /// Idempotency key whose stored commit result was found.
        key: String,
        /// Stored commit version and receipts returned by the server.
        result: Box<crate::model::TxnResult>,
    },
    /// [`model`](crate::model): the server refused a write or a read for what the data are.
    Refused(Box<crate::model::Refusal>),
}

/// A change stream's position is older than the changes the server keeps (spec `sdk-dsl.md` 8):
/// the changes after it are gone, so read the current data again and open a new stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PositionExpired<'a> {
    /// The position that was refused.
    pub position: Option<&'a str>,
    /// The oldest one the server accepts (`None` from a server older than 0.7).
    pub oldest_position: Option<&'a str>,
}

impl Error {
    /// This error as [`PositionExpired`], the named error of a change stream that fell behind
    /// the history the server keeps.
    pub fn position_expired(&self) -> Option<PositionExpired<'_>> {
        match self {
            Error::Api(p) if p.status == 410 => {
                let m = p.members.as_deref()?;
                (m.reason.as_deref() == Some("position-expired"))
                    .then_some(PositionExpired { position: m.position.as_deref(), oldest_position: m.oldest_position.as_deref() })
            }
            _ => None,
        }
    }

    /// The transaction handle of a write whose outcome is unknown (capability `txn.id`):
    /// `outcome(txn_id)` says what became of it.
    pub fn txn_id(&self) -> Option<&str> {
        match self {
            Error::Io(c) => c.txn_id.as_deref(),
            Error::Api(p) => p.members.as_deref()?.txn_id.as_deref(),
            _ => None,
        }
    }

    /// This error with the handle of the write, when its outcome is unknown.
    pub(crate) fn carrying(mut self, handle: Option<&str>) -> Error {
        let Some(h) = handle else { return self };
        match &mut self {
            Error::Io(c) => c.txn_id = Some(h.to_string()),
            Error::Api(p) if p.error_kind() == ErrorKind::OutcomeUnknown => {
                p.members.get_or_insert_with(Default::default).txn_id = Some(h.to_string());
            }
            _ => {}
        }
        self
    }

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
            Error::Connect(_) | Error::Closed | Error::Token(_) => ErrorKind::Unavailable,
            Error::NotSupported(_) => ErrorKind::InvalidRequest,
            Error::Io(_) | Error::OutcomeUnknown { .. } => ErrorKind::OutcomeUnknown,
            Error::ConcurrentUpdate(p) => p.error_kind(),
            Error::Refused(r) => r.cause.error_kind(),
            // Refused before anything is sent: a key part with no text, and a cursor that is not
            // one or is of another listing.
            Error::Config(m) if m == EMPTY_KEY || m == NOT_A_CURSOR || m.starts_with("the cursor ") => ErrorKind::InvalidRequest,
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

    /// Why the write was refused ([`Problem::refusal`]); `None` for an answer that is none of the
    /// refusals of [`Refusal`] and for a failure that is not an answer.
    pub fn refusal(&self) -> Option<Refusal<'_>> {
        self.problem().and_then(|p| p.refusal())
    }

    /// Whether this is the 412 of a version 2 write whose condition `c` did not hold: `c` is matched
    /// by what it says, so the application keeps a condition as a value and writes no name
    /// (OliviaDB/oliviadb#321). `false` for any other error.
    pub fn failed(&self, c: &crate::v2::db::Condition) -> bool {
        self.problem().and_then(|p| p.members.as_deref()).is_some_and(|m| m.failed.as_ref() == Some(&c.wire()))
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

    /// The place of the refused operation in the transaction (`Problem::op_index`).
    pub fn op_index(&self) -> Option<usize> {
        self.problem().and_then(|p| p.op_index())
    }

    /// The server's stable word for why it refused (`Problem::reason`).
    pub fn reason(&self) -> Option<&str> {
        self.problem().and_then(|p| p.reason())
    }

    /// Whether sending the same request again cannot apply it twice: a retryable answer
    /// (429, 503, REMEMBER's 504) or a request that was not sent; not a connect refused because the
    /// server's certificate is not trusted, which fails the same way the next time.
    pub fn retryable(&self) -> bool {
        match self {
            Error::Api(p) => p.retryable,
            Error::Connect(c) => !c.final_failure(),
            Error::Closed | Error::Token(_) => true,
            Error::Io(_) | Error::Decode(_) | Error::Config(_) | Error::SchemaMismatch(_) | Error::NotSupported(_) => false,
            Error::NotLoaded(_) | Error::ConcurrentUpdate(_) | Error::StaleEntity(_) | Error::ReadAfterWrite(_) => false,
            Error::DuplicateWrite(_) | Error::OutcomeUnknown { .. } | Error::AlreadyCommitted { .. } | Error::Refused(_) => false,
        }
    }

    /// A write that may or may not have been applied: 504 `outcome-unknown` (including
    /// retryable `REMEMBER` 504s), or a connection lost after sending.
    pub fn outcome_unknown(&self) -> bool {
        match self {
            Error::Api(p) => p.status == 504 || p.short_kind() == "outcome-unknown",
            Error::Io(_) | Error::OutcomeUnknown { .. } => true,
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
            Error::Token(e) => write!(f, "not sent: the token function failed: {e}"),
            Error::Io(e) => write!(f, "connection failed after sending: {e}"),
            Error::Decode(e) => write!(f, "decode: {e}"),
            Error::Config(e) => write!(f, "configuration: {e}"),
            Error::NotSupported(e) => write!(f, "not supported by this server: {e}"),
            Error::SchemaMismatch(e) => write!(f, "schema mismatch: {e}"),
            Error::NotLoaded(e) => write!(f, "not loaded: {e}"),
            Error::ConcurrentUpdate(p) => write!(f, "changed by another writer: {}", p.detail),
            Error::StaleEntity(e) => write!(f, "stale value: {e}"),
            Error::ReadAfterWrite(e) => write!(f, "read after write: {e}"),
            Error::DuplicateWrite(e) => write!(f, "written twice: {e}"),
            Error::OutcomeUnknown { key, cause } => match key {
                Some(k) => write!(f, "outcome unknown (ask txn_result({k:?})): {cause}"),
                None => write!(f, "outcome unknown: {cause}"),
            },
            Error::AlreadyCommitted { key, .. } => write!(f, "the transaction under the idempotency key {key:?} has committed"),
            Error::Refused(r) => write!(f, "{r}"),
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
            Error::Connect(c) | Error::Io(c) | Error::Token(c) => Some(c as &(dyn std::error::Error + 'static)),
            Error::ConcurrentUpdate(p) => Some(p.as_ref() as &(dyn std::error::Error + 'static)),
            Error::Refused(r) => Some(&r.cause as &(dyn std::error::Error + 'static)),
            Error::OutcomeUnknown { cause, .. } => Some(cause.as_ref() as &(dyn std::error::Error + 'static)),
            _ => None,
        }
    }
}

/// Result alias for OliviaDB client operations returning [`Error`].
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
