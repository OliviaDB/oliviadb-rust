//! Tracing hooks (OliviaDB/oliviadb#111): a W3C `traceparent` per request and a hook told of
//! every request when it ends, for logs, metrics and spans.
//!
//! The `traceparent` header (W3C Trace Context, section 3.2) is what the server's own spans are
//! children of: give it the current span's context of your tracer
//! (`Traceparent::from_fn(|| current_span_traceparent())`) and a slow request shows under the
//! caller's span. The HTTP client sends it as a header, the native client as the request's
//! `traceparent` parameter (spec `native-protocol.md`), which the server reads the same way.
//! One call is one event, whatever the client retried inside it.

use std::sync::Arc;
use std::time::Duration;

use crate::Error;

/// Which protocol a request went over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    /// HTTP/HTTPS network API request.
    Http,
    /// Binary native-protocol request.
    Native,
}

/// What a request did, given to the hook of [`on_request`](crate::Builder::on_request) when the
/// request ends.
///
/// `status` is the HTTP status of the answer (200 for a native answer that carried rows; the
/// error's status when it ended with one that has a status, 0 for a connection that failed
/// before any answer). `method` is the HTTP method, or for the native protocol the route's name
/// (`GET`, `TXN`, `BATCH_GET`...). `traceparent` is the header the request carried.
#[derive(Debug)]
pub struct RequestEvent<'a> {
    /// Transport protocol used for the request.
    pub protocol: Protocol,
    /// HTTP verb or native protocol route name (`GET`, `TXN`, `BATCH_GET`, ...).
    pub method: &'a str,
    /// Request URL path or native target path.
    pub path: &'a str,
    /// HTTP status code (200 for successful native reads, 0 on pre-response transport failure).
    pub status: u16,
    /// End-to-end duration of the call, including any internal retries.
    pub duration: Duration,
    /// W3C `traceparent` value sent with the request, if configured.
    pub traceparent: Option<&'a str>,
    /// Error returned by the call, or `None` on success.
    pub error: Option<&'a Error>,
}

/// A request that is sent again by the client's own retry rules (OliviaDB/oliviadb#111): a node
/// that answered `retryable: true` (429, 503), a node that could not be reached (failover), a read
/// whose connection was lost. Told to the hook of `on_retry` before the wait. A write that was
/// sent and got no answer is not retried and is no event: it ends the call with
/// [`Error::outcome_unknown`].
#[derive(Debug)]
pub struct RetryEvent<'a> {
    /// Transport protocol used for the retried request.
    pub protocol: Protocol,
    /// HTTP verb or native protocol route name.
    pub method: &'a str,
    /// Request URL path or native target path.
    pub path: &'a str,
    /// The attempt that failed, from 1.
    pub attempt: usize,
    /// Why it is sent again.
    pub error: &'a Error,
    /// How long the client waits before the next attempt (zero when another node is tried at once).
    pub wait: Duration,
}

/// A native connection made again after the one in use was lost (or a failed attempt to).
#[derive(Debug)]
pub struct ReconnectEvent<'a> {
    /// The connects that failed in a row before this one.
    pub failures: u32,
    /// `None`: connected; `Some`: this connect failed (the call that wanted it fails with it).
    pub error: Option<&'a Error>,
}

/// A hook told of each retry ([`RetryEvent`]); several are chained with [`chain_retry`].
pub type RetryHook = Arc<dyn for<'a> Fn(&RetryEvent<'a>) + Send + Sync>;
/// A hook told of each reconnect ([`ReconnectEvent`]).
pub type ReconnectHook = Arc<dyn for<'a> Fn(&ReconnectEvent<'a>) + Send + Sync>;

/// Several retry listeners, in the order added; a panic in one does not silence the next.
pub fn chain_retry(prev: Option<RetryHook>, next: RetryHook) -> RetryHook {
    match prev {
        None => next,
        Some(p) => Arc::new(move |ev: &RetryEvent<'_>| {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p(ev)));
            next(ev);
        }),
    }
}

/// Several reconnect listeners (as [`chain_retry`]).
pub fn chain_reconnect(prev: Option<ReconnectHook>, next: ReconnectHook) -> ReconnectHook {
    match prev {
        None => next,
        Some(p) => Arc::new(move |ev: &ReconnectEvent<'_>| {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p(ev)));
            next(ev);
        }),
    }
}

/// A hook told of each request when it ends. It runs on the calling thread; a panic in it is
/// caught and dropped (a hook cannot fail a request).
pub type RequestHook = Arc<dyn for<'a> Fn(&RequestEvent<'a>) + Send + Sync>;

/// Where a request's `traceparent` comes from: a fixed value, or a function asked for each
/// request (`None`: that request carries none).
#[derive(Clone)]
pub struct Traceparent(Source);

