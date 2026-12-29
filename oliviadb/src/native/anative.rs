// SPDX-License-Identifier: Apache-2.0
//! The native protocol on tokio (feature `async`; OliviaDB/oliviadb#105): [`AsyncNative`] is
//! [`super::Native`] without a thread per connection or per request. One tokio task reads the
//! socket and one writes it; a request is an `async fn` that registers a stream, queues its frame
//! and awaits its answer, so thousands of requests share one connection and one runtime worker.
//!
//! **Cancellation.** Dropping the future of a request that is waiting for its answer (a
//! `tokio::time::timeout`, a `select!` that chose another branch) sends CANCEL for its stream
//! (spec `native-protocol.md` section 3), so the server stops the work, and a change stream
//! ([`AsyncChanges`], a [`futures_core::Stream`]) cancels when it is dropped. A write whose future
//! was dropped may still have been applied (the frame was queued, perhaps sent): read before you
//! write it again.
//!
//! **Retries** are those of [`super::Native::reconnecting`]: a request that was not sent, and a read
//! that got no answer, are sent again on a new connection; a write that got no answer is never
//! sent again ([`Error::Io`], outcome unknown). The wait between failed connects is
//! `tokio::time::sleep`, so it holds no thread. The typed DSL ([`crate::dsl::Db`]) is blocking; for
//! it [`crate::aio::AsyncDb`] runs requests on the blocking pool (docs/gaps: typed requests over
//! `AsyncNative` are not there yet).
//!
//! ```no_run
//! # async fn f() -> oliviadb::Result<()> {
//! use oliviadb::native::AsyncNative;
//! let db = AsyncNative::connect_tcp("localhost:7655", "token", "my-api-key").await?;
//! let rows = db.get("Customer/C1", &[("tree", "true")]).await?;
//! for n in rows.nodes() {
//!     let _ = n?;
//! }
//! # Ok(()) }
//! ```

use super::*;
use crate::TokenSource;
use futures_core::Stream;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use tokio::task::AbortHandle;

/// What a reconnecting connection authenticates with.
#[derive(Clone)]
enum Credential {
    Fixed(String, String),
    Source(TokenSource),
}

/// What a connection shares between its handles and its two tasks.
struct AInner {
    /// `host:port` of the server, for the text of errors.
    at: String,
    /// Frames for the writer task.
    out: UnboundedSender<Vec<u8>>,
    streams: Mutex<AStreams>,
    next: AtomicU32,
    max_frame: u32,
    /// Whether the server sends STARTED first on a change stream (see the sync client).
    change_started: bool,
    ready: super::Ready,
    /// Whether the server does credit for change streams.
    credit: bool,
    /// One permit per request the server accepts in flight; closed when the connection ends.
    slots: Arc<Semaphore>,
    /// Ends the reader (and with it the connection) when the writer failed.
    kill: Notify,
    /// Writer layouts a descriptor described, by id (as [`Native::layout_fields`]).
    layouts: Mutex<HashMap<String, LayoutFields>>,
    /// The source of the token this connection was opened with, and that token.
    token: std::sync::OnceLock<(TokenSource, String)>,
}

/// The sending side of a stream's queue, with the bound of a change stream when it has one
/// (as the blocking client's `Tx`).
#[derive(Clone)]
struct ATx {
    tx: UnboundedSender<Received>,
    bound: Option<(Arc<AtomicUsize>, usize)>,
}

impl ATx {
    fn send(&self, r: Received) -> std::result::Result<(), tokio::sync::mpsc::error::SendError<Received>> {
        if let Some((n, _)) = &self.bound {
            n.fetch_add(1, Ordering::AcqRel);
        }
        self.tx.send(r)
    }

    fn is_full(&self) -> bool {
        self.bound.as_ref().is_some_and(|(n, cap)| n.load(Ordering::Acquire) >= *cap)
    }
}

#[derive(Default)]
struct AStreams {
    open: HashMap<u32, ATx>,
    closed: Option<String>,
}

impl AInner {
    fn lock(&self) -> std::sync::MutexGuard<'_, AStreams> {
        self.streams.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The connection ended for `why`: every request in flight is told, later ones fail at once.
    fn end(&self, why: String) {
        let mut st = self.lock();
        let why = st.closed.get_or_insert_with(|| format!("{}: {why}", self.at)).clone();
        for (_, tx) in st.open.drain() {
            let _ = tx.send(Received::Closed(why.clone()));
        }
        drop(st);
        self.slots.close();
        self.kill.notify_one();
    }

    fn is_closed(&self) -> bool {
        self.lock().closed.is_some()
    }
}

/// The tasks of a connection; ended when the last handle goes.
struct AHandle {
    inner: Arc<AInner>,
    tasks: Vec<AbortHandle>,
}

impl Drop for AHandle {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

type AConnector = Box<dyn Fn() -> Pin<Box<dyn Future<Output = Result<AsyncNative>> + Send>> + Send + Sync>;

struct ACell {
    cur: RwLock<Arc<AHandle>>,
    connector: Option<AConnector>,
    timeout_ms: AtomicU64,
    closed_by_client: AtomicBool,
    /// How long a request is tried again, and the connector's next node.
    retry: Retry,
    good: Option<(Arc<std::sync::atomic::AtomicUsize>, usize)>,
    /// One reconnect at a time; the consecutive failed connects (back-off).
    reconnect: tokio::sync::Mutex<u32>,
    /// Tracing and lifecycle hooks ([`AsyncNative::observe`]).
    observe: RwLock<Observe>,
}

/// A native-protocol connection on tokio: cheap to clone, shared by any number of tasks (see the
/// [native module](crate::native)). The methods are those of [`Native`] as `async fn`s and return the same
/// [`Rows`] and [`Change`]s.
#[derive(Clone)]
pub struct AsyncNative {
    c: Arc<ACell>,
}

impl std::fmt::Debug for AsyncNative {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AsyncNative").field("closed", &self.handle().inner.lock().closed).finish()
    }
}

