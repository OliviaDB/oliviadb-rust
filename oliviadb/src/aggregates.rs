// SPDX-License-Identifier: Apache-2.0
//! Native aggregates without generated types: paths, reads, writes, transactions, index
//! lookups and search, with fields and keys as JSON. A generated client
//! (`oliviadb schema client --lang rust`) gives the same calls typed by an access profile.

use crate::client::{Client, Req};
use crate::error::{Error, Result};
use crate::num::Version;
use crate::typed::{enc, Deleted, Lookup, Node, Page, PageOpts, Position, Query, Search, Twin, Written};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fmt;

/// A path of native aggregates, levels alternating type and key as grants are written:
/// `AggPath::new("Customer").key(["C1"]).child("Account").key(["A1"])` is
/// `Customer/C1/Account/A1`. Key parts are percent-encoded and joined by `,`
/// (`spec/path-keys.md`).
///
/// ```
/// use oliviadb::AggPath;
/// let p = AggPath::new("Customer").key(["C1"]).child("Account").key(["A1"]);
/// assert_eq!(p.as_str(), "Customer/C1/Account/A1");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AggPath(String);

impl AggPath {
    /// Starts a path at root aggregate type `aggregate`.
    pub fn new(aggregate: &str) -> AggPath {
        AggPath(enc(aggregate))
    }

    /// The key of the last type named.
    pub fn key<I, S>(mut self, parts: I) -> AggPath
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.0.push('/');
        self.0.push_str(&parts.into_iter().map(|p| enc(p.as_ref())).collect::<Vec<_>>().join(","));
        self
    }

    /// A key with a twin selector (`~ordinal` or `@n`).
    pub fn twin<I, S>(self, parts: I, twin: &Twin) -> AggPath
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut p = self.key(parts);
        p.0.push_str(&twin.suffix());
        p
    }

    /// The level of an unkeyed (`ordered`) type: only a twin selector.
    pub fn ordinal(mut self, twin: &Twin) -> AggPath {
        self.0.push('/');
        self.0.push_str(&twin.suffix());
        self
    }

    /// A child type.
    pub fn child(mut self, ty: &str) -> AggPath {
        self.0.push('/');
        self.0.push_str(&enc(ty));
        self
    }

    /// The path as the API takes it (already encoded).
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// A path given as text, already encoded (as reads return it).
    pub fn raw(p: &str) -> AggPath {
        AggPath(p.trim_start_matches('/').to_string())
    }
}

impl fmt::Display for AggPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A node with untyped fields and key.
pub type AnyNode = Node<serde_json::Map<String, Value>, Value>;

/// One operation of [`Client::txn`].
#[derive(Debug, Clone, PartialEq)]
pub enum TxnOp {
    /// Insert a new node at `path` with `fields` and optional twin `position`.
    Insert {
        /// Encoded target collection or node path.
        path: AggPath,
        /// JSON object of field values to store.
        fields: Value,
        /// Optional twin placement selector (`"first"`, `"last"`, `{"before": ...}`, or `{"after": ...}`).
        position: Option<Value>,
    },
    /// Patch existing node fields at `path`.
    Update {
        /// Encoded path of the existing node.
        path: AggPath,
        /// JSON object of field updates.
        fields: Value,
    },
    /// An update when the node exists, an insert when not (each under its own grant).
    Put {
        /// Encoded target node path.
        path: AggPath,
        /// JSON object of all field values for the node.
        fields: Value,
    },
    /// `if_exists`: a missing node deletes nothing (else 404 fails the transaction).
    Delete {
        /// Encoded path of the node to delete.
        path: AggPath,
        /// When `true`, a missing node is ignored instead of failing with 404.
        if_exists: bool,
    },
    /// A precondition: the node's stored value is what it was at `since` (412 otherwise,
    /// 410 when `since` is older than the history kept).
    Unchanged {
        /// Encoded path of the guarded node.
        path: AggPath,
        /// Expected version from an earlier read.
        since: Version,
    },
}