#[derive(Clone)]
enum Source {
    Fixed(String),
    Each(Arc<dyn Fn() -> Option<String> + Send + Sync>),
}

impl Traceparent {
    /// The same `traceparent` on every request.
    pub fn fixed(t: impl Into<String>) -> Traceparent {
        Traceparent(Source::Fixed(t.into()))
    }

    /// `f` is asked for each request: the current span's context of a tracer.
    pub fn from_fn(f: impl Fn() -> Option<String> + Send + Sync + 'static) -> Traceparent {
        Traceparent(Source::Each(Arc::new(f)))
    }

    /// The value for one request. A panic in the function means no header.
    pub(crate) fn get(&self) -> Option<String> {
        match &self.0 {
            Source::Fixed(t) => Some(t.clone()),
            Source::Each(f) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f())).ok().flatten(),
        }
    }
}

/// Tell the hook; a panic in it is dropped.
/// A hook that tells `prev` and then `next` (several listeners: a logger, a metrics counter, a
/// tracer each hear every request, in the order added; one that panics does not keep the next from
/// hearing it).
pub fn chain(prev: Option<RequestHook>, next: RequestHook) -> RequestHook {
    match prev {
        None => next,
        Some(p) => Arc::new(move |ev: &RequestEvent<'_>| {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p(ev)));
            next(ev);
        }),
    }
}

/// A request path without its keys: in an aggregate path (`/v1/aggregates/Customer/C1/Account/A2`,
/// or a native request's `/Customer/C1`) the type names stay and each key becomes `{key}`; of any
/// other route the first two segments stay and the rest is `{...}`; the query string is dropped.
/// What a span name or a metric label may carry (a key can be personal data).
pub fn path_template(path: &str) -> String {
    let base = path.split('?').next().unwrap_or("");
    let parts: Vec<&str> = base.split('/').filter(|x| !x.is_empty()).collect();
    let fixed = ["memory", "state", "txn", "layouts", "lookup", "search", "changes", "watch", "admin", "data"];
    let (head, rest): (Vec<&str>, &[&str]) = match parts.as_slice() {
        ["v1", "aggregates", rest @ ..] => (vec!["v1", "aggregates"], rest),
        ["v1", ..] => {
            let n = if parts.len() > 2 && parts[1] == "lookup" { 3 } else { 2 };
            let mut v: Vec<&str> = parts.iter().take(n).copied().collect();
            if parts.len() > n {
                v.push("{...}");
            }
            return format!("/{}", v.join("/"));
        }
        [first, rest @ ..] if fixed.contains(first) => return format!("/{}", if rest.is_empty() { first.to_string() } else { format!("{first}/{{...}}") }),
        all => (vec![], all),
    };
    let tail = rest.iter().enumerate().map(|(i, x)| if i % 2 == 0 { *x } else { "{key}" });
    format!("/{}", head.iter().copied().chain(tail).collect::<Vec<_>>().join("/"))
}

impl RequestEvent<'_> {
    /// The path without its keys ([`path_template`]).
    pub fn path_template(&self) -> String {
        path_template(self.path)
    }

    /// The write was sent and its answer did not come: read before sending it again.
    pub fn outcome_unknown(&self) -> bool {
        self.error.is_some_and(Error::outcome_unknown)
    }
}

/// A hook for [`crate::Builder::on_request`] and [`crate::native::Native::add_listener`] that
/// writes each request as a `tracing` event on target `oliviadb` (feature `tracing`): DEBUG when
/// it succeeded, WARN when it failed, with the fields `protocol`, `method`, `path` (the template:
/// no keys, [`path_template`]), `status`, `duration_ms`, `traceparent` and `outcome_unknown`. A
/// subscriber that turns the `oliviadb` target off costs a level check. Pair it with
/// [`tracing_retry_hook`] and [`tracing_reconnect_hook`].
#[cfg(feature = "tracing")]
pub fn tracing_hook() -> RequestHook {
    Arc::new(|e: &RequestEvent<'_>| {
        let protocol = format!("{:?}", e.protocol);
        let (path, ms) = (e.path_template(), e.duration.as_secs_f64() * 1000.0);
        let tp = e.traceparent.unwrap_or("");
        match e.error {
            None => tracing::debug!(target: "oliviadb", protocol, method = e.method, path, status = e.status, duration_ms = ms, traceparent = tp, "request"),
            Some(err) => {
                tracing::warn!(target: "oliviadb", protocol, method = e.method, path, status = e.status, duration_ms = ms, traceparent = tp, outcome_unknown = e.outcome_unknown(), error = %err, "request failed")
            }
        }
    })
}

