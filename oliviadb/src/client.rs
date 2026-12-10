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
use crate::typed::Transport;
use std::io::Read;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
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
    max_wait: Duration,
    traceparent: Option<String>,
    agent: ureq::Agent,
    stream_agent: ureq::Agent,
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
    max_wait: Duration,
    traceparent: Option<String>,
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

    /// The longest wait between two tries (default 30 s), whatever `Retry-After` says.
    pub fn max_retry_wait(mut self, d: Duration) -> Self {
        self.max_wait = d;
        self
    }

    /// A W3C `traceparent` sent with every request (the server echoes it and logs it).
    pub fn traceparent(mut self, t: &str) -> Self {
        self.traceparent = Some(t.to_string());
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
                max_wait: self.max_wait,
                traceparent: self.traceparent,
                agent,
                stream_agent,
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

/// What one try gave.
enum Try<R> {
    Done(u16, R),
    /// A retryable answer: its status, body, `Retry-After` seconds and named primary.
    Again(u16, String, Option<f64>, Option<String>),
}

fn classify(e: ureq::Error) -> Error {
    use ureq::Error as U;
    match e {
        U::HostNotFound | U::ConnectionFailed | U::BadUri(_) => Error::Connect(e.to_string()),
        U::Timeout(t) if matches!(t, ureq::Timeout::Resolve | ureq::Timeout::Connect) => Error::Connect(format!("timeout: {t}")),
        U::Io(ref io) if matches!(io.kind(), std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::NotFound) => {
            Error::Connect(e.to_string())
        }
        other => Error::Io(other.to_string()),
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
            max_wait: Duration::from_secs(30),
            traceparent: None,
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

    fn request(&self, agent: &ureq::Agent, node: &str, r: &Req, extra: &[(&'static str, String)]) -> Result<ureq::http::Response<ureq::Body>> {
        let mut b = ureq::http::Request::builder()
            .method(r.method)
            .uri(format!("{node}{}", r.path))
            .header("authorization", &self.inner.auth)
            .header("user-agent", concat!("oliviadb-rust/", env!("CARGO_PKG_VERSION")));
        if let Some(t) = &self.inner.traceparent {
            b = b.header("traceparent", t);
        }
        for (k, v) in r.headers.iter().chain(extra) {
            b = b.header(*k, v);
        }
        let resp = match &r.body {
            Some(body) => agent.run(b.header("content-type", "application/json").body(body.clone()).map_err(|e| Error::Config(e.to_string()))?),
            None => agent.run(b.body(()).map_err(|e| Error::Config(e.to_string()))?),
        };
        resp.map_err(classify)
    }

    /// The retry loop around `once`, which sends to a node and gives the status and the
    /// result of a non-retryable answer.
    fn with_retries<R>(&self, r: &Req, mut once: impl FnMut(&str) -> Result<Try<R>>) -> Result<(u16, R)> {
        let n = self.inner.nodes.len();
        let budget = self.inner.retries as usize * n;
        let mut attempt = 0usize;
        loop {
            let cur = self.inner.cur.load(Ordering::Relaxed) % n;
            let node = &self.inner.nodes[cur];
            let failed = match once(node) {
                Ok(Try::Done(status, v)) => return Ok((status, v)),
                Ok(Try::Again(status, body, after, primary)) => {
                    if attempt >= budget {
                        return Err(Error::Api(Problem::from_response(status, &body)));
                    }
                    let next = primary.as_deref().map(|p| p.trim_end_matches('/')).and_then(|p| self.inner.nodes.iter().position(|x| x == p));
                    let next = next.unwrap_or((cur + 1) % n);
                    Some((next, after.unwrap_or(1.0)))
                }
                Err(e @ Error::Connect(_)) => {
                    if attempt >= budget {
                        return Err(e);
                    }
                    Some(((cur + 1) % n, 0.2))
                }
                Err(e @ Error::Io(_)) if r.read => {
                    if attempt >= budget {
                        return Err(e);
                    }
                    Some(((cur + 1) % n, 0.2))
                }
                Err(e) => return Err(e),
            };
            let (next, wait) = failed.unwrap();
            attempt += 1;
            // Another node is tried at once; the same node (or the first again after a
            // round of all) after the wait, longer each round.
            if next == cur || attempt % n == 0 {
                let secs = (wait * (attempt / n).max(1) as f64).min(self.inner.max_wait.as_secs_f64());
                std::thread::sleep(Duration::from_secs_f64(secs.max(0.0)));
            }
            let _ = self.inner.cur.compare_exchange(cur, next, Ordering::Relaxed, Ordering::Relaxed);
        }
    }

    /// Send a request with retries and failover: the final status and body.
    pub(crate) fn execute(&self, r: &Req) -> Result<(u16, String)> {
        self.with_retries(r, |node| {
            let resp = self.request(&self.inner.agent, node, r, &[])?;
            let status = resp.status().as_u16();
            let after = resp.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<f64>().ok());
            let primary = resp.headers().get("oliviadb-primary").and_then(|v| v.to_str().ok()).map(String::from);
            let body =
                resp.into_body().read_to_string().map_err(|e| if r.read { Error::Io(e.to_string()) } else { Error::Io(format!("reading the answer: {e}")) })?;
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
        let (_, reader) = self.with_retries(&r, |node| {
            let resp = self.request(&self.inner.stream_agent, node, &r, &[])?;
            let status = resp.status().as_u16();
            if (200..300).contains(&status) {
                let reader: Box<dyn Read + Send> = Box::new(resp.into_body().into_reader());
                return Ok(Try::Done(status, Ok(reader)));
            }
            let after = resp.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<f64>().ok());
            let primary = resp.headers().get("oliviadb-primary").and_then(|v| v.to_str().ok()).map(String::from);
            let body = resp.into_body().read_to_string().unwrap_or_default();
            let p = Problem::from_response(status, &body);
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
    /// own calls (a GET is a read; any other method is sent again only when it was not
    /// done).
    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        let r = Req { method, path: path.to_string(), body: body.map(String::from), headers: vec![], read: method == "GET" };
        self.execute(&r)
    }
}