/// One frame (as [`read_frame`], on a tokio reader).
async fn read_frame_async<R: AsyncRead + Unpin>(rd: &mut R, buf: &mut Vec<u8>, max_frame: u32) -> std::io::Result<Option<(u8, u8, Vec<u8>)>> {
    let mut c = vec![0u8; 64 << 10];
    loop {
        super::tls_alert(buf)?;
        if buf.len() >= 4 {
            let len = u32::from_be_bytes(buf[..4].try_into().unwrap()) as usize;
            if len < 6 {
                return Err(std::io::Error::other("a frame shorter than its header"));
            }
            let total = 4usize.checked_add(len).ok_or_else(|| std::io::Error::other("a frame length that overflows"))?;
            if buf.len() >= 6 {
                check_length(len, buf[4], buf[5], max_frame)?;
            }
            if buf.len() >= total {
                let f: Vec<u8> = buf.drain(..total).collect();
                return Ok(Some((f[4], f[5], f[6..].to_vec())));
            }
        }
        let n = rd.read(&mut c).await?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&c[..n]);
    }
}

/// A request in flight: its stream, its answers, and the slot it holds. Dropped before the
/// last frame came, it cancels the stream on the server.
struct Pending {
    h: Arc<AHandle>,
    stream: u32,
    rx: UnboundedReceiver<Received>,
    done: bool,
    _slot: OwnedSemaphorePermit,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.h.inner.lock().open.remove(&self.stream);
        if !self.done {
            let _ = self.h.inner.out.send(frame(op::CANCEL, 0, &self.stream.to_be_bytes()));
        }
    }
}

impl Pending {
    /// The next frame, waiting at most `ms` milliseconds (0: without limit). A request that waited
    /// too long is cancelled when this is dropped.
    async fn next(&mut self, ms: u64) -> Result<Received> {
        let r = if ms == 0 {
            self.rx.recv().await
        } else {
            let at = &self.h.inner.at;
            tokio::time::timeout(Duration::from_millis(ms), self.rx.recv())
                .await
                .map_err(|_| Error::io(format!("{at}: timed out: no answer within {ms} ms")))?
        };
        match r {
            Some(r) => Ok(r),
            None => Err(Error::io("the connection's reader ended")),
        }
    }
}

impl AsyncNative {
    fn from_handle(h: Arc<AHandle>, connector: Option<AConnector>, retry: Retry, good: Option<(Arc<std::sync::atomic::AtomicUsize>, usize)>) -> AsyncNative {
        AsyncNative {
            c: Arc::new(ACell {
                cur: RwLock::new(h),
                connector,
                timeout_ms: AtomicU64::new(TIMEOUT.as_millis() as u64),
                closed_by_client: AtomicBool::new(false),
                retry,
                good,
                reconnect: tokio::sync::Mutex::new(0),
                observe: RwLock::new(Observe::default()),
            }),
        }
    }

