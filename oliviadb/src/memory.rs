// SPDX-License-Identifier: Apache-2.0
//! Agent memory, the path language, layer-1 data and agent state: the routes whose bodies
//! are the MCP tools' arguments (`oliviadb-api.openapi.json`). Results the specification
//! leaves untyped are `serde_json::Value`.

use crate::client::{Client, Req};
use crate::error::{Error, Result};
use crate::num::Version;
use crate::typed::enc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// A fact stated by an episode.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Fact {
    /// Subject entity identifier the fact describes.
    pub entity: String,
    /// Attribute name for the fact.
    pub attr: String,
    /// Attribute value for the fact.
    pub value: String,
}

/// `POST /v1/memory/remember`: an episode and its facts, idempotent per `step_id` (the
/// same step sent again replays the first call's result instead of writing twice, which
/// is why the server marks REMEMBER's 504 retryable).
///
/// ```no_run
/// use oliviadb::memory::{Fact, Recall, Remember};
/// use oliviadb::Client;
///
/// # fn run(client: &Client) -> oliviadb::Result<()> {
/// client.remember(&Remember {
///     thread: "thread-1".into(),
///     text: "Customer prefers email".into(),
///     step_id: "step-1".into(),
///     entities: vec!["cust:1".into()],
///     facts: vec![Fact { entity: "cust:1".into(), attr: "contact".into(), value: "email".into() }],
///     ..Default::default()
/// })?;
/// let _pack = client.recall(&Recall { query: "email preference".into(), budget: Some(500), ..Default::default() })?;
/// # Ok(()) }
/// ```
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Remember {
    /// Conversation or workflow thread identifier.
    pub thread: String,
    /// Episode text to store and index.
    pub text: String,
    /// Caller-chosen idempotency key for this step within the thread.
    pub step_id: String,
    /// Optional entity identifiers mentioned in the episode.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub entities: Vec<String>,
    /// Optional structured facts asserted by this episode.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub facts: Vec<Fact>,
    /// Optional durability mode (`"synced"` or `"volatile"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub durability: Option<String>,
    /// Optional visibility scope (`"private"` or `"tenant"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
}

/// `POST /v1/memory/recall`: context for a query within a token budget.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Recall {
    /// Natural-language query text to recall context for.
    pub query: String,
    /// Maximum token budget for the returned context pack.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget: Option<u32>,
    /// Optional thread identifier to prioritize or scope recall.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    /// Optional valid-time timestamp for bitemporal fact lookup.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_at: Option<Version>,
    /// Optional transaction-time version for point-in-time recall.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known_at: Option<Version>,
    /// Answer only from a state that has this transaction time (412 until then).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_ts: Option<Version>,
    /// Reference IDs already present in the prompt so recall avoids repeating them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub already: Vec<String>,
}

/// `POST /v1/memory/feedback`.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Feedback {
    /// Context pack identifier returned by [`Client::recall`](crate::Client::recall).
    pub pack: String,
    /// Reference IDs from the pack that were used in the answer.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub used_refs: Vec<String>,
    /// Optional answer text produced using the recalled pack.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// Optional outcome label (for example `"helpful"` or `"irrelevant"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
}

/// `POST /v1/state/put`: a document of agent state.
///
/// ```no_run
/// use oliviadb::memory::StatePut;
/// use oliviadb::{Client, Version};
/// use serde_json::json;
///
/// # fn run(client: &Client) -> oliviadb::Result<()> {
/// client.state_put(&StatePut {
///     namespace: vec!["demo".into()],
///     key: "k1".into(),
///     value: json!({"n": 1}),
///     ttl_ms: Some(60_000),
///     expected_revision: Some(Version(0)),
///     ..Default::default()
/// })?;
/// let _doc = client.state_get(&["demo"], "k1")?;
/// # Ok(()) }
/// ```
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
#[allow(deprecated)] // derives touch deprecated `expected_version`
pub struct StatePut {
    /// Hierarchical namespace path segments for the document.
    pub namespace: Vec<String>,
    /// Document key within [`namespace`](Self::namespace).
    pub key: String,
    /// Arbitrary JSON value stored at `(namespace, key)`.
    pub value: Value,
    /// Optional time-to-live in milliseconds before automatic expiry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_ms: Option<u64>,
    /// `Some(Version(0))`: only if absent; else only if the document is at this revision (409
    /// otherwise). The state document's counter is its `revision` (OliviaDB/oliviadb#257).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<Version>,
    /// The deprecated name of `expected_revision`: sent as it. Setting both is an error.
    #[deprecated(since = "0.6.0", note = "use `expected_revision`")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<Version>,
    /// Fields to index for search (`Some(vec![])`: none).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index: Option<Vec<String>>,
    /// Optional precomputed embedding vector stored alongside the document.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vector: Option<Vec<f32>>,
    /// Optional visibility scope (`"private"` or `"tenant"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
}

