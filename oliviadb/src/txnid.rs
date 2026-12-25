// SPDX-License-Identifier: Apache-2.0
//! Transaction handles (spec `native-protocol.md` 4.15, capability `txn.id`): one string a write can
//! be asked about, `base64url(0x01 | 16 random bytes | route)` without padding. The clients give each
//! write without an idempotency key a fresh one when the server has the capability.

pub(crate) const CAPABILITY: &str = "txn.id";
#[cfg(feature = "http")] // only the HTTP client sends it
pub(crate) const HEADER: &str = "oliviadb-txn-id";

/// A fresh transaction handle, to store before the write is sent. `paths`: the paths the write is
/// about, in the order of its operations; the first one with a literal type and key is the handle's
/// route.
///
/// # Panics
/// When the operating system gives no random bytes.
pub fn new_txn_id(paths: &[&str]) -> String {
    let route = txn_route(paths);
    let mut raw = vec![0u8; 17];
    raw[0] = 1;
    getrandom::getrandom(&mut raw[1..]).expect("the operating system's random source");
    raw.extend_from_slice(route.as_bytes());
    base64url(&raw)
}

/// `/TYPE/KEY` of the first path whose first two segments are written literally (not empty, no `+`,
/// `$` or `*`) and give at most 2048 bytes; empty when there is none.
pub fn txn_route(paths: &[&str]) -> String {
    for p in paths {
        let mut parts = p.strip_prefix('/').unwrap_or(p).split('/');
        let (Some(a), Some(b)) = (parts.next(), parts.next()) else { continue };
        let literal = |s: &str| !s.is_empty() && !s.contains(['+', '$', '*']);
        if literal(a) && literal(b) && a.len() + b.len() + 2 <= 2048 {
            return format!("/{a}/{b}");
        }
    }
    String::new()
}

fn base64url(raw: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(raw.len().div_ceil(3) * 4);
    for c in raw.chunks(3) {
        let n = c.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..=c.len() {
            out.push(char::from(A[(n >> (18 - 6 * i)) as usize & 63]));
        }
    }
    out
}

/// What a `/v1/txn` body says about its handle.
#[derive(serde::Deserialize)]
pub(crate) struct TxnHead {
    #[serde(default)]
    pub txn_id: Option<String>,
    #[serde(default)]
    pub idempotency_key: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    pub lookup: bool,
    #[serde(default)]
    pub ops: Vec<OpHead>,
}

#[derive(serde::Deserialize)]
pub(crate) struct OpHead {
    #[serde(default)]
    pub path: String,
}

impl TxnHead {
    /// Whether the body takes a handle of the client's: no key, no lookup, none yet.
    pub(crate) fn wants(&self) -> bool {
        self.txn_id.is_none() && self.idempotency_key.is_none() && !self.lookup && !self.ops.is_empty()
    }

    pub(crate) fn fresh(&self) -> String {
        new_txn_id(&self.ops.iter().map(|o| o.path.as_str()).collect::<Vec<_>>())
    }
}

/// The JSON object `body` with `txn_id` added: spliced, so that the rest goes as it was written.
pub(crate) fn with_txn_id(body: &str, handle: &str) -> String {
    match body.trim_start().strip_prefix('{') {
        Some(rest) => format!("{{\"txn_id\":\"{}\",{rest}", handle.escape_default()),
        None => body.to_string(),
    }
}

pub(crate) fn none() -> crate::Error {
    crate::Error::NotSupported("the server has no transaction handles (capability txn.id)".into())
}
