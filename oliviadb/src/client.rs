// SPDX-License-Identifier: Apache-2.0
//! The HTTP(S) client: a list of nodes, failover to the primary, and the retry contract of
//! the network API (`docs/network-api.md` of the core repository, "Errors"; the problem
//! schema of `oliviadb-api.openapi.json`):
//!
//! * an answer with `retryable: true` (429, 503, and REMEMBER's 504) means the request was
//!   **not done**: it is sent again, at once to the node a 503 names as primary
//!   (`oliviadb-primary` header) or to the next node, to the same node after
//!   `Retry-After`;
//! * every other answer is returned as it is; in particular a 504 `outcome-unknown`
//!   (`retryable: false`) is never sent again by the client: whether the write survives
//!   a failover is not known yet, the caller reads before it decides;
//! * a request that could not be sent (no connection) goes to the next node; one that
//!   failed after it may have been sent is sent again only when it is a read.

// rustls 0.23.48 deprecates the ring provider constructor (no post-quantum key exchange); the
// ring provider is chosen on purpose, so the warning is allowed in this file.
#![allow(deprecated)]

use crate::error::{Error, Problem, Result};
use crate::token::TokenSource;
use crate::trace::path_template;
use crate::trace::{self, Protocol, RequestEvent, RequestHook, RetryEvent, RetryHook, Traceparent};
use crate::txnid::{self, TxnHead};
use crate::typed::Transport;
use std::io::Read;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::sync::RwLock;
use std::time::Duration;

/// The idle connections kept per node. ureq's default of 3 (10 in all) makes more than 3
/// concurrent callers close and open connections in normal operation.
const MAX_IDLE_PER_NODE: usize = 128;

/// A client of one OliviaDB installation (one server, or every node of an HA pair).
/// Cheap to clone; clones share the node they currently use.
///
/// **Concurrency.** `Client` is `Send + Sync`: build one per process (per installation) and
/// share it, by reference or by clone, across threads; requests of different threads run at
/// the same time and each gets its own answer. Its HTTP connections are kept and reused
/// (ureq's agent pools them: up to 128 idle ones per node, so up to 128 calls at a time reuse
/// their connections; one idle for 15 s is not used again), so do not put clients in a pool of
/// your own and do not build one per request. The calls block the calling thread; from async
/// code run them on a blocking thread (`tokio::task::spawn_blocking`).
///
/// **Lifecycle.** Nothing to open or close: connections are made when needed. After a server
/// restart the next request connects again; with several nodes a refused connection or a 503
/// moves the client to the node the answer names as primary (failover), under the retry
/// contract above. A watch's event stream ([`crate::EventStream`]) resumes by itself from its
/// last event id.
///
/// A write whose connection fails in a way that does not show whether the request left (a reset
/// during the TLS handshake among them) ends as an unknown outcome and is not sent again unless
/// it has an idempotency key.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

struct Inner {
    nodes: Vec<String>,
    cur: AtomicUsize,
    auth: Auth,
    retries: u32,
    retry_for: Duration,
    max_wait: Duration,
    traceparent: Option<Traceparent>,
    on_request: Option<RequestHook>,
    on_retry: Option<RetryHook>,
    /// Replaced when a node does not serve: see [`Client::leave`].
    agent: RwLock<ureq::Agent>,
    stream_agent: RwLock<ureq::Agent>,
    warned_429: std::sync::atomic::AtomicBool,
    /// Whether each node has `txn.id`; the lock of a node's answer is held while it is asked.
    caps: std::sync::Mutex<std::collections::HashMap<String, Arc<std::sync::Mutex<Option<Caps>>>>>,
}

/// The `Authorization` of the requests: fixed, or a bearer token the program's function gives.
#[derive(Clone)]
enum Auth {
    Header(String),
    Source(TokenSource),
}

/// How a [`Client`] is set up: [`Client::builder`].
///
/// ```
/// use oliviadb::Client;
/// use std::time::Duration;
///
/// let _client = Client::builder(["https://localhost:8443"])
///     .api_key("dev-key")
///     .timeout(Duration::from_secs(10))
///     .connect_timeout(Duration::from_secs(3))
///     .retries(2)
///     .retry_for(Duration::from_secs(5))
///     .build()
///     .unwrap();
/// ```
pub struct Builder {
    nodes: Vec<String>,
    auth: Option<Auth>,
    ca_pem: Option<Vec<u8>>,
    timeout: Duration,
    connect_timeout: Duration,
    stream_idle: Duration,
    retries: u32,
    retry_for: Duration,
    max_wait: Duration,
    traceparent: Option<Traceparent>,
    on_request: Option<RequestHook>,
    on_retry: Option<RetryHook>,
}

impl Builder {
    /// An OAuth access token, sent as `Authorization: Bearer`.
    pub fn token(mut self, token: &str) -> Self {
        self.auth = Some(Auth::Header(format!("Bearer {token}")));
        self
    }

    /// An access token given by a function, asked again shortly before the token ends and after
    /// a 401 ([`TokenSource`] has the rules).
    ///
    /// ```no_run
    /// # fn from_my_provider() -> std::io::Result<String> { Ok(String::new()) }
    /// let client = oliviadb::Client::builder(["https://db.example:8443"]).token_fn(from_my_provider).build()?;
    /// # Ok::<(), oliviadb::Error>(())
    /// ```
    pub fn token_fn<F, E>(self, function: F) -> Self
    where
        F: Fn() -> std::result::Result<String, E> + Send + Sync + 'static,
        E: std::fmt::Display,
    {
        self.token_source(TokenSource::new(function))
    }