impl Serialize for TxnOp {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let v = match self {
            TxnOp::Insert { path, fields, position } => {
                let mut v = json!({"op": "insert", "path": path.as_str(), "fields": fields});
                if let Some(p) = position {
                    v["position"] = p.clone();
                }
                v
            }
            TxnOp::Update { path, fields } => json!({"op": "update", "path": path.as_str(), "fields": fields}),
            TxnOp::Put { path, fields } => json!({"op": "put", "path": path.as_str(), "fields": fields}),
            TxnOp::Delete { path, if_exists } => {
                let mut v = json!({"op": "delete", "path": path.as_str()});
                if *if_exists {
                    v["if_exists"] = json!(true);
                }
                v
            }
            TxnOp::Unchanged { path, since } => json!({"op": "unchanged", "path": path.as_str(), "since": since}),
        };
        v.serialize(s)
    }
}

/// The answer of [`Client::txn`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TxnResult {
    /// One per operation, in order.
    pub results: Vec<Value>,
    /// Store version at which the transaction committed.
    pub version: Version,
    /// Tries the optimistic transaction took on the server.
    pub attempts: u32,
}

fn page_query(q: &mut Query, o: &PageOpts) {
    if let Some(l) = o.limit {
        q.add("limit", &l.to_string());
    }
    if let Some(a) = &o.after {
        q.add("after", a);
    }
    if !o.prefix.is_empty() {
        q.add("prefix", &o.prefix.iter().map(|x| enc(x)).collect::<Vec<_>>().join(","));
    }
}

impl Client {
    /// `GET /v1/aggregates/<path>`: one node (`as_of`: as of that version, when the profile
    /// allows it).
    pub fn agg_get(&self, path: &AggPath, as_of: Option<Version>) -> Result<AnyNode> {
        let mut q = Query::default();
        if let Some(v) = as_of {
            q.add("as_of", &v.to_string());
        }
        self.call(Req::get(format!("/v1/aggregates/{path}{}", q.as_str())))
    }

    /// A node with its subtree (`?tree=true`): `children` by type, as the profile lists them.
    pub fn agg_tree(&self, path: &AggPath, as_of: Option<Version>) -> Result<Value> {
        let mut q = Query::default();
        q.add("tree", "true");
        if let Some(v) = as_of {
            q.add("as_of", &v.to_string());
        }
        self.call(Req::get(format!("/v1/aggregates/{path}{}", q.as_str())))
    }

    /// A listing: the path ends with the aggregate or a type.
    pub fn agg_list(&self, path: &AggPath, opts: &PageOpts, as_of: Option<Version>) -> Result<Page<AnyNode>> {
        let mut q = Query::default();
        page_query(&mut q, opts);
        if let Some(v) = as_of {
            q.add("as_of", &v.to_string());
        }
        self.call(Req::get(format!("/v1/aggregates/{path}{}", q.as_str())))
    }

    /// Insert the node the path names (409 when it exists, 404 without its parent).
    /// `position` places a new twin (`keytext` is the key part of the last level as text).
    pub fn agg_insert(&self, path: &AggPath, fields: Value, position: Option<(&Position, &str)>) -> Result<Written> {
        let mut b = json!({"fields": fields});
        if let Some(p) = position.and_then(|(p, k)| p.json(k)) {
            b["position"] = p;
        }
        self.call(Req { method: "POST", path: format!("/v1/aggregates/{path}"), body: Some(b.to_string()), headers: vec![], read: false })
    }

    /// Change the fields given.
    pub fn agg_update(&self, path: &AggPath, fields: Value) -> Result<Written> {
        let b = json!({"fields": fields});
        self.call(Req { method: "PATCH", path: format!("/v1/aggregates/{path}"), body: Some(b.to_string()), headers: vec![], read: false })
    }

    /// Delete the node and its subtree.
    pub fn agg_delete(&self, path: &AggPath) -> Result<Deleted> {
        self.call(Req { method: "DELETE", path: format!("/v1/aggregates/{path}"), body: None, headers: vec![], read: false })
    }

