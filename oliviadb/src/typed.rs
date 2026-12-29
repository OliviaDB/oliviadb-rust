// SPDX-License-Identifier: Apache-2.0
//! The runtime of generated typed clients (`oliviadb schema client --lang rust`): the
//! [`Transport`] they send through, the shapes of native-aggregate answers (generic over
//! the fields and key types a profile shows), and path encoding. A generated crate does
//! `pub use oliviadb::typed::*;`. The untyped calls of [`crate::Client`] use the same
//! types with `serde_json::Value` for fields and keys.

use serde::Deserialize;

pub use crate::error::{Error, Problem, Result};
pub use crate::num::{Int64, Uint64, Version};

/// What a client sends its requests through: one HTTP exchange (with whatever retries
/// and failover the implementation does). [`crate::Client`] is one; implement it to put a
/// generated client on another HTTP stack.
pub trait Transport {
    /// Send `method` to `path` (with its query; it starts with `/v1/`), with a JSON body
    /// when one is given; the final status and body. An error status is an `Ok`: the
    /// caller turns it into [`Error::Api`].
    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)>;

    /// [`Transport::send`] of a request that may be sent again when it got no answer (a lost
    /// connection, a timeout): it carries an idempotency key, so the server answers a repeat with the
    /// stored result and writes nothing (OliviaDB/oliviadb#322). The default is `send`, which never
    /// sends a write again; [`crate::Client`] sends it again.
    fn send_idempotent(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        self.send(method, path, body)
    }

    /// A write of one node under an idempotency key (header `Idempotency-Key`), which may be sent
    /// again as [`Transport::send_idempotent`]. The default refuses: a transport that dropped the
    /// header would write twice on a repeat. [`crate::Client`] sends it.
    fn send_keyed(&self, _method: &str, _path: &str, _body: Option<&str>, _key: &str) -> Result<(u16, String)> {
        Err(crate::Error::Config("this transport cannot send an Idempotency-Key header: implement Transport::send_keyed".into()))
    }

    /// A write of one node under a transaction handle the caller made (header `OliviaDB-Txn-Id`,
    /// capability `txn.id`). The default refuses. [`crate::Client`] sends it.
    fn send_handled(&self, _method: &str, _path: &str, _body: Option<&str>, _txn_id: &str) -> Result<(u16, String)> {
        Err(crate::Error::Config("this transport cannot send a transaction handle: implement Transport::send_handled".into()))
    }

    /// A transport of its own to the same server, for a change stream that outlives the call
    /// that opened it ([`crate::dsl::Watch::stream`] over HTTP). [`crate::Client`] gives a clone of
    /// itself; a transport that cannot gives `None`, and the stream is refused.
    fn owned(&self) -> Option<Box<dyn Transport + Send + Sync>> {
        None
    }
}

impl<T: Transport + ?Sized> Transport for &T {
    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        (**self).send(method, path, body)
    }
    fn send_idempotent(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        (**self).send_idempotent(method, path, body)
    }
    fn send_keyed(&self, method: &str, path: &str, body: Option<&str>, key: &str) -> Result<(u16, String)> {
        (**self).send_keyed(method, path, body, key)
    }
    fn send_handled(&self, method: &str, path: &str, body: Option<&str>, txn_id: &str) -> Result<(u16, String)> {
        (**self).send_handled(method, path, body, txn_id)
    }
    fn owned(&self) -> Option<Box<dyn Transport + Send + Sync>> {
        (**self).owned()
    }
}

impl<T: Transport + ?Sized> Transport for Box<T> {
    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        (**self).send(method, path, body)
    }
    fn send_idempotent(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        (**self).send_idempotent(method, path, body)
    }
    fn send_keyed(&self, method: &str, path: &str, body: Option<&str>, key: &str) -> Result<(u16, String)> {
        (**self).send_keyed(method, path, body, key)
    }
    fn send_handled(&self, method: &str, path: &str, body: Option<&str>, txn_id: &str) -> Result<(u16, String)> {
        (**self).send_handled(method, path, body, txn_id)
    }
    fn owned(&self) -> Option<Box<dyn Transport + Send + Sync>> {
        (**self).owned()
    }
}

impl<T: Transport + ?Sized> Transport for std::sync::Arc<T> {
    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        (**self).send(method, path, body)
    }
    fn send_idempotent(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        (**self).send_idempotent(method, path, body)
    }
    fn send_keyed(&self, method: &str, path: &str, body: Option<&str>, key: &str) -> Result<(u16, String)> {
        (**self).send_keyed(method, path, body, key)
    }
    fn send_handled(&self, method: &str, path: &str, body: Option<&str>, txn_id: &str) -> Result<(u16, String)> {
        (**self).send_handled(method, path, body, txn_id)
    }
    fn owned(&self) -> Option<Box<dyn Transport + Send + Sync>> {
        (**self).owned()
    }
}

/// A status and body to a result: 2xx decoded as `R`, anything else [`Error::Api`].
pub fn decode<R: serde::de::DeserializeOwned>(method: &str, path: &str, status: u16, body: &str) -> Result<R> {
    if (200..300).contains(&status) {
        return serde_json::from_str(body).map_err(|e| Error::Decode(format!("{method} {}: {e}", crate::trace::path_template(path))));
    }
    Err(Error::Api(Problem::from_response(status, body)))
}