    /// [`Builder::token_fn`] with a source that other clients and connections use too.
    pub fn token_source(mut self, source: TokenSource) -> Self {
        self.auth = Some(Auth::Source(source));
        self
    }

    /// An API key (development), sent as `Authorization: Token`.
    pub fn api_key(mut self, key: &str) -> Self {
        self.auth = Some(Auth::Header(format!("Token {key}")));
        self
    }

    /// Trust the certificates of this PEM file (and not the built-in web roots): a server
    /// with a certificate of its own.
    pub fn ca_file(mut self, path: impl AsRef<std::path::Path>) -> Result<Self> {
        let p = path.as_ref();
        self.ca_pem = Some(std::fs::read(p).map_err(|e| Error::Config(format!("{}: {e}", p.display())))?);
        Ok(self)
    }

    /// Trust the certificates of this PEM text.
    pub fn ca_pem(mut self, pem: &[u8]) -> Self {
        self.ca_pem = Some(pem.to_vec());
        self
    }

    /// Time allowed for one exchange (default 30 s).
    pub fn timeout(mut self, d: Duration) -> Self {
        self.timeout = d;
        self
    }

    /// Time allowed to connect to a node (default 5 s).
    pub fn connect_timeout(mut self, d: Duration) -> Self {
        self.connect_timeout = d;
        self
    }

    /// A stream that delivers nothing, not even the server's keep-alive comment (every
    /// 15 s), for this long is given up and resumed (default 60 s).
    pub fn stream_idle(mut self, d: Duration) -> Self {
        self.stream_idle = d;
        self
    }

    /// Retries per node (default 3): with N nodes a request is tried up to 1 + 3N times.
    pub fn retries(mut self, n: u32) -> Self {
        self.retries = n;
        self
    }

    /// How long a request that was not done is tried again at least (default 15 s): a failover
    /// takes about `t_fail + t_lease + margin`, 5.5 s with the server's defaults and 5.7 s
    /// measured (`ha.md`), longer than three rounds of retries. A request is tried again while
    /// either this time or the count of [`Builder::retries`] is not used up, whichever ends
    /// later; `Duration::ZERO` leaves the count alone.
    pub fn retry_for(mut self, d: Duration) -> Self {
        self.retry_for = d;
        self
    }

    /// The longest wait between two tries (default 30 s), whatever `Retry-After` says.
    pub fn max_retry_wait(mut self, d: Duration) -> Self {
        self.max_wait = d;
        self
    }

    /// A W3C `traceparent` sent with every request (the server echoes it and logs it).
    pub fn traceparent(mut self, t: &str) -> Self {
        self.traceparent = Some(Traceparent::fixed(t));
        self
    }

    /// A `traceparent` asked for of each request: the current span's context of a tracer
    /// (`None`: that request carries none), so that the server's spans are children of the
    /// caller's (OliviaDB/oliviadb#111, [`crate::trace`]).
    pub fn traceparent_with(mut self, f: impl Fn() -> Option<String> + Send + Sync + 'static) -> Self {
        self.traceparent = Some(Traceparent::from_fn(f));
        self
    }

    /// A hook told of each call when it ends (method, path, status, duration, the `traceparent`
    /// sent, the error): for logs, metrics and spans. Retries inside one call are one event. Called
    /// again it adds a listener: each hears every request, in the order added.
    pub fn on_request(mut self, f: impl for<'a> Fn(&RequestEvent<'a>) + Send + Sync + 'static) -> Self {
        self.on_request = Some(trace::chain(self.on_request.take(), Arc::new(f)));
        self
    }

    /// A hook told each time the client sends a request again (a node answered `retryable`, a node
    /// could not be reached, a read lost its connection), with the attempt, the reason and the wait
    /// (OliviaDB/oliviadb#111). Called again it adds a listener.
    pub fn on_retry(mut self, f: impl for<'a> Fn(&RetryEvent<'a>) + Send + Sync + 'static) -> Self {
        self.on_retry = Some(trace::chain_retry(self.on_retry.take(), Arc::new(f)));
        self
    }

    /// Validates the builder settings and constructs the [`Client`]; returns [`Error::Config`] if URLs, credentials, or CA PEM are invalid.
    pub fn build(self) -> Result<Client> {
        if self.nodes.is_empty() {
            return Err(Error::Config("no node URL".into()));
        }
        for n in &self.nodes {
            if !(n.starts_with("https://") || n.starts_with("http://")) {
                return Err(Error::Config(format!("{n}: not an http(s) URL")));
            }
        }
        let auth = self.auth.ok_or_else(|| Error::Config("give a token or an API key".into()))?;
        for n in &self.nodes {
            if let Some(rest) = n.strip_prefix("http://") {
                crate::cleartext::warn(rest.split('/').next().unwrap_or_default());
            }
        }
        let tls = match &self.ca_pem {
            Some(pem) => {
                let mut certs = vec![];
                for item in ureq::tls::parse_pem(pem) {
                    if let ureq::tls::PemItem::Certificate(c) = item.map_err(|e| Error::Config(format!("CA PEM: {e}")))? {
                        certs.push(c);
                    }
                }
                if certs.is_empty() {
                    return Err(Error::Config("CA PEM: no certificate".into()));
                }
                tls_config().root_certs(ureq::tls::RootCerts::Specific(Arc::new(certs))).build()
            }
            None => tls_config().build(),
        };
        // One host per node (no redirect is followed).
        let max_idle = MAX_IDLE_PER_NODE.saturating_mul(self.nodes.len());
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_idle_connections_per_host(MAX_IDLE_PER_NODE)
            .max_idle_connections(max_idle)
            // Not followed: a followed POST can arrive as a GET without its body.
            .max_redirects(0)
            .tls_config(tls.clone())
            .timeout_connect(Some(self.connect_timeout))
            .timeout_global(Some(self.timeout))
            .build()
            .into();
        let stream_agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_idle_connections_per_host(MAX_IDLE_PER_NODE)
            .max_idle_connections(max_idle)
            // Not followed: a followed POST can arrive as a GET without its body.
            .max_redirects(0)
            .tls_config(tls)
            .timeout_connect(Some(self.connect_timeout))
            .timeout_recv_response(Some(self.timeout))
            .timeout_per_read(Some(self.stream_idle))
            .build()
            .into();
        Ok(Client {
            inner: Arc::new(Inner {
                nodes: self.nodes.iter().map(|n| n.trim_end_matches('/').to_string()).collect(),
                cur: AtomicUsize::new(0),
                auth,
                retries: self.retries,
                retry_for: self.retry_for,
                max_wait: self.max_wait,
                traceparent: self.traceparent,
                on_request: self.on_request,
                on_retry: self.on_retry,
                agent: RwLock::new(agent),
                stream_agent: RwLock::new(stream_agent),
                warned_429: std::sync::atomic::AtomicBool::new(false),
                caps: Default::default(),
            }),
        })
    }
}