    /// Several writes as one transaction, all or none.
    pub fn txn(&self, ops: &[TxnOp]) -> Result<TxnResult> {
        let b = json!({"ops": ops});
        self.call(Req::post("/v1/txn", &b, false))
    }

    /// Entry through a declared index (`key`: the first parts).
    pub fn lookup(&self, index: &str, key: &[&str], limit: Option<u32>) -> Result<Lookup<AnyNode>> {
        let mut q = Query::default();
        q.add("key", &key.iter().map(|x| enc(x)).collect::<Vec<_>>().join(","));
        if let Some(l) = limit {
            q.add("limit", &l.to_string());
        }
        self.call(Req::get(format!("/v1/lookup/{}{}", enc(index), q.as_str())))
    }

    /// `GET /v1/find/{type}`: ask a node type (its path, `Shelf/Book`) by the value of the fields
    /// `by`; the server chooses the index (none that starts with those fields: 422 `no-index`,
    /// never a scan). `key` lists the values in the order of `by`; the answer is a lookup's and
    /// its `index` names the index used (OliviaDB/oliviadb#114).
    pub fn find(&self, type_path: &str, by: &[&str], key: &[&str], limit: Option<u32>) -> Result<Lookup<AnyNode>> {
        if by.is_empty() || by.len() != key.len() {
            return Err(Error::Config("find: one value in key for each field in by".into()));
        }
        let mut q = Query::default();
        if let Some(l) = limit {
            q.add("limit", &l.to_string());
        }
        q.add("by", &by.join(","));
        q.add("key", &key.iter().map(|x| enc(x)).collect::<Vec<_>>().join(","));
        let path = type_path.split('/').map(enc).collect::<Vec<_>>().join("/");
        self.call(Req::get(format!("/v1/find/{path}{}", q.as_str())))
    }

    /// Ranked text search within a token budget.
    pub fn search(&self, aggregate: &str, query: &str, budget: Option<u64>, limit: Option<u32>) -> Result<Search<Value>> {
        let mut b = json!({"query": query});
        if let Some(x) = budget {
            b["budget"] = x.into();
        }
        if let Some(l) = limit {
            b["limit"] = l.into();
        }
        self.call(Req::post(&format!("/v1/search/{}", enc(aggregate)), &b, true))
    }

    /// The numbered fields of a registered writer layout (read scope).
    pub fn layout_get(&self, id: &str) -> Result<Value> {
        self.call(Req::get(format!("/v1/layouts/{}", enc(id))))
    }

    /// List registered layouts, or retrieve one and its sources by id (admin).
    pub fn admin_layouts(&self, id: Option<&str>) -> Result<Value> {
        let path = id.map_or_else(|| "/v1/admin/layouts".into(), |id| format!("/v1/admin/layouts/{}", enc(id)));
        self.call(Req::get(path))
    }

    /// Erase a data subject of an aggregate (crypto-shredding; admin scope). It needs the
    /// confirmation of another principal with the admin scope: the first call (`request_state`
    /// `None`) answers `{"input_required": {...the confirmation URL...}, "request_state": ...}`;
    /// after that principal confirmed, call again with the `request_state`.
    pub fn agg_erase_subject(&self, aggregate: &str, subject: &str, request_state: Option<&str>) -> Result<Value> {
        let mut body = json!({"aggregate": aggregate, "subject": subject});
        if let Some(state) = request_state {
            body["request_state"] = json!(state);
        }
        self.call(Req::post("/v1/admin/aggregates/erase", &body, false))
    }

    /// Propose a change set (`POST /v1/proposals`, core `docs/ai-agents.md`): inserts, updates
    /// and deletes the profile's `propose` grants allow, stored with the versions read and
    /// applied only when a profile that approves them says so. `expires_in`: seconds or a
    /// duration such as `2d` (default 7d, at most 30d). The answer is the pending proposal.
    pub fn proposal_submit(&self, reason: &str, ops: &[TxnOp], expires_in: Option<&str>) -> Result<Value> {
        let mut b = json!({"reason": reason, "ops": ops});
        if let Some(e) = expires_in {
            b["expires_in"] = e.into();
        }
        self.call(Req::post("/v1/proposals", &b, false))
    }