/// One operation of [`Client::state_update`].
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum StateOp {
    /// Add `by` to the number at `path` (a JSON pointer): `1.into()`, or a fraction.
    Inc {
        /// JSON Pointer to the numeric field to increment.
        path: String,
        /// Signed numeric delta to add.
        by: serde_json::Number,
    },
    /// Set the JSON value at `path`.
    Set {
        /// JSON Pointer to the field to set or create.
        path: String,
        /// Replacement JSON value.
        value: Value,
    },
    /// Remove the field at `path`.
    Remove {
        /// JSON Pointer to the field to delete.
        path: String,
    },
    /// Merge an object into the document.
    Merge {
        /// JSON object whose entries are merged into the document root.
        value: Value,
    },
}

/// The answer of [`Client::state_update`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct StateUpdated {
    /// Resulting JSON document value after applying the operations.
    pub value: Value,
    /// Store version at which the update committed.
    pub version: Version,
    /// Number of optimistic retry attempts performed by the server.
    pub attempts: u32,
    /// `true` if the server fell back to pessimistic locking after contention.
    pub pessimistic: bool,
}

/// `POST /v1/state/search`.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct StateSearch {
    /// Namespace prefix restricting which documents are searched.
    pub namespace_prefix: Vec<String>,
    /// Optional text query for lexical, hybrid, or semantic search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Optional dense query embedding vector for vector similarity search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vector: Option<Vec<f32>>,
    /// Optional structured filter predicates on document fields.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<serde_json::Map<String, Value>>,
    /// Maximum number of matching items to return.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Number of leading matches to skip (prefer cursor paging via `state_search_page`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
    /// Rank a text query by the server embedder's cosine only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub semantic: Option<bool>,
}

/// The request body of [`Client::state_put`]: the guard goes as `expected_version`, the name every
/// server release reads (an old one ignores the newer name); setting both fields is an error.
#[allow(deprecated)] // accepts deprecated `expected_version` for 0.7 compatibility
fn state_put_body(p: &StatePut) -> Result<Value> {
    if p.expected_revision.is_some() && p.expected_version.is_some() {
        return Err(Error::Config("StatePut: set expected_revision or its deprecated alias expected_version, not both".into()));
    }
    let mut v = body(p)?;
    if let Some(guard) = v.as_object_mut().and_then(|o| o.remove("expected_revision")) {
        v["expected_version"] = guard;
    }
    Ok(v)
}

fn body<T: Serialize>(v: &T) -> Result<Value> {
    serde_json::to_value(v).map_err(|e| Error::Decode(e.to_string()))
}

/// Drop `null` members (optional arguments not given).
fn clean(mut v: Value) -> Value {
    if let Value::Object(m) = &mut v {
        m.retain(|_, x| !x.is_null());
    }
    v
}

impl Client {
    fn post<R: serde::de::DeserializeOwned>(&self, path: &str, b: Value, read: bool) -> Result<R> {
        self.call(Req::post(path, &clean(b), read))
    }

    /// Write an episode and its facts.
    pub fn remember(&self, r: &Remember) -> Result<Value> {
        // Idempotent per step id (the Idempotency-Key header): a request that was sent and got no
        // answer is sent again, and the server replays the first call's result. Without a step id
        // it would write twice, so it is not.
        let mut q = Req::post("/v1/memory/remember", &body(r)?, !r.step_id.is_empty());
        q.headers.push(("idempotency-key", r.step_id.clone()));
        self.call(q)
    }

