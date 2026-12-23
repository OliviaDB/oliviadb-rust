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

use crate::error::{Error, Problem, Result};
use crate::trace::{self, Protocol, RequestEvent, RequestHook, RetryEvent, RetryHook, Traceparent};
use crate::typed::Transport;
use std::io::Read;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::sync::RwLock;
use std::time::Duration;

/// A client of one OliviaDB installation (one server, or every node of an HA pair).
/// Cheap to clone; clones share the node they currently use.
///
/// **Concurrency.** `Client` is `Send + Sync`: build one per process (per installation) and
/// share it, by reference or by clone, across threads; requests of different threads run at
/// the same time and each gets its own answer. Its HTTP connections are kept and reused
/// (ureq's agent pools them), so do not put clients in a pool of your own and do not build one
/// per request. The calls block the calling thread; from async code run them on a blocking
/// thread (`tokio::task::spawn_blocking`).
///
/// **Lifecycle.** Nothing to open or close: connections are made when needed. After a server
/// restart the next request connects again; with several nodes a refused connection or a 503
/// moves the client to the node the answer names as primary (failover), under the retry
/// contract above. A watch's event stream ([`crate::EventStream`]) resumes by itself from its
/// last event id.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

struct Inner {
    nodes: Vec<String>,
    cur: AtomicUsize,
    auth: String,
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
}

/// How a [`Client`] is set up: [`Client::builder`].
pub struct Builder {
    nodes: Vec<String>,
    auth: Option<String>,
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
        self.auth = Some(format!("Bearer {token}"));
        self
    }

    /// An API key (development), sent as `Authorization: Token`.
    pub fn api_key(mut self, key: &str) -> Self {
        self.auth = Some(format!("Token {key}"));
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
                ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::Specific(Arc::new(certs))).build()
            }
            None => ureq::tls::TlsConfig::default(),
        };
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .tls_config(tls.clone())
            .timeout_connect(Some(self.connect_timeout))
            .timeout_global(Some(self.timeout))
            .build()
            .into();
        let stream_agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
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
        "detail": format!("{} {}: no answer ({e})", r.method, r.path), "retryable": true});
    Error::Api(Problem::from_response(503, &p.to_string()))
}

/// The wait an answer asks for, in seconds: `retry-after-ms`, the exact wait of a 429 (its
/// `Retry-After` is whole seconds, at least 1), else `Retry-After` (OliviaDB/oliviadb#319).
/// The flag says that the wait is the exact one: it is not made longer by the rounds of retries.
fn retry_after(h: &ureq::http::HeaderMap) -> Option<(f64, bool)> {
    let num = |name: &str| h.get(name).and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<f64>().ok());
    num("retry-after-ms").filter(|ms| *ms >= 0.0).map(|ms| (ms / 1000.0, true)).or_else(|| num("retry-after").map(|s| (s, false)))
}