/// One request.
pub(crate) struct Req<'a> {
    pub method: &'a str,
    pub path: String,
    pub body: Option<String>,
    pub headers: Vec<(&'static str, String)>,
    /// Sending it twice changes nothing (reads): sent again after a connection lost
    /// mid-exchange too.
    pub read: bool,
}

impl<'a> Req<'a> {
    pub fn get(path: String) -> Req<'a> {
        Req { method: "GET", path, body: None, headers: vec![], read: true }
    }

    pub fn post(path: &str, body: &serde_json::Value, read: bool) -> Req<'a> {
        Req { method: "POST", path: path.to_string(), body: Some(body.to_string()), headers: vec![], read }
    }
}

/// The `POST` routes of the network API that only read (the API description's other `POST`
/// routes change something; `tests/failover.rs` checks every one of the server's against this
/// list). A recall records only what its pack held, so a repeated one is harmless.
const READ_POSTS: &[&str] = &[
    "/v1/admin/subjects/export",
    "/v1/aggregates:batch-get",
    "/v1/aggregates:batchGet",
    "/v1/data/recall",
    "/v1/memory/episodes/list",
    "/v1/memory/expand",
    "/v1/memory/export",
    "/v1/memory/facts/list",
    "/v1/memory/query",
    "/v1/memory/read",
    "/v1/memory/recall",
    "/v1/memory/search",
    "/v1/state/get",
    "/v1/state/get_many",
    "/v1/state/list",
    "/v1/state/namespaces",
    "/v1/state/search",
    // The Mem0-compatible searches and listings (`POST /v1/memories/` adds: not one of them).
    "/v2/memories/",
    "/v2/memories/search/",
    "/v3/memories/",
    "/v3/memories/search/",
];

/// Whether a request cannot change anything, so that one whose answer was lost is sent again.
#[doc(hidden)]
pub fn is_read(method: &str, path: &str) -> bool {
    let p = path.split('?').next().unwrap_or(path);
    method == "GET" || (method == "POST" && (READ_POSTS.contains(&p) || p.starts_with("/v1/search/") || p.starts_with("/v1/vector-search/")))
}

/// A read that got no answer from any try: nothing was done, and it can be asked again.
fn read_lost(r: &Req, e: &Error) -> Error {
    let p = serde_json::json!({"type": "https://olivia-db.com/problems/unavailable", "title": "unavailable", "status": 503,
        "detail": format!("{} {}: no answer ({e})", r.method, path_template(&r.path)), "retryable": true});
    Error::Api(Problem::from_response(503, &p.to_string()))
}

/// The wait an answer asks for, in seconds: `retry-after-ms`, the exact wait of a 429 (its
/// `Retry-After` is whole seconds, at least 1), else `Retry-After` (OliviaDB/oliviadb#319).
/// The flag says that the wait is the exact one: it is not made longer by the rounds of retries.
fn retry_after(h: &ureq::http::HeaderMap) -> Option<(f64, bool)> {
    let num = |name: &str| h.get(name).and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<f64>().ok());
    num("retry-after-ms").filter(|ms| *ms >= 0.0).map(|ms| (ms / 1000.0, true)).or_else(|| num("retry-after").map(|s| (s, false)))
}

/// The longest a write waits for the capabilities, and how long no answer is remembered.
const CAPS_TIMEOUT: Duration = Duration::from_secs(2);
const CAPS_RETRY_AFTER: Duration = Duration::from_secs(30);

/// Whether a node has `txn.id`: the answer (`None`: none came) and until when it holds.
struct Caps {
    has: Option<bool>,
    until: Option<std::time::Instant>,
}