/// One call through a transport: what every generated method ends with.
pub fn call<T: Transport + ?Sized, R: serde::de::DeserializeOwned>(t: &T, method: &str, path: &str, body: Option<serde_json::Value>) -> Result<R> {
    let b = body.map(|v| v.to_string());
    let (status, text) = t.send(method, path, b.as_deref())?;
    decode(method, path, status, &text)
}

/// How a path names a twin (a node of a type with duplicate keys or no key;
/// `spec/path-keys.md`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Twin {
    /// By its ordinal (`key.ord` of a node read): stable.
    Ord(String),
    /// The n-th twin with that key now, from 0.
    #[deprecated(since = "0.7.1", note = "a position names another node after a concurrent insert or delete: use `Twin::Ord`")]
    At(u32),
}

#[allow(deprecated)] // the variant still works
impl Twin {
    /// The suffix of the path level: `~<ordinal>` or `@<n>`.
    pub fn suffix(&self) -> String {
        match self {
            Twin::Ord(o) => format!("~{o}"),
            Twin::At(n) => format!("@{n}"),
        }
    }
}

/// Where an insert puts a new twin among the twins with its key.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Position {
    /// Append after all existing twins with the same key.
    #[default]
    Last,
    /// Insert before all existing twins with the same key.
    First,
    /// Before the twin with this ordinal.
    Before(String),
    /// After the twin with this ordinal.
    After(String),
}

#[allow(deprecated)]
impl Position {
    /// Before the twin `t` names by its ordinal (its stable identity); `None` for [`Twin::At`],
    /// which names no one twin.
    pub fn before_twin(t: &Twin) -> Option<Position> {
        match t {
            Twin::Ord(o) => Some(Position::Before(o.clone())),
            Twin::At(_) => None,
        }
    }

    /// As [`Position::before_twin`], after it.
    pub fn after_twin(t: &Twin) -> Option<Position> {
        match t {
            Twin::Ord(o) => Some(Position::After(o.clone())),
            Twin::At(_) => None,
        }
    }

    /// The request's `position` member for a new twin whose key text is `keytext`
    /// (`None` for the default, last).
    pub fn json(&self, keytext: &str) -> Option<serde_json::Value> {
        Some(match self {
            Position::Last => return None,
            Position::First => serde_json::json!("first"),
            Position::Before(o) => serde_json::json!({"before": format!("{keytext}~{o}")}),
            Position::After(o) => serde_json::json!({"after": format!("{keytext}~{o}")}),
        })
    }
}

fn none<R>() -> Option<R> {
    None
}

/// A node as a read shows it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Node<F, K> {
    /// Canonical slash-separated path of the node.
    pub path: String,
    /// Decoded key object for this node's level.
    pub key: K,
    /// Decoded non-key fields visible to the caller's profile.
    pub fields: F,
    /// The layout the node was written with.
    pub layout: String,
    /// Store version at which this node was read, if included in the response.
    #[serde(default)]
    pub version: Option<Version>,
}

/// One page of a listing.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Page<T> {
    /// Nodes returned on this page.
    pub nodes: Vec<T>,
    /// Give it as `after` for the next page; `None` after the last.
    pub next: Option<String>,
    /// Store version at which this page was read.
    pub version: Version,
}

/// Paging of a listing.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PageOpts {
    /// At most this many nodes (the grant's limit by default, when it has one).
    pub limit: Option<u32>,
    /// The `next` of the previous page.
    pub after: Option<String>,
    /// The first key parts, as text.
    pub prefix: Vec<String>,
}

/// An insert's or update's answer.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Written {
    /// Canonical path of the inserted or updated node.
    pub path: String,
    /// Store version at which the write committed.
    pub version: Version,
}

/// A delete's answer.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Deleted {
    /// Canonical path of the deleted root of the removed subtree.
    pub path: String,
    /// Nodes deleted, the subtree's included.
    pub deleted: u64,
    /// Store version at which the delete committed.
    pub version: Version,
}

/// A search result.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Hit<F, K> {
    /// Canonical path of the matched node.
    pub path: String,
    /// Decoded key object of the matched node.
    pub key: K,
    /// Decoded fields of the matched node.
    pub fields: F,
    /// Layout fingerprint with which the node was written.
    pub layout: String,
    /// Relevance score assigned by the server.
    pub score: f64,
}

/// The answer of a search: ranked results within the token budget.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Search<H> {
    /// Ranked search hits returned within the token budget.
    pub results: Vec<H>,
    /// Tokens the results take (within the budget).
    pub tokens: u64,
    /// Store version at which the search ran.
    pub version: Version,
}

/// One node found through an index.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct LookupHit<R> {
    /// The indexed node.
    pub path: String,
    /// Its aggregate record (the root's path).
    pub record: String,
    /// The record's root as the profile's get shows it.
    #[serde(default = "none")]
    pub root: Option<R>,
}