    fn handle(&self) -> Arc<AHandle> {
        self.c.cur.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Connects over TCP and authenticates (`scheme` `token` or `basic`...), with the limit
    /// [`CONNECT_TIMEOUT`] for the connection and the handshake together.
    pub async fn connect_tcp(addr: &str, scheme: &str, credential: &str) -> Result<AsyncNative> {
        AsyncNative::connect_tcp_timeout(addr, scheme, credential, CONNECT_TIMEOUT).await
    }

    /// [`AsyncNative::connect_tcp`] with a time limit; it is also the limit of each write after
    /// the handshake (a peer that stopped reading ends the connection, as for [`Native`]).
    pub async fn connect_tcp_timeout(addr: &str, scheme: &str, credential: &str, timeout: Duration) -> Result<AsyncNative> {
        within(addr, timeout, async {
            let s = tokio::net::TcpStream::connect(addr).await.map_err(|e| Error::Connect(Cause::io_in(addr, e)))?;
            let _ = s.set_nodelay(true);
            AsyncNative::start(s, scheme, credential, timeout, addr).await
        })
        .await
    }

    /// Connects over TLS (ALPN `oliviadb/1`, certificate and name verified as
    /// [`Native::connect_tls`] does).
    #[cfg(feature = "async-tls")]
    pub async fn connect_tls(addr: &str, tls: &TlsOptions, scheme: &str, credential: &str) -> Result<AsyncNative> {
        AsyncNative::connect_tls_timeout(addr, tls, scheme, credential, CONNECT_TIMEOUT).await
    }

    #[cfg(feature = "async-tls")]
    /// Connects over TLS with ALPN `oliviadb/1` and authenticates within `timeout`.
    pub async fn connect_tls_timeout(addr: &str, tls: &TlsOptions, scheme: &str, credential: &str, timeout: Duration) -> Result<AsyncNative> {
        let (cfg, name) = tls::client_config(addr, tls)?;
        within(addr, timeout, async {
            let s = tokio::net::TcpStream::connect(addr).await.map_err(|e| Error::Connect(Cause::io_in(addr, e)))?;
            let _ = s.set_nodelay(true);
            let t = tokio_rustls::TlsConnector::from(cfg).connect(name, s).await.map_err(|e| tls::handshake_error(addr, e))?;
            tls::check_alpn(addr, t.get_ref().1.alpn_protocol())?;
            AsyncNative::start(t, scheme, credential, timeout, addr).await
        })
        .await
    }

    /// [`AsyncNative::connect_tcp`] with the access token a [`TokenSource`] gives, as
    /// [`Native::connect_tcp_token`]. The function runs on tokio's blocking pool.
    pub async fn connect_tcp_token(addr: &str, source: &TokenSource) -> Result<AsyncNative> {
        AsyncNative::with_token(source, |token| async move { AsyncNative::connect_tcp(addr, "bearer", &token).await }).await
    }

    /// [`AsyncNative::connect_tcp_token`] over TLS.
    #[cfg(feature = "async-tls")]
    pub async fn connect_tls_token(addr: &str, tls: &TlsOptions, source: &TokenSource) -> Result<AsyncNative> {
        AsyncNative::with_token(source, |token| async move { AsyncNative::connect_tls(addr, tls, "bearer", &token).await }).await
    }

    /// [`AsyncNative::reconnecting_tcp`] with the access token a [`TokenSource`] gives, as
    /// [`Native::reconnecting_tcp_token`].
    pub async fn reconnecting_tcp_token(addrs: &[&str], source: &TokenSource) -> Result<AsyncNative> {
        AsyncNative::reconnecting_tcp_by(addrs, Credential::Source(source.clone()), CONNECT_TIMEOUT, Retry::default()).await
    }

    async fn with_token<F, Fut>(source: &TokenSource, connect: F) -> Result<AsyncNative>
    where
        F: Fn(String) -> Fut,
        Fut: Future<Output = Result<AsyncNative>>,
    {
        let mut token = source.get_async().await?;
        let n = match connect(token.clone()).await {
            Err(e) if e.status() == Some(401) => {
                source.rejected(&token);
                match source.get_async().await {
                    Ok(newer) if newer != token => {
                        token = newer;
                        connect(token.clone()).await?
                    }
                    _ => return Err(e),
                }
            }
            r => r?,
        };
        let _ = n.handle().inner.token.set((source.clone(), token));
        Ok(n)
    }

    /// Whether this connection is made again when it ends.
    pub(crate) fn reconnects(&self) -> bool {
        self.c.connector.is_some()
    }

    /// A connection that connects again by itself, as [`Native::reconnecting`]: `connector` makes
    /// a connection, and is called for the first request and whenever the connection has ended;
    /// after failed connects the wait doubles from 50 ms to 2 s (`tokio::time::sleep`).
    pub async fn reconnecting<F, Fut>(connector: F) -> Result<AsyncNative>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<AsyncNative>> + Send + 'static,
    {
        AsyncNative::over(Retry::default(), None, connector).await
    }

    /// [`AsyncNative::reconnecting`] that tries a request, and the first connect, again for `retry`.
    pub async fn reconnecting_with<F, Fut>(retry: Retry, connector: F) -> Result<AsyncNative>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<AsyncNative>> + Send + 'static,
    {
        AsyncNative::over(retry, None, connector).await
    }

    async fn over<F, Fut>(retry: Retry, good: Option<(Arc<std::sync::atomic::AtomicUsize>, usize)>, connector: F) -> Result<AsyncNative>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<AsyncNative>> + Send + 'static,
    {
        let nodes = good.as_ref().map_or(1, |(_, n)| *n);
        let start = std::time::Instant::now();
        let mut attempt = 0;
        let first = loop {
            match connector().await {
                Ok(n) => break n,
                Err(e) => {
                    attempt += 1;
                    if !tried_again(&e, false, false) || retry.spent(attempt, nodes, start) {
                        return Err(e);
                    }
                    tokio::time::sleep(retry_pause(attempt)).await;
                }
            }
        };
        let h = first.handle();
        Ok(AsyncNative::from_handle(h, Some(Box::new(move || Box::pin(connector()))), retry, good))
    }

    /// [`AsyncNative::reconnecting`] over TCP to the nodes of an HA pair in turn.
    pub async fn reconnecting_tcp(addrs: &[&str], scheme: &str, credential: &str) -> Result<AsyncNative> {
        AsyncNative::reconnecting_tcp_with(addrs, scheme, credential, CONNECT_TIMEOUT, Retry::default()).await
    }

    /// [`AsyncNative::reconnecting_tcp`] that tries a request again for `retry`.
    pub async fn reconnecting_tcp_with(addrs: &[&str], scheme: &str, credential: &str, timeout: Duration, retry: Retry) -> Result<AsyncNative> {
        AsyncNative::reconnecting_tcp_by(addrs, Credential::Fixed(scheme.to_string(), credential.to_string()), timeout, retry).await
    }

    async fn reconnecting_tcp_by(addrs: &[&str], credential: Credential, timeout: Duration, retry: Retry) -> Result<AsyncNative> {
        let addrs: Vec<String> = addrs.iter().map(|a| a.to_string()).collect();
        let good = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let nodes = (good.clone(), addrs.len().max(1));
        AsyncNative::over(retry, Some(nodes), move || {
            let (addrs, credential, good) = (addrs.clone(), credential.clone(), good.clone());
            async move {
                let mut last = Error::Config("no node address".into());
                let mut settled = None; // spec 2.1: stays the answer after one pass
                for k in 0..addrs.len() {
                    let i = (good.load(Ordering::Relaxed) + k) % addrs.len();
                    let connected = match &credential {
                        Credential::Fixed(scheme, c) => AsyncNative::connect_tcp_timeout(&addrs[i], scheme, c, timeout).await,
                        Credential::Source(source) => {
                            let addr = &addrs[i];
                            AsyncNative::with_token(source, |token| async move { AsyncNative::connect_tcp_timeout(addr, "bearer", &token, timeout).await })
                                .await
                        }
                    };
                    match connected {
                        Ok(n) => {
                            good.store(i, Ordering::Relaxed);
                            return Ok(n);
                        }
                        Err(e @ Error::Api(_)) => return Err(e),
                        Err(e) if !e.retryable() => settled = Some(e),
                        Err(e) => last = e,
                    }
                }
                Err(settled.unwrap_or(last))
            }
        })
        .await
    }

    async fn start<S>(stream: S, scheme: &str, credential: &str, write_timeout: Duration, at: &str) -> Result<AsyncNative>
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let (mut rd, mut wr) = tokio::io::split(stream);
        let failed = |e: std::io::Error| Error::Connect(Cause::io_in(format!("{at}: the handshake failed"), e));
        wr.write_all(&handshake_frames(scheme, credential)).await.map_err(failed)?;
        wr.flush().await.map_err(failed)?;
        let mut buf = vec![];
        let (mut max_frame, mut max_streams, mut change_started, mut credit) = (1u32 << 20, 1024usize, false, false);
        let mut ready = super::Ready::default();
        for want in [op::READY, op::AUTH_OK] {
            let (o, _, body) = read_frame_async(&mut rd, &mut buf, max_frame)
                .await
                .map_err(failed)?
                .ok_or_else(|| failed(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "closed during the handshake")))?;
            if o == op::ERROR {
                // The stream id is in front of the problem.
                return Err(problem(body.get(4..).unwrap_or_default()));
            }
            if o != want {
                return Err(Error::Decode(format!("opcode {o:#04x} in the handshake")));
            }
            if o == op::READY {
                if let Ok((f, st, cs, cr, r)) = parse_ready(&body) {
                    ready = r;
                    credit = cr;
                    max_frame = f;
                    change_started = cs;
                    if let Some(n) = st.filter(|n| *n > 0) {
                        max_streams = n;
                    }
                }
            }
        }
        let (out, mut queue) = unbounded_channel::<Vec<u8>>();
        let inner = Arc::new(AInner {
            at: at.to_string(),
            out,
            streams: Mutex::new(AStreams::default()),
            next: AtomicU32::new(3),
            max_frame,
            change_started,
            ready,
            credit,
            slots: Arc::new(Semaphore::new(max_streams)),
            kill: Notify::new(),
            layouts: Mutex::new(HashMap::new()),
            token: Default::default(),
        });
        // The reader: frames to their streams, descriptors kept in arrival order.
        let i2 = inner.clone();
        let reader = tokio::spawn(async move {
            let mut descs: Descs = Arc::new(HashMap::new());
            let why = loop {
                let got = tokio::select! {
                    r = read_frame_async(&mut rd, &mut buf, i2.max_frame) => r,
                    () = i2.kill.notified() => break "the connection was shut down".to_string(),
                };
                match got {
                    Ok(Some((o, flags, body))) => {
                        let stream = u32::from_be_bytes(buf_stream(&body));
                        let body = body[4..].to_vec();
                        match o {
                            op::DESCRIBE => match describe(&body) {
                                Ok((id, d)) => {
                                    let lf: Vec<(u32, String, String)> = d.fields.iter().map(|f| (f.number, f.name.clone(), f.type_text.clone())).collect();
                                    i2.layouts
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                                        .entry(d.layout.clone())
                                        .or_insert_with(|| Arc::new(lf));
                                    let mut m = (*descs).clone();
                                    m.insert(id, Arc::new(d));
                                    descs = Arc::new(m);
                                }
                                Err(e) => break e.to_string(),
                            },
                            op::UNDESCRIBE => {
                                if let Ok(id) = Rd::new(&body).varint() {
                                    let mut m = (*descs).clone();
                                    m.remove(&id);
                                    descs = Arc::new(m);
                                }
                            }
                            _ => {
                                let tx = i2.lock().open.get(&stream).cloned();
                                if let Some(tx) = tx {
                                    if tx.is_full() {
                                        // A change stream whose reader is behind: end it (the
                                        // frames queued stay readable) rather than grow.
                                        let cap = tx.bound.as_ref().map_or(0, |b| b.1);
                                        i2.lock().open.remove(&stream);
                                        let _ = i2.out.send(frame(op::CANCEL, 0, &stream.to_be_bytes()));
                                        let _ = tx.send(Received::Overflow(cap));
                                    } else {
                                        let _ = tx.send(Received::Frame(o, flags, body, descs.clone()));
                                    }
                                }
                            }
                        }
                    }
                    Ok(None) => break "the server closed the connection".to_string(),
                    Err(e) => break e.to_string(),
                }
            };
            i2.end(why);
        });
        // The writer: a write that does not finish within the limit ends the connection (the
        // next frame would follow a partial one).
        let i3 = inner.clone();
        let writer = tokio::spawn(async move {
            while let Some(f) = queue.recv().await {
                let sent = tokio::time::timeout(write_timeout, async {
                    wr.write_all(&f).await?;
                    wr.flush().await
                })
                .await;
                match sent {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => return i3.end(format!("write: {e}")),
                    Err(_) => return i3.end(format!("write: no progress within {} ms", write_timeout.as_millis())),
                }
            }
        });
        // The keep-alive: a PING after each quiet interval.
        let i4 = Arc::downgrade(&inner);
        let keepalive = tokio::spawn(async move {
            loop {
                tokio::time::sleep(KEEPALIVE).await;
                let Some(i) = i4.upgrade() else { return };
                if i.is_closed() {
                    return;
                }
                let mut ping = vec![];
                put_lp(&mut ping, b"");
                if i.out.send(frame(op::PING, 0, &ping)).is_err() {
                    return;
                }
            }
        });
        let h = Arc::new(AHandle { inner, tasks: vec![reader.abort_handle(), writer.abort_handle(), keepalive.abort_handle()] });
        Ok(AsyncNative::from_handle(h, None, Retry::default(), None))
    }

    /// Shuts the connection down: requests in flight and later ones fail with [`Error::Io`].
    pub fn close(&self) {
        self.c.closed_by_client.store(true, Ordering::Relaxed);
        self.handle().inner.end("closed by the client".into());
    }

    /// Whether the connection has ended (a reconnecting one connects again at the next request).
    pub fn is_closed(&self) -> bool {
        self.handle().inner.is_closed()
    }

    /// The fields of a writer layout a descriptor of this connection described (as
    /// [`Native::layout_fields`]).
    pub fn layout_fields(&self, id: &str) -> Option<LayoutFields> {
        self.handle().inner.layouts.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(id).cloned()
    }

    /// How long a request waits for its answer (default [`TIMEOUT`]); `None`: without limit.
    pub fn set_timeout(&self, d: Option<Duration>) {
        self.c.timeout_ms.store(d.map_or(0, |d| d.as_millis().clamp(1, u64::MAX as u128) as u64), Ordering::Relaxed);
    }

    async fn has_txn_ids(&self) -> Result<bool> {
        Ok(self.live().await?.inner.ready.txn_ids)
    }

    async fn live(&self) -> Result<Arc<AHandle>> {
        if self.c.closed_by_client.load(Ordering::Relaxed) {
            return Err(Error::Closed);
        }
        let h = self.handle();
        if self.c.connector.is_none() {
            return Ok(h);
        }
        if h.inner.is_closed() {
            return self.replace(&h).await;
        }
        // As the blocking client: moved before the token ends.
        if let Some((source, used)) = h.inner.token.get() {
            if source.get_async().await.is_ok_and(|now| now != *used) {
                return Ok(self.replace(&h).await.unwrap_or(h));
            }
        }
        Ok(h)
    }

    async fn replace(&self, old: &Arc<AHandle>) -> Result<Arc<AHandle>> {
        let mut failures = self.c.reconnect.lock().await;
        let cur = self.handle();
        if !Arc::ptr_eq(&cur, old) {
            return Ok(cur);
        }
        if self.c.closed_by_client.load(Ordering::Relaxed) {
            return Err(Error::Closed);
        }
        tokio::time::sleep(reconnect_backoff(*failures)).await;
        let hook = self.c.observe.read().unwrap_or_else(std::sync::PoisonError::into_inner).on_reconnect.clone();
        let told = |failures: u32, error: Option<&Error>| {
            if let Some(h) = &hook {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| h(&crate::trace::ReconnectEvent { failures, error })));
            }
        };
        let n = match (self.c.connector.as_ref().expect("a connector"))().await {
            Ok(n) => {
                told(*failures, None);
                *failures = 0;
                n
            }
            Err(e) => {
                told(*failures, Some(&e));
                *failures = failures.saturating_add(1);
                return Err(e);
            }
        };
        let h = n.handle();
        if self.c.closed_by_client.load(Ordering::Relaxed) {
            return Err(Error::Closed);
        }
        *self.c.cur.write().unwrap_or_else(std::sync::PoisonError::into_inner) = h.clone();
        Ok(h)
    }

    async fn request<T, F, Fut>(&self, mutating: bool, keyed: bool, f: F) -> Result<T>
    where
        F: Fn(Arc<AHandle>) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        if self.c.connector.is_none() {
            return f(self.live().await?).await;
        }
        let nodes = self.c.good.as_ref().map_or(1, |(_, n)| *n);
        let start = std::time::Instant::now();
        let mut attempt = 0;
        // A keyed write whose answer was lost: what the first copy said.
        let mut unknown: Option<String> = None;
        let mut reauthenticated = false;
        loop {
            let (h, e) = match self.live().await {
                Ok(h) => match f(h.clone()).await {
                    Ok(v) => return Ok(v),
                    Err(e) => (Some(h), e),
                },
                Err(e) => (None, e),
            };
            if self.c.closed_by_client.load(Ordering::Relaxed) {
                return Err(e);
            }
            if let Some(h) = h.as_ref().filter(|_| e.status() == Some(401) && !reauthenticated) {
                if let Some((source, used)) = h.inner.token.get() {
                    source.rejected(used);
                    if source.get_async().await.is_ok_and(|now| now != *used) {
                        reauthenticated = true;
                        let _ = self.replace(h).await;
                        continue;
                    }
                }
            }
            if !tried_again(&e, mutating, keyed) {
                return Err(match unknown {
                    Some(first) if e.retryable() || matches!(e, Error::Connect(_) | Error::Token(_)) || matches!(e.status(), Some(401 | 429 | 503)) => {
                        given_up(e, mutating, Some(first))
                    }
                    _ => e,
                });
            }
            if keyed && unknown.is_none() {
                match &e {
                    Error::Io(c) => unknown = Some(format!("{c}; the first copy got no answer")),
                    Error::Api(p) if p.status == 504 || p.short_kind() == "outcome-unknown" => {
                        unknown = Some(format!("the first copy answered {} {}: {}", p.status, p.short_kind(), p.detail));
                    }
                    _ => {}
                }
            }
            attempt += 1;
            if self.c.retry.spent(attempt, nodes, start) {
                return Err(given_up(e, mutating, unknown));
            }
            if let Some((good, n)) = self.c.good.as_ref().filter(|_| h.is_some()) {
                good.store((good.load(Ordering::Relaxed) + 1) % n, Ordering::Relaxed);
            }
            tokio::time::sleep(retry_pause(attempt)).await;
            if let Some(h) = h {
                let _ = self.replace(&h).await;
            }
        }
    }

    async fn send(h: &Arc<AHandle>, timeout_ms: u64, route: u8, path: &str, params: &[(&str, &str)], body: &[u8]) -> Result<Pending> {
        AsyncNative::send_bounded(h, timeout_ms, route, path, params, body, None).await.map(|(p, _)| p)
    }

    /// As [`AsyncNative::send`]; with `bound` the stream's queue holds at most that many frames
    /// (the counter of frames queued is returned for the reader to count off).
    async fn send_bounded(
        h: &Arc<AHandle>,
        timeout_ms: u64,
        route: u8,
        path: &str,
        params: &[(&str, &str)],
        body: &[u8],
        bound: Option<usize>,
    ) -> Result<(Pending, Arc<AtomicUsize>)> {
        let b = encode_request(route, path, params, body);
        let size = HEADER + b.len();
        if size > h.inner.max_frame as usize {
            let detail = format!("the request is {size} bytes; the server accepts frames of at most {} bytes (max_frame of READY)", h.inner.max_frame);
            return Err(Error::Api(Problem {
                kind: "https://olivia-db.com/problems/frame-too-large".into(),
                title: "frame too large".into(),
                status: 413,
                detail,
                ..Problem::default()
            }));
        }
        // At most `max_streams` requests in flight: wait for a slot (the wait ends with the
        // connection) rather than have the server answer 429.
        let acquired = h.inner.slots.clone().acquire_owned();
        let acquired = match timeout_ms {
            0 => acquired.await,
            ms => tokio::time::timeout(Duration::from_millis(ms), acquired).await.map_err(|_| {
                Error::connect(format!("{}: timed out before the request was sent: the server's max_streams requests are in flight", h.inner.at))
            })?,
        };
        let slot = acquired.map_err(|_| {
            let why = h.inner.lock().closed.clone().unwrap_or_default();
            Error::connect(format!("the connection is closed: {why}"))
        })?;
        let (tx, rx) = unbounded_channel();
        let queued = Arc::new(AtomicUsize::new(0));
        let tx = ATx { tx, bound: bound.map(|cap| (queued.clone(), cap)) };
        let s = {
            let mut st = h.inner.lock();
            if let Some(why) = &st.closed {
                // The request never left: nothing was applied.
                return Err(Error::connect(format!("the connection is closed: {why}")));
            }
            let s = h.inner.next.fetch_add(2, Ordering::Relaxed);
            st.open.insert(s, tx);
            s
        };
        let p = Pending { h: h.clone(), stream: s, rx, done: false, _slot: slot };
        if h.inner.out.send(frame(op::REQUEST, s, &b)).is_err() {
            return Err(Error::io("the connection's writer ended"));
        }
        Ok((p, queued))
    }

    /// Tracing hooks, as [`Native::observe`] (OliviaDB/oliviadb#111): `traceparent` is asked for
    /// each request and travels as its `traceparent` parameter; `on_request` is told of each call
    /// when it ends. Shared by the clones of this handle.
    pub fn observe(&self, traceparent: Option<Traceparent>, on_request: Option<RequestHook>) {
        let mut o = self.c.observe.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        o.traceparent = traceparent;
        o.on_request = on_request;
    }

    /// Another `on_request` hook next to the one [`AsyncNative::observe`] set (several listeners).
    pub fn add_listener(&self, f: impl for<'a> Fn(&RequestEvent<'a>) + Send + Sync + 'static) {
        let mut o = self.c.observe.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        o.on_request = Some(crate::trace::chain(o.on_request.take(), Arc::new(f)));
    }

    /// A hook told each time this connection is made again (see [`Native::on_reconnect`]).
    pub fn on_reconnect(&self, f: impl for<'a> Fn(&crate::trace::ReconnectEvent<'a>) + Send + Sync + 'static) {
        let mut o = self.c.observe.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        o.on_reconnect = Some(crate::trace::chain_reconnect(o.on_reconnect.take(), Arc::new(f)));
    }

    /// `f` with the request's `traceparent` among its parameters, and the event told when it ends.
    /// Dropping the future tells nothing (the call did not end).
    async fn observed<T, Fut>(
        &self,
        route: u8,
        path: &str,
        params: &[(&str, &str)],
        f: impl FnOnce(Vec<(String, String)>) -> Fut,
        status: impl Fn(&T) -> u16,
    ) -> Result<T>
    where
        Fut: Future<Output = Result<T>>,
    {
        let o = self.c.observe.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let mut p: Vec<(String, String)> = params.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        if o.traceparent.is_none() && o.on_request.is_none() {
            return f(p).await;
        }
        let tp = o.traceparent.as_ref().and_then(Traceparent::get);
        let t0 = std::time::Instant::now();
        if let Some(t) = &tp {
            p.push(("traceparent".into(), t.clone()));
        }
        let out = f(p).await;
        let (st, error) = match &out {
            Ok(v) => (status(v), None),
            Err(e) => (e.status().unwrap_or(0), Some(e)),
        };
        let name = route_name(route);
        crate::trace::emit(
            &o.on_request,
            &RequestEvent { protocol: Protocol::Native, method: &name, path, status: st, duration: t0.elapsed(), traceparent: tp.as_deref(), error },
        );
        out
    }

    async fn rows(&self, route: u8, path: &str, params: &[(&str, &str)], body: &[u8]) -> Result<Rows> {
        self.observed(
            route,
            path,
            params,
            |p| async move {
                let p: Vec<(&str, &str)> = p.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                self.rows0(route, path, &p, body).await
            },
            |_| 200,
        )
        .await
    }

    async fn rows0(&self, route: u8, path: &str, params: &[(&str, &str)], body: &[u8]) -> Result<Rows> {
        let ms = self.c.timeout_ms.load(Ordering::Relaxed);
        self.request(Native::mutating(route, params), Native::keyed(route, params), |h| async move {
            let mut p = AsyncNative::send(&h, self.c.timeout_ms.load(Ordering::Relaxed), route, path, params, body).await?;
            let mut rows = Rows { frames: vec![], version: None, next: None, base: String::new(), applied_through: None, tokens: None, cuts: BTreeMap::new() };
            loop {
                match p.next(ms).await? {
                    Received::Frame(op::ROWS, flags, b, d) => {
                        let (_, _, v, n, base, a, t, c) = Rows::head(&b)?;
                        if let Some(b) = base {
                            rows.base = b;
                        }
                        rows.frames.push((b, d));
                        if flags & MORE == 0 {
                            p.done = true;
                            (rows.version, rows.next, rows.applied_through, rows.tokens, rows.cuts) = (v, n, a, t, c);
                            return Ok(rows);
                        }
                    }
                    Received::Frame(op::ERROR, _, b, _) => {
                        p.done = true;
                        return Err(problem(&b));
                    }
                    Received::Frame(o, ..) => return Err(Error::Decode(format!("opcode {o:#04x} in a result"))),
                    Received::Overflow(_) => return Err(Error::io("a stream overflowed")),
                    Received::Closed(why) => {
                        p.done = true;
                        return Err(Error::io(why));
                    }
                }
            }
        })
        .await
    }

    async fn json(&self, route: u8, path: &str, params: &[(&str, &str)], body: &[u8]) -> Result<(u16, Value)> {
        self.observed(
            route,
            path,
            params,
            |p| async move {
                let p: Vec<(&str, &str)> = p.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                self.json0(route, path, &p, body).await
            },
            |v| v.0,
        )
        .await
    }

    async fn json0(&self, route: u8, path: &str, params: &[(&str, &str)], body: &[u8]) -> Result<(u16, Value)> {
        let ms = self.c.timeout_ms.load(Ordering::Relaxed);
        self.request(Native::mutating(route, params), Native::keyed(route, params), |h| async move {
            let mut p = AsyncNative::send(&h, self.c.timeout_ms.load(Ordering::Relaxed), route, path, params, body).await?;
            let r = p.next(ms).await?;
            p.done = true;
            match r {
                Received::Frame(op::JSON, _, b, _) => {
                    let mut r = Rd::new(&b);
                    let st = r.u16()?;
                    let text = r.lp()?;
                    if !(200..300).contains(&st) {
                        return Err(Error::Api(Problem::from_response(st, &String::from_utf8_lossy(text))));
                    }
                    Ok((st, serde_json::from_slice(text).map_err(|e| Error::Decode(e.to_string()))?))
                }
                Received::Frame(op::ERROR, _, b, _) => Err(problem(&b)),
                Received::Frame(o, ..) => Err(Error::Decode(format!("opcode {o:#04x} for a JSON response"))),
                Received::Closed(why) => Err(Error::io(why)),
                Received::Overflow(_) => Err(Error::io("a stream overflowed")),
            }
        })
        .await
    }

    /// `GET /v1/aggregates/{path}` (a node, `tree=true` with `each`, or a listing page).
    pub async fn get(&self, path: &str, params: &[(&str, &str)]) -> Result<Rows> {
        self.rows(0x01, path, params, b"").await
    }

    /// A count (`count=true`) of a listing (`lookup` false) or of a lookup (true).
    pub async fn count(&self, lookup: bool, path: &str, params: &[(&str, &str)]) -> Result<Value> {
        Ok(self.json(if lookup { 0x02 } else { 0x01 }, path, params, b"").await?.1)
    }

    /// `GET /v1/lookup/{index}`.
    pub async fn lookup(&self, index: &str, params: &[(&str, &str)]) -> Result<Rows> {
        self.rows(0x02, index, params, b"").await
    }

    /// `GET /v1/find/{type}`: see [`Native::find`]; FIND is a read, so a connection that ended is
    /// replaced and the request sent again.
    pub async fn find(&self, type_path: &str, by: &[&str], key: &[&str], params: &[(&str, &str)]) -> Result<(u16, Value)> {
        let p = Native::find_params(by, key, params)?;
        let p: Vec<(&str, &str)> = p.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        self.json(0x15, type_path, &p, b"").await
    }

    /// `POST /v1/search/{aggregate}`.
    pub async fn search(&self, aggregate: &str, body: &Value) -> Result<Rows> {
        self.rows(0x03, aggregate, &[], body.to_string().as_bytes()).await
    }

    /// `POST /v1/txn`: the HTTP route's status and answer.
    pub async fn txn(&self, body: &Value) -> Result<(u16, Value)> {
        match body["idempotency_key"].as_str() {
            Some(k) if !k.is_empty() => self.json(0x04, "", &[("idempotency-key", k)], body.to_string().as_bytes()).await,
            _ => {
                let (handle, text) = txn_handle(body, self.has_txn_ids().await?)?;
                self.json(0x04, "", &[], text.as_bytes()).await.map_err(|e| e.carrying(handle.as_deref()))
            }
        }
    }

    /// As [`Native::catalog`](super::Native::catalog).
    pub async fn catalog(&self) -> Result<(u16, Value)> {
        if !self.ready().await?.catalog_native {
            return Err(Error::NotSupported("the server lacks catalog.native: read the data catalog over HTTP".into()));
        }
        self.json(0x16, "", &[], b"").await
    }

    pub(crate) async fn ready(&self) -> Result<super::Ready> {
        Ok(self.live().await?.inner.ready)
    }

    /// `POST /v1/aggregates:batchGet`: several nodes in one snapshot.
    pub async fn batch_get(&self, body: &Value) -> Result<(u16, Value)> {
        self.json(0x12, "", &[], body.to_string().as_bytes()).await
    }

    /// `POST /v1/vector-search/{index}` (route `VECTOR_SEARCH`, spec `native-protocol.md` 4.1): a read.
    pub async fn vector_search(&self, index: &str, body: &Value) -> Result<(u16, Value)> {
        self.json(0x09, index, &[], body.to_string().as_bytes()).await
    }

    /// `POST`, `PATCH` or `DELETE /v1/aggregates/{path}`.
    pub async fn write(&self, method: &str, path: &str, body: &Value) -> Result<(u16, Value)> {
        if !self.has_txn_ids().await? {
            return self.json(0x05, path, &[("method", method)], body.to_string().as_bytes()).await;
        }
        self.write_handled(method, path, body, &crate::txnid::new_txn_id(&[path])).await
    }

    /// As [`crate::native::Native::write_handled`].
    pub async fn write_handled(&self, method: &str, path: &str, body: &Value, txn_id: &str) -> Result<(u16, Value)> {
        if !self.has_txn_ids().await? {
            return Err(crate::txnid::none());
        }
        let params = [("method", method), ("txn-id", txn_id)];
        self.json(0x05, path, &params, body.to_string().as_bytes()).await.map_err(|e| e.carrying(Some(txn_id)))
    }

    /// As [`crate::native::Native::outcome`].
    pub async fn outcome(&self, txn_id: &str) -> Result<Value> {
        match self.txn(&serde_json::json!({"lookup": true, "txn_id": txn_id})).await? {
            (st, v) if (200..300).contains(&st) => Ok(v),
            (st, v) => Err(Error::Api(Problem::from_response(st, &v.to_string()))),
        }
    }

    /// As [`crate::native::Native::write_keyed`].
    pub async fn write_keyed(&self, method: &str, path: &str, body: &Value, key: &str) -> Result<(u16, Value)> {
        self.json(0x05, path, &[("method", method), ("idempotency-key", key)], body.to_string().as_bytes()).await
    }

    /// A proposals route, as [`Native::proposal`].
    pub async fn proposal(&self, method: &str, path: &str, params: &[(&str, &str)], body: &Value) -> Result<(u16, Value)> {
        let mut p = vec![("method", method)];
        p.extend_from_slice(params);
        self.json(0x08, path, &p, body.to_string().as_bytes()).await
    }

    /// The change stream of native aggregates under `paths`, from a position (`start`, `now` or a
    /// record's), until the returned [`AsyncChanges`] is dropped (which cancels it).
    ///
    /// Credit-controlled as [`crate::native::Native::changes`]: the server sends at most
    /// [`DEFAULT_CHANGE_CREDIT`] records more than the reader has taken.
    pub async fn changes(&self, paths: &[&str], from: &str) -> Result<AsyncChanges> {
        self.changes_opened(paths, from, DEFAULT_CHANGE_CREDIT, DEFAULT_CHANGE_BUFFER).await
    }

    /// As [`AsyncNative::changes`] with at most `capacity` records (at least 1) held for the
    /// reader: the credit granted, and against a server without credit the bound of the queue.
    pub async fn changes_buffered(&self, paths: &[&str], from: &str, capacity: usize) -> Result<AsyncChanges> {
        self.changes_opened(paths, from, capacity, capacity).await
    }

    pub(crate) async fn changes_opened(&self, paths: &[&str], from: &str, window: usize, old_cap: usize) -> Result<AsyncChanges> {
        let joined = paths.join(" ");
        let window = window.clamp(1, u32::MAX as usize);
        self.request(false, false, |h| {
            let joined = &joined;
            async move {
                let credit = h.inner.credit;
                let n = window.to_string();
                let mut params = vec![("path", joined.as_str()), ("from", from)];
                if credit {
                    params.push(("credit", &n));
                }
                let cap = if credit { window.saturating_add(8) } else { old_cap.max(1) };
                let (mut p, queued) = AsyncNative::send_bounded(&h, self.c.timeout_ms.load(Ordering::Relaxed), 0x06, "", &params, b"", Some(cap)).await?;
                let grant = credit.then_some(Grant { window, taken: 0 });
                let mut start = None;
                if h.inner.change_started {
                    let ms = self.c.timeout_ms.load(Ordering::Relaxed);
                    let r = p.next(ms).await?;
                    queued.fetch_sub(1, Ordering::AcqRel);
                    match r {
                        Received::Frame(op::STARTED, _, b, _) => start = Some(Rd::new(&b).str()?.to_string()),
                        Received::Frame(op::ERROR, _, b, _) => {
                            p.done = true;
                            return Err(problem(&b));
                        }
                        Received::Closed(why) => return Err(super::lost_stream(&why)),
                        Received::Overflow(cap) => return Err(overflow_error(cap)),
                        Received::Frame(o, ..) => return Err(Error::Decode(format!("opcode {o:#04x} before STARTED"))),
                    }
                }
                Ok(AsyncChanges { p, finished: false, queued, start, grant })
            }
        })
        .await
    }
}

