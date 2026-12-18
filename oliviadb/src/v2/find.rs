// SPDX-License-Identifier: Apache-2.0
//! Typed `find` (OliviaDB/oliviadb#114): generated v2 code builds a [`Find`] for each index a
//! profile may use, and reads the answer of `GET /v1/find/{type}` into the generated model.
//!
//! The question is asked by the fields of a node type, never by the name of an index; the server
//! chooses the index and refuses (422 `no-index`) a question no synchronous index serves. The
//! answer is that of a lookup: each hit names the node's `path` and `record`, and carries the
//! record's root as the profile's `get` shows it (`root`), absent where the profile may not get
//! the root. This module has no transport: send `type_path`, `by` and `key` with
//! [`Native::find`](crate::native::Native::find) (or `GET /v1/find`), and give the answer to
//! [`Find::answer`].

use super::wire::WireError;
use serde_json::Value;

/// One question of a typed `find`: the node type, the fields asked by and their values.
#[derive(Debug, Clone)]
pub struct Find<T> {
    type_path: &'static str,
    by: &'static [&'static str],
    key: Vec<String>,
    root: fn(&Value) -> Result<T, WireError>,
}

/// One hit: the node the index leads to and the record's root as the profile shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct FindHit<T> {
    /// The path of the indexed node (`Customer/C1/Card/1`).
    pub path: String,
    /// The path of its record (`Customer/C1`).
    pub record: String,
    /// The root of the record; `None` where the profile has no `get` of the root.
    pub root: Option<T>,
}

/// The answer of a `find`.
#[derive(Debug, Clone, PartialEq)]
pub struct FindAnswer<T> {
    /// The index the server chose.
    pub index: String,
    pub hits: Vec<FindHit<T>>,
    /// Pass it as `after` to read the next page; `None` after the last.
    pub next: Option<String>,
}

impl<T> Find<T> {
    /// Used by generated code; `key` has one text for each of `by`.
    pub fn new(type_path: &'static str, by: &'static [&'static str], key: Vec<String>, root: fn(&Value) -> Result<T, WireError>) -> Self {
        assert_eq!(by.len(), key.len(), "find: one value for each field");
        Find { type_path, by, key, root }
    }

    /// The node type's path, the `{type}` of the request.
    pub fn type_path(&self) -> &'static str {
        self.type_path
    }

    /// The fields asked by, in the order of [`Find::key`].
    pub fn by(&self) -> &'static [&'static str] {
        self.by
    }

    /// The values of the fields, as the text the request carries.
    pub fn key(&self) -> &[String] {
        &self.key
    }

    /// Reads the JSON answer of the request.
    pub fn answer(&self, v: &Value) -> Result<FindAnswer<T>, WireError> {
        let text = |x: &Value, what: &str| x.as_str().map(String::from).ok_or_else(|| WireError(format!("find answer: {what} is missing")));
        let mut hits = vec![];
        for r in v["results"].as_array().ok_or_else(|| WireError("find answer: results is missing".into()))? {
            let root = match r.get("root") {
                Some(n) if !n.is_null() => Some((self.root)(n)?),
                _ => None,
            };
            hits.push(FindHit { path: text(&r["path"], "path")?, record: text(&r["record"], "record")?, root });
        }
        Ok(FindAnswer { index: text(&v["index"], "index")?, hits, next: v["next"].as_str().map(String::from) })
    }
}