    /// `GET /v1/proposals`: the proposals of the caller and of the profiles it approves,
    /// oldest first (`status`: `pending` by default, or `approved`, `rejected`, `stale`,
    /// `expired`, `withdrawn`, `erased`, `all`); the answer has `proposals` and `next` (pass it
    /// as `after`).
    pub fn proposals(&self, status: Option<&str>, limit: Option<u32>, after: Option<&str>) -> Result<Value> {
        let mut q = Query::default();
        if let Some(s) = status {
            q.add("status", s);
        }
        if let Some(l) = limit {
            q.add("limit", &l.to_string());
        }
        if let Some(a) = after {
            q.add("after", a);
        }
        self.call(Req::get(format!("/v1/proposals{}", q.as_str())))
    }

    /// `GET /v1/proposals/{id}`: the proposal with its operations as differences against the
    /// records now, shown under the caller's own profile, and whether it applies now.
    pub fn proposal(&self, id: &str) -> Result<Value> {
        self.call(Req::get(format!("/v1/proposals/{}", enc(id))))
    }

    /// Apply a pending proposal as one transaction (a profile that approves proposals of the
    /// author's profile). A record that changed since the proposal read it is 409
    /// `proposal-stale`: nothing is written and the proposal is marked stale.
    pub fn proposal_approve(&self, id: &str, reason: Option<&str>) -> Result<Value> {
        self.call(Req::post(&format!("/v1/proposals/{}/approve", enc(id)), &json!({"reason": reason.unwrap_or("")}), false))
    }

    /// Reject a pending proposal; `reason` is required.
    pub fn proposal_reject(&self, id: &str, reason: &str) -> Result<Value> {
        self.call(Req::post(&format!("/v1/proposals/{}/reject", enc(id)), &json!({"reason": reason}), false))
    }

    /// The author takes a pending proposal back.
    pub fn proposal_withdraw(&self, id: &str, reason: Option<&str>) -> Result<Value> {
        self.call(Req::post(&format!("/v1/proposals/{}/withdraw", enc(id)), &json!({"reason": reason.unwrap_or("")}), false))
    }

    /// The operator reports (`stats` or `check`; admin scope).
    pub fn admin_report(&self, which: &str) -> Result<Value> {
        if which != "stats" && which != "check" {
            return Err(Error::Config(format!("{which}: the reports are stats and check")));
        }
        self.call(Req::get(format!("/v1/admin/{which}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(deprecated)]
    #[test]
    fn paths_as_grants_write_them() {
        let p = AggPath::new("Customer").key(["C 4/x"]).child("Account").key(["A1"]).child("Txn").twin(["2026-01-02T03:04:05Z", "1"], &Twin::Ord("a".into()));
        assert_eq!(p.as_str(), "Customer/C%204%2Fx/Account/A1/Txn/2026-01-02T03:04:05Z,1~a");
        assert_eq!(AggPath::new("Customer").key(["C1"]).child("Note").ordinal(&Twin::At(0)).as_str(), "Customer/C1/Note/@0");
    }

    #[test]
    fn txn_ops_as_the_api_takes_them() {
        let ops = [
            TxnOp::Put { path: AggPath::new("M").key(["1"]), fields: json!({"a": 1}) },
            TxnOp::Delete { path: AggPath::new("M").key(["2"]), if_exists: true },
            TxnOp::Unchanged { path: AggPath::new("M").key(["3"]), since: Version(7) },
        ];
        assert_eq!(
            serde_json::to_value(ops).unwrap(),
            json!([{"op": "put", "path": "M/1", "fields": {"a": 1}}, {"op": "delete", "path": "M/2", "if_exists": true}, {"op": "unchanged", "path": "M/3", "since": 7}])
        );
    }
}