/// A retry hook that writes a `tracing` WARN event on target `oliviadb` (feature `tracing`).
#[cfg(feature = "tracing")]
pub fn tracing_retry_hook() -> RetryHook {
    Arc::new(|e: &RetryEvent<'_>| {
        let path = path_template(e.path);
        tracing::warn!(target: "oliviadb", protocol = ?e.protocol, method = e.method, path, attempt = e.attempt, wait_ms = e.wait.as_secs_f64() * 1000.0, error = %e.error, "request is sent again");
    })
}

/// A reconnect hook that writes a `tracing` event on target `oliviadb`: INFO when connected, WARN
/// when the connect failed (feature `tracing`).
#[cfg(feature = "tracing")]
pub fn tracing_reconnect_hook() -> ReconnectHook {
    Arc::new(|e: &ReconnectEvent<'_>| match e.error {
        None => tracing::info!(target: "oliviadb", failures = e.failures, "native connection made again"),
        Some(err) => tracing::warn!(target: "oliviadb", failures = e.failures, error = %err, "native reconnect failed"),
    })
}

pub(crate) fn emit(hook: &Option<RequestHook>, ev: &RequestEvent<'_>) {
    if let Some(h) = hook {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| h(ev)));
    }
}

fn random64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    // RandomState draws its keys from the operating system's randomness.
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(N.fetch_add(1, Ordering::Relaxed));
    h.finish()
}

/// A fresh W3C `traceparent` (`00-<trace id>-<parent id>-<flags>`, W3C Trace Context 3.2): a
/// random 16-byte trace id and 8-byte parent id, never all zero. `sampled` sets the flag that
/// asks the server to record the trace.
pub fn new_traceparent(sampled: bool) -> String {
    let (a, b, c) = (random64(), random64(), random64());
    let (t, p) = (((a as u128) << 64) | b as u128, c);
    let (t, p) = (if t == 0 { 1 } else { t }, if p == 0 { 1 } else { p });
    format!("00-{t:032x}-{p:016x}-{}", if sampled { "01" } else { "00" })
}

/// The `traceparent` of the current OpenTelemetry span (OliviaDB/oliviadb#111): a source for
/// `Traceparent::from_fn(trace::otel_traceparent)`, so the server's spans are children of the
/// caller's current span. The form is W3C Trace Context 3.2
/// (<https://www.w3.org/TR/trace-context/#traceparent-header>): `00-<trace id>-<span id>-<flags>`.
/// `None` (no header) when the current context has no valid span.
#[cfg(feature = "opentelemetry")]
pub fn otel_traceparent() -> Option<String> {
    use opentelemetry::trace::TraceContextExt;
    let cx = opentelemetry::Context::current();
    let span = cx.span();
    let sc = span.span_context();
    if !sc.is_valid() {
        return None;
    }
    Some(format!("00-{}-{}-{:02x}", sc.trace_id(), sc.span_id(), sc.trace_flags().to_u8()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_template_has_no_keys() {
        assert_eq!(path_template("/v1/aggregates/Customer/C1/Account/A2~02"), "/v1/aggregates/Customer/{key}/Account/{key}");
        assert_eq!(path_template("/Customer/C1?limit=5"), "/Customer/{key}");
        assert_eq!(path_template("/v1/aggregates/Customer"), "/v1/aggregates/Customer");
        assert_eq!(path_template("/v1/memory/threads/t-42/facts"), "/v1/memory/{...}");
        assert_eq!(path_template("/v1/lookup/by_email/ann@example.com"), "/v1/lookup/by_email/{...}");
    }

    #[test]
    fn several_listeners_each_hear_and_a_panic_does_not_silence_the_next() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let n = Arc::new(AtomicUsize::new(0));
        let (a, b) = (n.clone(), n.clone());
        let h = chain(None, Arc::new(|_: &RequestEvent<'_>| panic!("one listener fails")));
        let h = chain(
            Some(h),
            Arc::new(move |_: &RequestEvent<'_>| {
                a.fetch_add(1, Ordering::SeqCst);
            }),
        );
        let h = chain(
            Some(h),
            Arc::new(move |_: &RequestEvent<'_>| {
                b.fetch_add(10, Ordering::SeqCst);
            }),
        );
        let ev = RequestEvent { protocol: Protocol::Http, method: "GET", path: "/x", status: 200, duration: Duration::ZERO, traceparent: None, error: None };
        emit(&Some(h), &ev);
        assert_eq!(n.load(Ordering::SeqCst), 11);
    }

    #[test]
    fn a_new_traceparent_has_the_w3c_shape() {
        let t = new_traceparent(true);
        let parts: Vec<&str> = t.split('-').collect();
        assert_eq!(parts.len(), 4, "{t}");
        assert_eq!((parts[0], parts[1].len(), parts[2].len(), parts[3]), ("00", 32, 16, "01"));
        assert!(parts[1..3].iter().all(|p| p.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())));
        assert_ne!(new_traceparent(false), new_traceparent(false));
        assert!(new_traceparent(false).ends_with("-00"));
    }
}