/// The first 429 is logged at WARNING (`tracing` event with the feature, else standard error), once
/// per client: a service over the server's request rate otherwise only sees slow calls
/// (OliviaDB/oliviadb#319).
fn warn_rate_limited(inner: &Inner, method: &str, path: &str) {
    if !inner.warned_429.swap(true, Ordering::Relaxed) {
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

fn agent_of(a: &RwLock<ureq::Agent>) -> ureq::Agent {
    a.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Bodies above this size are sent after the server's `100 Continue` (or its refusal).
const EXPECT_CONTINUE_BYTES: usize = 64 * 1024;

fn classify(e: ureq::Error) -> Error {
    use ureq::Error as U;
    match e {
        U::HostNotFound | U::ConnectionFailed | U::BadUri(_) => Error::connect(e.to_string()),
        U::Timeout(t) if matches!(t, ureq::Timeout::Resolve | ureq::Timeout::Connect) => Error::connect(format!("timeout: {t}")),
        U::Io(io) if matches!(io.kind(), std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::NotFound) => {
            Error::connect(io)
        }
        other => Error::io(other.to_string()),
    }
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

    fn request(&self, agent: &ureq::Agent, node: &str, r: &Req, tp: Option<&str>) -> Result<ureq::http::Response<ureq::Body>> {
        let mut b = ureq::http::Request::builder()
            .method(r.method)
            .uri(format!("{node}{}", r.path))
            .header("authorization", &self.inner.auth)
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
        resp.map_err(classify)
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
    fn with_retries<R>(&self, r: &Req, mut once: impl FnMut(&str) -> Result<Try<R>>) -> Result<(u16, R)> {
        let n = self.inner.nodes.len();
        let budget = self.inner.retries as usize * n;
        let deadline = std::time::Instant::now() + self.inner.retry_for;
        let mut attempt = 0usize;
        // Failing over takes seconds: a count of attempts alone gave up before it was done.
        let spent = |attempt: usize| attempt >= budget && std::time::Instant::now() >= deadline;
        loop {
            let cur = self.inner.cur.load(Ordering::Relaxed) % n;
            let node = &self.inner.nodes[cur];
            let failed = match once(node) {
                Ok(Try::Done(status, v)) => return Ok((status, v)),
                Ok(Try::Again(status, body, after, primary)) => {
                    if spent(attempt) {
                        return Err(Error::Api(Problem::from_response(status, &body)));
                    }
                    if status == 429 {
                        warn_rate_limited(&self.inner, r.method, &r.path);
                    }
                    let next = primary.as_deref().map(|p| p.trim_end_matches('/')).and_then(|p| self.inner.nodes.iter().position(|x| x == p));
                    let next = next.unwrap_or((cur + 1) % n);
                    (next, after.unwrap_or((1.0, false)), Error::Api(Problem::from_response(status, &body)))
                }
                Err(e @ Error::Connect(_)) => {
                    if spent(attempt) {
                        return Err(e);
                    }
                    ((cur + 1) % n, (0.2, false), e)
                }
                Err(e @ Error::Io(_)) if r.read => {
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
                Duration::from_secs_f64((wait * if exact { 1.0 } else { (attempt / n).max(1) as f64 }).min(self.inner.max_wait.as_secs_f64()).max(0.0))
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

    /// Send a request with retries and failover: the final status and body.
    pub(crate) fn execute(&self, r: &Req) -> Result<(u16, String)> {
        let tp = self.inner.traceparent.as_ref().and_then(Traceparent::get);
        let t0 = std::time::Instant::now();
        let out = self.execute_with(r, tp.as_deref());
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

    fn execute_with(&self, r: &Req, tp: Option<&str>) -> Result<(u16, String)> {
        self.with_retries(r, |node| {
            let resp = self.request(&agent_of(&self.inner.agent), node, r, tp)?;
            let status = resp.status().as_u16();
            let after = retry_after(resp.headers());
            let primary = resp.headers().get("oliviadb-primary").and_then(|v| v.to_str().ok()).map(String::from);
            let body =
                resp.into_body().read_to_string().map_err(|e| if r.read { Error::io(e.to_string()) } else { Error::io(format!("reading the answer: {e}")) })?;
            if status == 503 {
                self.leave(&Problem::from_response(status, &body));
            }
            if status >= 400 && Problem::from_response(status, &body).retryable {
                let primary = primary.or_else(|| Problem::from_response(status, &body).primary().map(String::from));
                return Ok(Try::Again(status, body, after, primary));
            }
            Ok(Try::Done(status, body))
        })
    }

    /// Send and decode: 2xx as `R`, an error status as [`Error::Api`].
    pub(crate) fn call<R: serde::de::DeserializeOwned>(&self, r: Req) -> Result<R> {
        let (status, body) = self.execute(&r)?;
        crate::typed::decode(r.method, &r.path, status, &body)
    }

    /// A GET with `Accept: text/event-stream` that stays open: the reader of its body.
    pub(crate) fn open_stream(&self, path: &str, last_event_id: Option<&str>) -> Result<Box<dyn Read + Send>> {
        let mut r = Req::get(path.to_string());
        r.headers.push(("accept", "text/event-stream".into()));
        if let Some(id) = last_event_id {
            r.headers.push(("last-event-id", id.to_string()));
        }
        let tp = self.inner.traceparent.as_ref().and_then(Traceparent::get);
        let (_, reader) = self.with_retries(&r, |node| {
            let resp = self.request(&agent_of(&self.inner.stream_agent), node, &r, tp.as_deref())?;
            let status = resp.status().as_u16();
            if (200..300).contains(&status) {
                let reader: Box<dyn Read + Send> = Box::new(resp.into_body().into_reader());
                return Ok(Try::Done(status, Ok(reader)));
            }
            let after = retry_after(resp.headers());
            let primary = resp.headers().get("oliviadb-primary").and_then(|v| v.to_str().ok()).map(String::from);
            let body = resp.into_body().read_to_string().unwrap_or_default();
            let p = Problem::from_response(status, &body);
            self.leave(&p);
            if p.retryable {
                return Ok(Try::Again(status, body, after, primary.or(p.primary().map(String::from))));
            }
            Ok(Try::Done(status, Err(Error::Api(p))))
        })?;
        reader
    }
}

impl Transport for Client {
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
}