    /// Context for a query within a token budget: `{"text", "pack", "items", "tokens", ...}`.
    pub fn recall(&self, r: &Recall) -> Result<Value> {
        self.post("/v1/memory/recall", body(r)?, true)
    }

    /// Expands one item reference `ref` from a previous recall `pack` (`POST /v1/memory/expand`).
    pub fn expand(&self, pack: &str, r#ref: &str) -> Result<Value> {
        self.post("/v1/memory/expand", json!({"pack": pack, "ref": r#ref}), true)
    }

    /// Records recall feedback (used references, answer, outcome) for a pack (`POST /v1/memory/feedback`).
    pub fn feedback(&self, f: &Feedback) -> Result<Value> {
        self.post("/v1/memory/feedback", body(f)?, false)
    }

    /// Assert a fact (`expected_version`: only if the attribute is at that version).
    pub fn assert_fact(&self, entity: &str, attr: &str, value: &str, evidence: &str, expected_version: Option<Version>) -> Result<Value> {
        self.post(
            "/v1/memory/facts",
            json!({"entity": entity, "attr": attr, "value": value, "evidence": evidence, "expected_version": expected_version}),
            false,
        )
    }

    /// Retracts a previously asserted fact by `fact_id` with an optional `reason` (`POST /v1/memory/facts/retract`).
    pub fn retract(&self, fact_id: Version, reason: &str) -> Result<Value> {
        self.post("/v1/memory/facts/retract", json!({"fact_id": fact_id, "reason": reason}), false)
    }

    /// Consolidation (admin scope).
    pub fn consolidate(&self, cool_after_days: Option<u32>) -> Result<Value> {
        self.post("/v1/memory/consolidate", json!({"cool_after_days": cool_after_days}), false)
    }

    /// Everything memory holds about a data subject (admin scope).
    pub fn export_subject(&self, entity: &str) -> Result<Value> {
        self.post("/v1/admin/subjects/export", json!({"entity": entity}), true)
    }

    /// Erase a data subject (admin scope). The first call answers
    /// `{"input_required": {...the confirmation URL...}, "request_state": ...}`; after a
    /// person confirmed, call again with that `request_state`.
    pub fn erase_subject(&self, entity: &str, request_state: Option<&str>) -> Result<Value> {
        self.post("/v1/admin/subjects/erase", json!({"entity": entity, "request_state": request_state}), false)
    }

    /// Compact deleted recall-index entries out of the live files (admin).
    pub fn memory_index_purge(&self) -> Result<Value> {
        self.post("/v1/admin/memory/index/purge", json!({}), false)
    }

    /// A path of the path language (`ENTITY=Ann`, `CUSTDB/CUST=C001?as_of=...`).
    pub fn path(&self, p: &str) -> Result<Value> {
        self.call(Req::get(format!("/v1/path?p={}", enc(p))))
    }

    /// The layer-1 catalog: collections, types, fields.
    pub fn catalog(&self) -> Result<Value> {
        self.call(Req::get("/v1/data/catalog".into()))
    }

    /// Search layer-1 data within a token budget.
    pub fn data_recall(&self, query: &str, budget: Option<u32>, collection: Option<&str>) -> Result<Value> {
        self.post("/v1/data/recall", json!({"query": query, "budget": budget, "collection": collection}), true)
    }

    // ---- agent state ----------------------------------------------------------------

    /// Write a document; `{"revision", "version"}` (the document's counter, under its name and the
    /// deprecated one).
    pub fn state_put(&self, p: &StatePut) -> Result<Value> {
        self.post("/v1/state/put", state_put_body(p)?, false)
    }

    /// Change one document atomically (an optimistic transaction on the server).
    pub fn state_update(&self, namespace: &[&str], key: &str, ops: &[StateOp], create: bool) -> Result<StateUpdated> {
        self.post("/v1/state/update", json!({"namespace": namespace, "key": key, "ops": ops, "create": create}), false)
    }

    /// Add a document under a fresh increasing key; `{"key", "version"}`.
    pub fn state_append(&self, namespace: &[&str], value: Value, ttl_ms: Option<u64>) -> Result<Value> {
        self.post("/v1/state/append", json!({"namespace": namespace, "value": value, "ttl_ms": ttl_ms}), false)
    }

    /// A document, `None` when there is none (404).
    pub fn state_get(&self, namespace: &[&str], key: &str) -> Result<Option<Value>> {
        match self.post("/v1/state/get", json!({"namespace": namespace, "key": key}), true) {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.status() == Some(404) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Delete a document (`key`), or everything under the namespace (`key` None); the
    /// number deleted.
    pub fn state_delete(&self, namespace: &[&str], key: Option<&str>) -> Result<u64> {
        let b = match key {
            Some(k) => json!({"namespace": namespace, "key": k}),
            None => json!({"namespace": namespace, "prefix": true}),
        };
        let v: Value = self.post("/v1/state/delete", b, false)?;
        v["deleted"].as_u64().ok_or_else(|| Error::Decode(format!("state_delete: {v}")))
    }

    /// Delete one of your two documents of a key: `visibility` is `"private"` or `"tenant"`
    /// (without it, [`Client::state_delete`] takes the private one first). The number deleted. A
    /// server before 0.7.1 refuses it with a 422 and deletes nothing.
    pub fn state_delete_visible(&self, namespace: &[&str], key: &str, visibility: &str) -> Result<u64> {
        let b = json!({"namespace": namespace, "key": key, "visibility": visibility});
        let v: Value = self.post("/v1/state/delete", b, false)?;
        v["deleted"].as_u64().ok_or_else(|| Error::Decode(format!("state_delete: {v}")))
    }

    /// Delete every document of this namespace and of no other (`state_delete` with no key
    /// also deletes the namespaces below it): one request and all or nothing on a 0.6.4
    /// server (`state_delete` with `all`); the number deleted. A server that refuses the
    /// argument (422, `unknown argument`) gets one request per document instead, which is not
    /// atomic (OliviaDB/oliviadb#538).
    pub fn state_clear(&self, namespace: &[&str]) -> Result<u64> {
        match self.post::<Value>("/v1/state/delete", json!({"namespace": namespace, "all": true}), false) {
            Ok(v) => return v["deleted"].as_u64().ok_or_else(|| Error::Decode(format!("state_clear: {v}"))),
            Err(e) if e.status() == Some(422) && e.problem().is_some_and(|p| p.detail.contains("unknown argument")) => {}
            Err(e) => return Err(e),
        }
        let mut keys = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let p = self.state_list_page(namespace, after.as_deref(), Some(1000), false)?;
            for d in &p.items {
                keys.push(d["key"].as_str().ok_or_else(|| Error::Decode(format!("state_clear: no key in {d}")))?.to_string());
            }
            match p.next {
                Some(n) => after = Some(n),
                None => break,
            }
        }
        let mut n = 0;
        for k in &keys {
            n += self.state_delete(namespace, Some(k))?;
        }
        Ok(n)
    }

    /// Documents of a namespace in key order.
    pub fn state_list(&self, namespace: &[&str], after: Option<&str>, limit: Option<u32>, reverse: bool) -> Result<Vec<Value>> {
        let v: Value = self.post(
            "/v1/state/list",
            json!({"namespace": namespace, "after": after, "limit": limit, "reverse": if reverse { Some(true) } else { None }}),
            true,
        )?;
        items(v, "items")
    }

    /// Namespaces under a prefix.
    pub fn state_namespaces(&self, prefix: &[&str], max_depth: Option<u32>, limit: Option<u32>) -> Result<Vec<Vec<String>>> {
        let v: Value = self.post("/v1/state/namespaces", json!({"prefix": prefix, "max_depth": max_depth, "limit": limit}), true)?;
        serde_json::from_value(v["namespaces"].clone()).map_err(|e| Error::Decode(format!("state_namespaces: {e}")))
    }

    /// Search documents under a namespace prefix (text, vector, filter).
    pub fn state_search(&self, s: &StateSearch) -> Result<Vec<Value>> {
        let v: Value = self.post("/v1/state/search", body(s)?, true)?;
        items(v, "items")
    }

    /// One page of [`Client::state_list`] and the cursor of the next: pass
    /// [`StatePage::next`] as `after` until it is `None` to read a namespace of any size,
    /// each document that stays in place once while others write (spec server-limits.md 9).
    pub fn state_list_page(&self, namespace: &[&str], after: Option<&str>, limit: Option<u32>, reverse: bool) -> Result<StatePage<Value>> {
        let v: Value = self.post(
            "/v1/state/list",
            json!({"namespace": namespace, "after": after, "limit": limit, "reverse": if reverse { Some(true) } else { None }}),
            true,
        )?;
        page(v, "items")
    }

    /// One page of [`Client::state_namespaces`]; `after` is the previous page's `next`.
    pub fn state_namespaces_page(&self, prefix: &[&str], max_depth: Option<u32>, limit: Option<u32>, after: Option<&str>) -> Result<StatePage<Vec<String>>> {
        let v: Value = self.post("/v1/state/namespaces", json!({"prefix": prefix, "max_depth": max_depth, "limit": limit, "after": after}), true)?;
        page(v, "namespaces")
    }

    /// One page of [`Client::state_search`]; `after` is the previous page's `next` (with
    /// `offset` unset).
    pub fn state_search_page(&self, s: &StateSearch, after: Option<&str>) -> Result<StatePage<Value>> {
        let mut b = body(s)?;
        if let Some(a) = after {
            b["after"] = json!(a);
        }
        let v: Value = self.post("/v1/state/search", b, true)?;
        page(v, "items")
    }
}

/// One page of an agent state listing and the cursor of the next (`None` on the last page).
#[derive(Debug, Clone, PartialEq)]
pub struct StatePage<T> {
    /// Items returned on this page.
    pub items: Vec<T>,
    /// Opaque continuation cursor for the next page, or `None` after the last page.
    pub next: Option<String>,
}

/// A page with its cursor; an answer without `next` is from a server that does not page
/// with cursors, refused here rather than read as a last page.
fn page<T: serde::de::DeserializeOwned>(v: Value, k: &str) -> Result<StatePage<T>> {
    let items = serde_json::from_value(v.get(k).cloned().unwrap_or(Value::Null)).map_err(|e| Error::Decode(format!("no {k} in {v}: {e}")))?;
    let next = match v.get("next") {
        Some(Value::String(c)) => Some(c.clone()),
        Some(Value::Null) => None,
        _ => return Err(Error::Decode(format!("no next in the answer: the server does not page with cursors (spec server-limits.md 9): {v}"))),
    };
    Ok(StatePage { items, next })
}

fn items(v: Value, k: &str) -> Result<Vec<Value>> {
    match v.get(k) {
        Some(Value::Array(a)) => Ok(a.clone()),
        _ => Err(Error::Decode(format!("no {k} in {v}"))),
    }
}

#[cfg(test)]
mod state_revision_tests {
    use super::*;

    fn put() -> StatePut {
        StatePut { namespace: vec!["n".into()], key: "k".into(), value: json!({}), ..Default::default() }
    }

    /// OliviaDB/oliviadb#257: either field is sent as `expected_version`, which every server reads.
    #[test]
    #[allow(deprecated)] // tests deprecated expected_version mapping
    fn the_guard_goes_under_the_name_every_server_reads() {
        let b = state_put_body(&StatePut { expected_revision: Some(Version(3)), ..put() }).unwrap();
        assert_eq!((b["expected_version"].clone(), b.get("expected_revision")), (json!(3), None));
        let b = state_put_body(&StatePut { expected_version: Some(Version(0)), ..put() }).unwrap();
        assert_eq!((b["expected_version"].clone(), b.get("expected_revision")), (json!(0), None));
        assert!(state_put_body(&StatePut { expected_revision: Some(Version(1)), expected_version: Some(Version(1)), ..put() }).is_err());
    }
}