/// The answer of a lookup through an index.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Lookup<R> {
    /// Name of the index that answered the lookup.
    pub index: String,
    /// Matching index hits in index order.
    pub results: Vec<LookupHit<R>>,
    /// Store version at which the lookup ran.
    pub version: Version,
    /// An index maintained after the commit: `pending` when newer changes are not in it yet.
    #[serde(rename = "async", default)]
    pub asynchronous: bool,
    /// Highest store version applied to an asynchronous index so far, if applicable.
    #[serde(default)]
    pub applied_through: Option<Version>,
    /// `Some(true)` if an asynchronous index has unapplied commits pending.
    #[serde(default)]
    pub pending: Option<bool>,
}

/// What a change did to a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    /// Node was newly inserted.
    Insert,
    /// Existing node was updated or replaced.
    Replace,
    /// Node was deleted.
    Delete,
}

/// One change of a native-aggregate node, as the caller's profile shows it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Change<F, K> {
    /// The same for the same change on every copy: drop a record whose key was seen.
    pub key: String,
    /// Resume after this record with it.
    pub position: String,
    /// Aggregate collection name containing the changed node.
    pub collection: String,
    /// Canonical path of the changed node.
    pub path: String,
    /// Decoded key object of the changed node.
    pub node_key: K,
    /// Mutation kind applied to the node.
    pub op: Op,
    /// Store version at which the change committed.
    pub version: Version,
    /// Node fields before the mutation (`None` on insert or when omitted).
    #[serde(default = "none")]
    pub before: Option<F>,
    /// Node fields after the mutation (`None` on delete or when omitted).
    #[serde(default = "none")]
    pub after: Option<F>,
    /// Layout fingerprint of the latest version shown in the change record, if present.
    #[serde(default)]
    pub layout: Option<String>,
    /// The data subject was erased: no fields can be shown.
    #[serde(default)]
    pub erased: bool,
}

/// A batch of the change stream.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Changes<C> {
    /// Ordered change records returned in this batch.
    pub changes: Vec<C>,
    /// Where to go on from.
    pub position: String,
}

/// Percent-encoding of a path component or query value as the server reads it
/// (`spec/path-keys.md`): everything but ASCII letters, digits and `-._:` as `%XX` of its
/// UTF-8 bytes.
pub fn enc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for &c in s.as_bytes() {
        if c.is_ascii_alphanumeric() || b"-._:".contains(&c) {
            o.push(c as char);
        } else {
            o.push_str(&format!("%{c:02X}"));
        }
    }
    o
}

/// A query string being built: `?k=v&k=v`, values encoded with [`enc`].
///
/// ```
/// use oliviadb::typed::Query;
/// let mut q = Query::default();
/// q.add("from", "A/1");
/// assert_eq!(q.as_str(), "?from=A%2F1");
/// ```
#[derive(Debug, Default, Clone)]
pub struct Query(String);

impl Query {
    /// Appends key `k` and percent-encoded value `v` to this query string.
    pub fn add(&mut self, k: &str, v: &str) {
        self.0.push(if self.0.is_empty() { '?' } else { '&' });
        self.0.push_str(k);
        self.0.push('=');
        self.0.push_str(&enc(v));
    }

    /// The query with its `?`, or empty.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoding_as_the_path_key_spec_says() {
        // spec/path-keys.md: letters, digits and -._: stay; every other byte is %XX (upper case).
        assert_eq!(enc("C 4/x"), "C%204%2Fx");
        assert_eq!(enc("2026-01-02T03:04:05Z"), "2026-01-02T03:04:05Z");
        assert_eq!(enc("a,b~c@d"), "a%2Cb%7Ec%40d");
        assert_eq!(enc("ü"), "%C3%BC");
        let mut q = Query::default();
        q.add("path", "Customer/*/Account");
        q.add("from", "start");
        assert_eq!(q.as_str(), "?path=Customer%2F%2A%2FAccount&from=start");
    }

    #[allow(deprecated)]
    #[test]
    fn twin_and_position() {
        assert_eq!(Twin::Ord("1f".into()).suffix(), "~1f");
        assert_eq!(Twin::At(0).suffix(), "@0");
        assert_eq!(Position::Last.json("k"), None);
        assert_eq!(Position::First.json("k"), Some(serde_json::json!("first")));
        assert_eq!(Position::Before("2".into()).json("k"), Some(serde_json::json!({"before": "k~2"})));
    }

    #[test]
    fn an_error_status_is_a_problem() {
        let body = r#"{"type":"https://olivia-db.com/problems/outcome-unknown","title":"outcome unknown","status":504,"detail":"d","retryable":false,"version":"18446744073709551615"}"#;
        let e = decode::<serde_json::Value>("POST", "/v1/txn", 504, body).unwrap_err();
        assert!(e.outcome_unknown() && !e.retryable());
        assert_eq!(e.problem().unwrap().version, Some(Version(u64::MAX)));
        assert_eq!(e.problem().unwrap().short_kind(), "outcome-unknown");
        let e = decode::<serde_json::Value>("GET", "/x", 502, "bad gateway").unwrap_err();
        assert_eq!((e.status(), e.problem().unwrap().detail.as_str()), (Some(502), "bad gateway"));
    }
}