/// What `GET /v1/capabilities` of a node gave.
enum Probe {
    /// Whether it has `txn.id`; `None`: that was not learnt.
    Answer(Option<bool>),
    Unauthenticated,
}

/// The transaction handle of one call: the caller's, or one made when a node first takes it.
struct CallHandle {
    value: Option<String>,
    given: bool,
    /// The path of a write of one node, whose handle is a header.
    node: Option<String>,
    head: Option<TxnHead>,
    /// Whether the last attempt carried it.
    sent: bool,
}

/// The handle a request takes: the caller's (also for a lookup), a fresh one for a write without an
/// idempotency key, else none.
fn handle_of(r: &Req) -> Option<CallHandle> {
    let route = r.path.split('?').next().unwrap_or_default();
    let node = route.strip_prefix("/v1/aggregates/").filter(|_| r.method != "GET").map(String::from);
    let txn = r.method == "POST" && route == "/v1/txn";
    if node.is_none() && !txn {
        return None;
    }
    let head = match &r.body {
        Some(b) if txn => serde_json::from_str::<TxnHead>(b).ok(),
        _ => None,
    };
    let given = match &head {
        Some(h) => h.txn_id.clone(),
        None => r.headers.iter().find(|(k, _)| *k == txnid::HEADER).map(|(_, v)| v.clone()),
    };
    let keyed = r.headers.iter().any(|(k, _)| *k == "idempotency-key");
    if given.is_none() && (keyed || txn && !head.as_ref().is_some_and(TxnHead::wants)) {
        return None;
    }
    Some(CallHandle { given: given.is_some(), value: given, node, head, sent: false })
}

/// The first 429 is logged at WARNING (`tracing` event with the feature, else standard error), once
/// per client: a service over the server's request rate otherwise only sees slow calls
/// (OliviaDB/oliviadb#319).
fn warn_rate_limited(inner: &Inner, method: &str, path: &str) {
    if !inner.warned_429.swap(true, Ordering::Relaxed) {
        let path = path_template(path);
        #[cfg(feature = "tracing")]
        tracing::warn!(target: "oliviadb", method, path, "429 rate-limited by the server (http_limits); waiting before sending again. Set http_limits on the server for a benchmark or an internal service");
        #[cfg(not(feature = "tracing"))]
        eprintln!("oliviadb: {method} {path}: 429 rate-limited by the server (http_limits); waiting before sending again. Set http_limits on the server for a benchmark or an internal service");
    }
}

/// What one try gave.
enum Try<R> {
    Done(u16, R),
    /// A retryable answer: its status, body, `Retry-After` seconds and named primary.
    Again(u16, String, Option<(f64, bool)>, Option<String>),
}

/// The problem document of a redirect: the client does not follow one, so the server did not
/// answer.
fn redirected(status: u16, h: &ureq::http::HeaderMap) -> String {
    let to = h.get("location").and_then(|v| v.to_str().ok()).map_or_else(|| "without a Location".to_string(), |l| format!("to {l}"));
    let detail = format!("HTTP {status}: a redirect {to} is not followed; give the client the server's own address");
    serde_json::json!({"type": "about:blank", "title": "redirect", "detail": detail, "retryable": false}).to_string()
}

/// TLS with rustls' ring provider, passed explicitly: the program's process default is left alone,
/// and whatever other providers it has do not matter.
fn tls_config() -> ureq::tls::TlsConfigBuilder {
    let ring = Arc::new(rustls::crypto::ring::default_provider());
    ureq::tls::TlsConfig::builder().unversioned_rustls_crypto_provider(ring)
}

fn agent_of(a: &RwLock<ureq::Agent>) -> ureq::Agent {
    a.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Bodies above this size are sent after the server's `100 Continue` (or its refusal).
const EXPECT_CONTINUE_BYTES: usize = 64 * 1024;

/// A failure of `ureq`, with the node's `host:port` in its text.
fn classify(node: &str, e: ureq::Error) -> Error {
    use ureq::Error as U;
    let at = address(node);
    let said = |what: String| crate::Cause::from(format!("{at}: {what}"));
    match e {
        U::HostNotFound | U::ConnectionFailed | U::BadUri(_) => Error::connect(said(e.to_string())),
        U::Timeout(t) if matches!(t, ureq::Timeout::Resolve | ureq::Timeout::Connect) => Error::connect(said(format!("timed out: {t}"))),
        #[cfg(feature = "tls")]
        U::Rustls(t) => tls_failure(&at, t),
        #[cfg(feature = "tls")]
        U::Io(io) if io.get_ref().is_some_and(|i| i.is::<rustls::Error>()) => {
            let t = io.get_ref().and_then(|i| i.downcast_ref::<rustls::Error>()).expect("checked").clone();
            tls_failure(&at, t)
        }
        U::Io(io) if matches!(io.kind(), std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::NotFound) => {
            Error::Connect(crate::Cause::io_in(at, io))
        }
        U::Io(io) => Error::Io(crate::Cause::io_in(at, io)),
        other => Error::io(said(other.to_string())),
    }
}

/// A TLS failure: the handshake did not finish, so nothing of the request left.
#[cfg(feature = "tls")]
fn tls_failure(at: &str, e: rustls::Error) -> Error {
    let hint = if matches!(e, rustls::Error::InvalidCertificate(_)) { " (the server's certificate is not trusted: pass ca_file)" } else { "" };
    let io = std::io::Error::new(std::io::ErrorKind::InvalidData, e);
    let mut cause = crate::Cause::io_in(format!("{at}: TLS handshake"), io);
    cause.append(hint);
    Error::Connect(cause)
}

/// `host:port` of a node URL.
fn address(node: &str) -> String {
    let (scheme, rest) = node.split_once("://").unwrap_or(("http", node));
    let authority = rest.split(['/', '?']).next().unwrap_or(rest);
    let has_port = authority.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok());
    if has_port {
        authority.to_string()
    } else {
        format!("{authority}:{}", if scheme == "https" { 443 } else { 80 })
    }
}

