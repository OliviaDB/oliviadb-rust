// SPDX-License-Identifier: Apache-2.0
//! Says once per host that the credential goes unencrypted, unless it stays on this machine.

use std::collections::BTreeSet;
use std::sync::Mutex;

static WARNED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// The host of a `host`, `host:port` or `[v6]:port` authority.
fn host_of(authority: &str) -> &str {
    let a = authority.rsplit('@').next().unwrap_or(authority);
    match a.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(v6),
        None => a.split(':').next().unwrap_or(a),
    }
}

/// The text to log for this authority, the first time its host is not this machine.
fn notice(authority: &str) -> Option<String> {
    let host = host_of(authority).to_ascii_lowercase();
    let local = host == "localhost" || host.ends_with(".localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|a| a.is_loopback());
    if local || !WARNED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(host.clone()) {
        return None;
    }
    Some(format!("the connection to {host} is not encrypted: the API key or token and the data can be read on the way; use https:// (native protocol: TLS)"))
}

pub(crate) fn warn(authority: &str) {
    if let Some(text) = notice(authority) {
        #[cfg(feature = "tracing")]
        tracing::warn!(target: "oliviadb", "{text}");
        #[cfg(not(feature = "tracing"))]
        eprintln!("oliviadb: {text}");
    }
}

#[cfg(test)]
mod tests {
    use super::notice;

    #[test]
    fn clear_text_to_another_host_is_said_once() {
        for here in ["127.0.0.1:8080", "localhost:8080", "[::1]:8080"] {
            assert_eq!(notice(here), None, "{here}");
        }
        assert!(notice("db.example.invalid:8080").is_some_and(|t| t.contains("not encrypted")));
        assert_eq!(notice("db.example.invalid:9999"), None);
    }
}