/// A change stream of an [`AsyncNative`]: a [`Stream`] of records as they come. Dropping it
/// cancels the stream on the server.
pub struct AsyncChanges {
    p: Pending,
    finished: bool,
    queued: Arc<AtomicUsize>,
    start: Option<String>,
    grant: Option<Grant>,
}

impl AsyncChanges {
    /// The position the stream starts after, fixed by the server before it answered (`STARTED`);
    /// `None` when the server did not confirm it (see [`crate::native::Changes::start_position`]).
    pub fn start_position(&self) -> Option<&str> {
        self.start.as_deref()
    }

    /// Whether the server confirmed the start.
    pub fn start_confirmed(&self) -> bool {
        self.start.is_some()
    }
}

impl Stream for AsyncChanges {
    type Item = Result<Change>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.finished {
            return Poll::Ready(None);
        }
        let r = match self.p.rx.poll_recv(cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(r) => r,
        };
        if r.is_some() {
            self.queued.fetch_sub(1, Ordering::AcqRel);
        }
        let item = match r {
            Some(Received::Frame(op::CHANGE, _, body, descs)) => {
                if let Some(n) = self.grant.as_mut().and_then(Grant::took) {
                    // A closed writer: the connection has ended, the next read says so.
                    let _ = self.p.h.inner.out.send(credit_frame(self.p.stream, n));
                }
                return Poll::Ready(Some(Ok(Change { body, descs })));
            }
            Some(Received::Frame(op::STARTED, ..)) => {
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            Some(Received::Frame(op::END, ..)) => None,
            Some(Received::Frame(op::ERROR, _, b, _)) => Some(Err(problem(&b))),
            Some(Received::Frame(o, ..)) => return Poll::Ready(Some(Err(Error::Decode(format!("opcode {o:#04x} in a change stream"))))),
            Some(Received::Closed(why)) => Some(Err(super::lost_stream(&why))),
            Some(Received::Overflow(cap)) => Some(Err(overflow_error(cap))),
            None => None,
        };
        self.finished = true;
        self.p.done = true;
        Poll::Ready(item)
    }
}