/// A `#` starts a fragment, which is not sent: the request would name another node.
fn check_path(path: &str) -> Result<()> {
    if path.contains('#') {
        return Err(Error::Config(format!("{}: a '#' cannot be sent in a URL; percent-encode it", path_template(path))));
    }
    Ok(())
}

impl Client {
    /// A client of these nodes (one URL, or every node of an HA pair):
    /// `Client::builder(["https://a:8443", "https://b:8443"]).token(t).build()`.
    pub fn builder<I, S>(nodes: I) -> Builder
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Builder {
            nodes: nodes.into_iter().map(Into::into).collect(),
            auth: None,
            ca_pem: None,
            timeout: Duration::from_secs(30),
            connect_timeout: Duration::from_secs(5),
            stream_idle: Duration::from_secs(60),
            retries: 3,
            retry_for: Duration::from_secs(15),
            max_wait: Duration::from_secs(30),
            traceparent: None,
            on_request: None,
            on_retry: None,
        }
    }

    /// A client of one server with a bearer token (an OAuth access token; the server takes
    /// an API key this way too).
    pub fn connect(url: &str, token: &str) -> Result<Client> {
        Client::builder([url]).token(token).build()
    }

    /// The nodes, as given.
    pub fn nodes(&self) -> &[String] {
        &self.inner.nodes
    }

    /// The node requests go to now (the last one that answered).
    pub fn current_node(&self) -> &str {
        &self.inner.nodes[self.inner.cur.load(Ordering::Relaxed) % self.inner.nodes.len()]
    }

    /// One exchange with a node. With a token function, a 401 to a token that the function then
    /// replaces is sent once more: nothing was done for it.
    fn request(&self, agent: &ureq::Agent, node: &str, r: &Req, tp: Option<&str>) -> Result<ureq::http::Response<ureq::Body>> {
        let source = match &self.inner.auth {
            Auth::Header(header) => return self.exchange(agent, node, r, tp, header),
            Auth::Source(source) => source,
        };
        let token = source.get()?;
        let first = self.exchange(agent, node, r, tp, &format!("Bearer {token}"))?;
        if first.status().as_u16() != 401 {
            return Ok(first);
        }
        source.rejected(&token);
        match source.get() {
            Ok(newer) if newer != token => self.exchange(agent, node, r, tp, &format!("Bearer {newer}")),
            _ => Ok(first),
        }
    }

    fn exchange(&self, agent: &ureq::Agent, node: &str, r: &Req, tp: Option<&str>, auth: &str) -> Result<ureq::http::Response<ureq::Body>> {
        let mut b = ureq::http::Request::builder()
            .method(r.method)
            .uri(format!("{node}{}", r.path))
            .header("authorization", auth)
            .header("user-agent", concat!("oliviadb-rust/", env!("CARGO_PKG_VERSION")));
        if let Some(t) = tp {
            b = b.header("traceparent", t);
        }
        for (k, v) in &r.headers {
            b = b.header(*k, v);
        }
        let resp = match &r.body {
            Some(body) => {
                // A large body waits for the server's go-ahead (RFC 9110, 10.1.1): a server that
                // refuses it (413, a body limit) answers instead, and that answer is read. Sent
                // blind, the server's close shows up as a reset of the send, and "the request may
                // have been applied" would be reported for a request that was refused.
                if body.len() > EXPECT_CONTINUE_BYTES {
                    b = b.header("expect", "100-continue");
                }
                agent.run(b.header("content-type", "application/json").body(body.clone()).map_err(|e| Error::Config(e.to_string()))?)
            }
            None => agent.run(b.body(()).map_err(|e| Error::Config(e.to_string()))?),
        };
        resp.map_err(|e| classify(node, e))
    }

    /// Drops the kept connections when a node does not serve at all (a standby, or one shutting
    /// down): behind one address for several nodes a kept connection stays with the node that
    /// refused. A new agent has none.
    fn leave(&self, p: &Problem) {
        let kind = p.kind.rsplit('/').next().unwrap_or("");
        if p.status != 503 || !p.retryable || !matches!(kind, "unavailable" | "shutting-down") {
            return;
        }
        for agent in [&self.inner.agent, &self.inner.stream_agent] {
            let new = ureq::Agent::new_with_config(agent_of(agent).config().clone());
            *agent.write().unwrap_or_else(|e| e.into_inner()) = new;
        }
    }

    /// The retry loop around `once`, which sends to a node and gives the status and the
    /// result of a non-retryable answer.
    fn with_retries<R>(&self, r: &Req, detail: impl Fn(u16, &R) -> Option<String>, once: impl FnMut(&str) -> Result<Try<R>>) -> Result<(u16, R)> {
        // What the first copy of a write sent again under its key said, when it got 504
        // `outcome-unknown` or no answer (#659, #1230).
        let mut first = None;
        let out = self.retry_loop(r, once, &mut first);
        let Some(first) = first else { return out };
        // A refusal of a later copy says nothing about the first one (OliviaDB/oliviadb#659, #1230).
        let then = match &out {
            Ok((status @ (401 | 429 | 503), body)) => detail(*status, body).unwrap_or_else(|| format!("HTTP {status}")),
            Err(Error::Connect(c)) => c.to_string(),
            Err(Error::Closed) => "the client was closed".to_string(),
            Err(Error::Token(e)) => format!("the token function failed: {e}"),
            Err(e) if !e.outcome_unknown() => e.to_string(),
            _ => return out,
        };
        Err(Error::io(format!("{first}, then {then}")))
    }

    fn retry_loop<R>(&self, r: &Req, mut once: impl FnMut(&str) -> Result<Try<R>>, first: &mut Option<String>) -> Result<(u16, R)> {
        let n = self.inner.nodes.len();
        let budget = self.inner.retries as usize * n;
        let deadline = std::time::Instant::now() + self.inner.retry_for;
        let mut attempt = 0usize;
        // The nodes whose connection failed in this call, and the failure that the same request would
        // meet again (a certificate): after one, each other node is tried once (spec 2.1).
        let mut failed_at = std::collections::HashSet::new();
        let mut settled: Option<crate::Cause> = None;
        // Failing over takes seconds: a count of attempts alone gave up before it was done.
        let spent = |attempt: usize| attempt >= budget && std::time::Instant::now() >= deadline;
        loop {
            let cur = self.inner.cur.load(Ordering::Relaxed) % n;
            let node = &self.inner.nodes[cur];
            let failed = match once(node) {
                Ok(Try::Done(status, v)) => return Ok((status, v)),
                Ok(Try::Again(status, body, after, primary)) => {
                    let p = Problem::from_response(status, &body);
                    if !is_read(r.method, &r.path) && (status == 504 || p.short_kind() == "outcome-unknown") {
                        first.get_or_insert_with(|| format!("the first copy answered {} {}: {}", p.status, p.short_kind(), p.detail));
                    }
                    if spent(attempt) {
                        return Err(Error::Api(p));
                    }
                    if status == 429 {
                        warn_rate_limited(&self.inner, r.method, &r.path);
                    }
                    let next = primary.as_deref().map(|p| p.trim_end_matches('/')).and_then(|p| self.inner.nodes.iter().position(|x| x == p));
                    let next = next.unwrap_or((cur + 1) % n);
                    (next, after.unwrap_or((1.0, false)), Error::Api(p))
                }
                Err(Error::Connect(c)) => {
                    failed_at.insert(cur);
                    let why = Error::Connect(c.to_string().as_str().into());
                    let now = if c.final_failure() {
                        settled = Some(c);
                        None
                    } else {
                        Some(Error::Connect(c))
                    };
                    if settled.is_some() {
                        if failed_at.len() >= n {
                            return Err(settled.map_or(why, Error::Connect));
                        }
                        ((cur + 1) % n, (0.0, true), why)
                    } else {
                        let e = now.unwrap_or(why);
                        if spent(attempt) {
                            return Err(e);
                        }
                        ((cur + 1) % n, (0.2, false), e)
                    }
                }
                Err(e @ Error::Io(_)) if r.read => {
                    if let Error::Io(c) = &e {
                        if !is_read(r.method, &r.path) {
                            first.get_or_insert_with(|| format!("{c}; the first copy got no answer"));
                        }
                    }
                    failed_at.insert(cur);
                    if failed_at.len() >= n && settled.is_some() {
                        return Err(settled.map_or(e, Error::Connect));
                    }
                    if spent(attempt) {
                        // A read changed nothing: not an unknown outcome (OliviaDB/oliviadb#969).
                        // A write sent again under its key stays one.
                        return Err(if is_read(r.method, &r.path) { read_lost(r, &e) } else { e });
                    }
                    ((cur + 1) % n, (0.2, false), e)
                }
                Err(e) => return Err(e),
            };
            let (next, (wait, exact), why) = failed;
            attempt += 1;
            // Another node is tried at once; the same node (or the first again after a
            // round of all) after the wait, longer each round.
            let pause = if next == cur || attempt.is_multiple_of(n) {
                // A node that did not answer is asked again within a second; a server's own wait holds.
                let most = if matches!(why, Error::Api(_)) { self.inner.max_wait.as_secs_f64() } else { 1.0 };
                Duration::from_secs_f64((wait * if exact { 1.0 } else { (attempt / n).max(1) as f64 }).min(most).max(0.0))
            } else {
                Duration::ZERO
            };
            if let Some(h) = &self.inner.on_retry {
                let ev = RetryEvent { protocol: Protocol::Http, method: r.method, path: &r.path, attempt, error: &why, wait: pause };
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| h(&ev)));
            }
            if !pause.is_zero() {
                std::thread::sleep(pause);
            }
            let _ = self.inner.cur.compare_exchange(cur, next, Ordering::Relaxed, Ordering::Relaxed);
        }
    }

    /// Send a request with retries and failover: the final status and body. A write gets its
    /// transaction handle here, and its unknown outcome carries it.
    pub(crate) fn execute(&self, r: &Req) -> Result<(u16, String)> {
        check_path(&r.path)?;
        let mut txn = handle_of(r);
        let out = self.reported(r, txn.as_mut());
        let Some(h) = txn.filter(|t| t.sent).and_then(|t| t.value) else { return out };
        match out.map_err(|e| e.carrying(Some(&h))) {
            // A 504 `outcome-unknown` of the server is an answer: the handle goes into its document.
            Ok((504, body)) => Ok((504, txnid::with_txn_id(&body, &h))),
            out => out,
        }
    }

    /// What `node` gets of the call's handle: `r` with a fresh one added, or `r` itself. A node
    /// without the capability never gets a handle (spec 4.15); a handle the caller stored is never
    /// dropped: the write is then not sent.
    fn attach<'a>(&self, node: &str, r: &Req<'a>, t: &mut CallHandle) -> Result<Option<Req<'a>>> {
        let has = self.node_txn_ids(node);
        t.sent = has == Some(true);
        if !t.sent {
            return match (t.given, has) {
                (false, _) => Ok(None),
                (true, Some(_)) => Err(txnid::none()),
                (true, None) => Err(Error::connect("not sent: the server's capabilities did not come")),
            };
        }
        if t.given {
            return Ok(None);
        }
        let mut changed = Req { method: r.method, path: r.path.clone(), body: r.body.clone(), headers: r.headers.clone(), read: r.read };
        let value = t.value.get_or_insert_with(|| match (&t.node, &t.head) {
            (Some(path), _) => txnid::new_txn_id(&[path]),
            (None, head) => head.as_ref().map_or_else(|| txnid::new_txn_id(&[]), TxnHead::fresh),
        });
        if t.node.is_some() {
            changed.headers.push((txnid::HEADER, value.clone()));
        } else {
            changed.body = r.body.as_deref().map(|b| txnid::with_txn_id(b, value));
        }
        Ok(Some(changed))
    }

    /// Whether `node` has `txn.id` (`GET /v1/capabilities`), `None` when it could not be learnt. One
    /// request for all the writes that run at once, a short one, never an error: the answer is kept
    /// until a request to the node fails on the way; a request without one, 30 s.
    fn node_txn_ids(&self, node: &str) -> Option<bool> {
        let slot = self.inner.caps.lock().unwrap_or_else(std::sync::PoisonError::into_inner).entry(node.to_string()).or_default().clone();
        let mut known = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(c) = known.as_ref().filter(|c| c.until.is_none_or(|u| std::time::Instant::now() < u)) {
            return c.has;
        }
        let has = match self.ask_txn_ids(node) {
            Probe::Answer(has) => has,
            // Not an answer about the node: nothing is remembered.
            Probe::Unauthenticated => {
                *known = None;
                return None;
            }
        };
        let until = has.is_none().then(|| std::time::Instant::now() + CAPS_RETRY_AFTER);
        *known = Some(Caps { has, until });
        has
    }

    fn ask_txn_ids(&self, node: &str) -> Probe {
        let (token, header) = match &self.inner.auth {
            Auth::Header(header) => (None, header.clone()),
            Auth::Source(source) => match source.get() {
                Ok(t) => (Some((source, t.clone())), format!("Bearer {t}")),
                Err(_) => return Probe::Unauthenticated,
            },
        };
        match (self.probe_txn_ids(node, &header), token) {
            (Probe::Unauthenticated, Some((source, t))) => {
                source.rejected(&t);
                Probe::Unauthenticated
            }
            // A fixed credential stays refused: asking again would not say more.
            (Probe::Unauthenticated, None) => Probe::Answer(Some(false)),
            (answer, _) => answer,
        }
    }

    fn probe_txn_ids(&self, node: &str, auth: &str) -> Probe {
        let request = ureq::http::Request::builder()
            .method("GET")
            .uri(format!("{node}/v1/capabilities"))
            .header("authorization", auth)
            .header("user-agent", concat!("oliviadb-rust/", env!("CARGO_PKG_VERSION")))
            .body(());
        let Ok(request) = request else { return Probe::Answer(None) };
        let agent = agent_of(&self.inner.agent);
        let request = agent.configure_request(request).timeout_global(Some(CAPS_TIMEOUT)).build();
        let Ok(resp) = agent.run(request) else { return Probe::Answer(None) };
        Probe::Answer(match resp.status().as_u16() {
            200 => resp
                .into_body()
                .read_to_string()
                .ok()
                .and_then(|b| serde_json::from_str::<serde_json::Value>(&b).ok())
                .map(|v| v["features"].as_array().is_some_and(|f| f.iter().any(|f| f == txnid::CAPABILITY))),
            401 => return Probe::Unauthenticated,
            429 => None,
            400..500 => Some(false),
            _ => None,
        })
    }

    /// What became of the write with this handle (spec `native-protocol.md` 4.15): `state`
    /// `committed`, `refused` or `never`. `never` closes the handle: a first request still on its way
    /// is then refused. A retryable conflict (`in-progress`), a 503 or a 504 is no outcome: ask again.
    ///
    /// # Errors
    /// [`Error::NotSupported`] when the server has no `txn.id`, else the failure of the request.
    pub fn outcome(&self, txn_id: &str) -> Result<serde_json::Value> {
        self.call(Req::post("/v1/txn", &serde_json::json!({"lookup": true, "txn_id": txn_id}), true))
    }

    fn reported(&self, r: &Req, txn: Option<&mut CallHandle>) -> Result<(u16, String)> {
        let tp = self.inner.traceparent.as_ref().and_then(Traceparent::get);
        let t0 = std::time::Instant::now();
        let out = self.execute_with(r, tp.as_deref(), txn);
        if self.inner.on_request.is_some() {
            let (status, error) = match &out {
                Ok((s, _)) => (*s, None),
                Err(e) => (e.status().unwrap_or(0), Some(e)),
            };
            trace::emit(
                &self.inner.on_request,
                &RequestEvent { protocol: Protocol::Http, method: r.method, path: &r.path, status, duration: t0.elapsed(), traceparent: tp.as_deref(), error },
            );
        }
        out
    }

    fn execute_with(&self, r: &Req, tp: Option<&str>, mut txn: Option<&mut CallHandle>) -> Result<(u16, String)> {
        self.with_retries(
            r,
            |status, body: &String| Some(Error::Api(Problem::from_response(status, body)).to_string()),
            |node| {
                let changed = match txn.as_deref_mut() {
                    Some(t) => self.attach(node, r, t)?,
                    None => None,
                };
                let r = changed.as_ref().unwrap_or(r);
                let resp = self.request(&agent_of(&self.inner.agent), node, r, tp).inspect_err(|_| {
                    // Asked again on the next connection.
                    self.inner.caps.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(node);
                })?;
                let status = resp.status().as_u16();
                let after = retry_after(resp.headers());
                let primary = resp.headers().get("oliviadb-primary").and_then(|v| v.to_str().ok()).map(String::from);
                if (300..400).contains(&status) {
                    return Ok(Try::Done(status, redirected(status, resp.headers())));
                }
                let body =
                    resp.into_body()
                        .read_to_string()
                        .map_err(|e| if r.read { Error::io(e.to_string()) } else { Error::io(format!("reading the answer: {e}")) })?;
                if status == 503 {
                    self.leave(&Problem::from_response(status, &body));
                }
                if status >= 400 && Problem::from_response(status, &body).retryable {
                    let primary = primary.or_else(|| Problem::from_response(status, &body).primary().map(String::from));
                    return Ok(Try::Again(status, body, after, primary));
                }
                Ok(Try::Done(status, body))
            },
        )
    }

    /// Send and decode: 2xx as `R`, an error status as [`Error::Api`].
    pub(crate) fn call<R: serde::de::DeserializeOwned>(&self, r: Req) -> Result<R> {
        let (status, body) = self.execute(&r)?;
        crate::typed::decode(r.method, &r.path, status, &body)
    }

    /// A GET with `Accept: text/event-stream` that stays open: the reader of its body.
    pub(crate) fn open_stream(&self, path: &str, last_event_id: Option<&str>) -> Result<Box<dyn Read + Send>> {
        check_path(path)?;
        let mut r = Req::get(path.to_string());
        r.headers.push(("accept", "text/event-stream".into()));
        if let Some(id) = last_event_id {
            r.headers.push(("last-event-id", id.to_string()));
        }
        let tp = self.inner.traceparent.as_ref().and_then(Traceparent::get);
        let (_, reader) = self.with_retries(
            &r,
            |_, _| None,
            |node| {
                let resp = self.request(&agent_of(&self.inner.stream_agent), node, &r, tp.as_deref())?;
                let status = resp.status().as_u16();
                if (200..300).contains(&status) {
                    let reader: Box<dyn Read + Send> = Box::new(resp.into_body().into_reader());
                    return Ok(Try::Done(status, Ok(reader)));
                }
                let after = retry_after(resp.headers());
                let primary = resp.headers().get("oliviadb-primary").and_then(|v| v.to_str().ok()).map(String::from);
                let body =
                    if (300..400).contains(&status) { redirected(status, resp.headers()) } else { resp.into_body().read_to_string().unwrap_or_default() };
                let p = Problem::from_response(status, &body);
                self.leave(&p);
                if p.retryable {
                    return Ok(Try::Again(status, body, after, primary.or(p.primary().map(String::from))));
                }
                Ok(Try::Done(status, Err(Error::Api(p))))
            },
        )?;
        reader
    }
}

impl Transport for Client {
    fn owned(&self) -> Option<Box<dyn Transport + Send + Sync>> {
        Some(Box::new(self.clone()))
    }

    /// Generated clients send through this: retries and failover as for the client's
    /// own calls (a GET and a `POST` route that only reads are reads; any other request is
    /// sent again only when it was not done).
    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        let r = Req { method, path: path.to_string(), body: body.map(String::from), headers: vec![], read: is_read(method, path) };
        self.execute(&r)
    }

    fn send_idempotent(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        let r = Req { method, path: path.to_string(), body: body.map(String::from), headers: vec![], read: true };
        self.execute(&r)
    }

    fn send_keyed(&self, method: &str, path: &str, body: Option<&str>, key: &str) -> Result<(u16, String)> {
        let headers = vec![("idempotency-key", key.to_string())];
        let r = Req { method, path: path.to_string(), body: body.map(String::from), headers, read: true };
        self.execute(&r)
    }

    fn send_handled(&self, method: &str, path: &str, body: Option<&str>, txn_id: &str) -> Result<(u16, String)> {
        let headers = vec![(txnid::HEADER, txn_id.to_string())];
        let r = Req { method, path: path.to_string(), body: body.map(String::from), headers, read: method == "GET" };
        self.execute(&r)
    }
}