/// `f` within `timeout`: a connection or handshake that does not finish is [`Error::Connect`].
async fn within<T>(addr: &str, timeout: Duration, f: impl Future<Output = Result<T>>) -> Result<T> {
    match tokio::time::timeout(timeout, f).await {
        Ok(r) => r,
        Err(_) => Err(Error::connect(format!("{addr}: timed out: no connection and handshake within {} ms", timeout.as_millis()))),
    }
}

#[cfg(test)]
#[allow(deprecated)] // tests AsyncConn layout decoding via API 1 Db
mod tests {
    use super::*;
    use crate::dsl::{AsyncConn, Db, Raw};
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// spec/sdk-dsl.md 1: the `async` connection cannot ask for a layout while it decodes. With the
    /// model's layout not cached, a name the server numbers differently is refused, never read by
    /// number; what was read cannot then be written back. With it cached, the node reads.
    #[tokio::test]
    async fn without_the_models_layout_an_async_connection_refuses_a_name_numbered_elsewhere() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let (requests, mut seen) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let frame = |op: u8, body: &[u8]| {
                let mut f = ((6 + body.len()) as u32).to_be_bytes().to_vec();
                f.extend_from_slice(&[op, 0, 0, 0, 0, 1]);
                f.extend_from_slice(body);
                f
            };
            let mut ready = vec![0, 1, 4];
            ready.extend_from_slice(b"test");
            ready.extend_from_slice(&(1u32 << 20).to_be_bytes());
            ready.push(0);
            s.write_all(&frame(0x02, &ready)).await.unwrap();
            s.write_all(&frame(0x04, &[1, b't', 1, b'p'])).await.unwrap();
            let mut buf = [0u8; 4096];
            // HELLO and AUTH, then whatever else the client sends.
            let mut got = 0;
            while let Ok(n) = s.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                got += n;
                let _ = requests.send(got);
            }
        });
        let n = AsyncNative::connect_tcp(&addr, "token", "k").await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let before = std::iter::from_fn(|| seen.try_recv().ok()).last();
        let f = |a: &[(u32, &str)]| Arc::new(a.iter().map(|(n, x)| (*n, x.to_string(), "string(8)".to_string())).collect::<Vec<_>>());
        n.handle().inner.layouts.lock().unwrap().insert("sha256:server".into(), f(&[(1, "memo"), (2, "name")]));
        let db = Db::new(AsyncConn::new(n.clone()));
        let v = json!({"type": "A", "path": "A/1", "layout": "sha256:server", "fields": {"memo": "m", "name": "n"}});
        let model = [(1, "name", "string(8)"), (2, "memo", "string(8)")];
        let raw = Raw { v: &v, layouts: Some(&db) };
        let e = raw.adapt("A", "sha256:model", &model).unwrap_err();
        assert!(matches!(e, Error::SchemaMismatch(_)), "{e}");
        assert!(e.to_string().contains("numbers were given in two places"), "{e}");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(std::iter::from_fn(|| seen.try_recv().ok()).last(), None, "nothing is sent after the refusal ({before:?})");

        n.handle().inner.layouts.lock().unwrap().insert("sha256:model".into(), f(&[(1, "name"), (2, "memo")]));
        assert!(raw.adapt("A", "sha256:model", &model).is_ok());
    }
}
