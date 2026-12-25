// SPDX-License-Identifier: Apache-2.0
//! What the native client does when the server refuses, does not answer, or goes away
//! (OliviaDB/oliviadb#39, #41, #44, #51; the Java client's `NativeFailuresTest` and
//! `NativePoolTest` are the same cases). An in-process server that speaks the handshake of spec
//! `native-protocol.md` section 3 and answers each REQUEST as the test's `Mode` for that
//! connection says: a JSON frame (opcode 0x13) with a status, an ERROR frame (0x14), nothing, or
//! the end of the connection.

use oliviadb::native::Native;
use oliviadb::{Error, ErrorKind};
use serde_json::json;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const REQUEST: u8 = 0x10;

#[derive(Clone, Copy, Debug)]
enum Mode {
    /// A JSON frame with this status and a problem document (or `{}` for a 2xx).
    Json(u16),
    /// An ERROR frame with this status.
    ErrorFrame(u16),
    /// Reads the request and says nothing.
    Silent,
    /// Reads the request and closes the connection.
    Close,
    /// Answers 200 after 40 ms, and answers 429 (the server's `max_streams`) when more than
    /// the READY value are in flight.
    Slow,
}

fn frame(op: u8, stream: u32, body: &[u8]) -> Vec<u8> {
    let mut f = ((6 + body.len()) as u32).to_be_bytes().to_vec();
    f.push(op);
    f.push(0);
    f.extend_from_slice(&stream.to_be_bytes());
    f.extend_from_slice(body);
    f
}

fn read_frame(s: &mut TcpStream) -> Option<(u8, u32)> {
    let mut len = [0u8; 4];
    s.read_exact(&mut len).ok()?;
    let mut f = vec![0u8; u32::from_be_bytes(len) as usize];
    s.read_exact(&mut f).ok()?;
    Some((f[0], u32::from_be_bytes(f[2..6].try_into().unwrap())))
}

/// `{status u16}{json lp}`: the body of a JSON frame, which an ERROR frame shares.
fn status_body(st: u16) -> Vec<u8> {
    let j = if st < 300 {
        r#"{"ok":true}"#.to_string()
    } else {
        format!(
            r#"{{"type":"https://olivia-db.com/problems/x","status":{st},"detail":"d","index":"by_name","existing":"Shelf/s1","limit":50,"field":"label","target":"Customer/C1","grant":"g1"}}"#
        )
    };
    let mut b = st.to_be_bytes().to_vec();
    // The length as a varint (7 bits per byte, low first).
    let mut n = j.len();
    loop {
        let low = (n & 0x7f) as u8;
        n >>= 7;
        b.push(if n == 0 { low } else { low | 0x80 });
        if n == 0 {
            break;
        }
    }
    b.extend_from_slice(j.as_bytes());
    b
}

/// A server on one port that serves each connection with `mode(n)` for the n-th connection.
struct Server {
    addr: String,
    connections: Arc<AtomicUsize>,
    requests: Arc<AtomicUsize>,
    streams: Arc<std::sync::Mutex<Vec<TcpStream>>>,
    /// The most requests that were in flight at once (`Mode::Slow`).
    peak: Arc<AtomicUsize>,
}

impl Server {
    fn start(mode: impl Fn(usize) -> Mode + Send + Sync + 'static) -> Server {
        Server::with_limits(1 << 20, None, mode)
    }

    /// A server whose READY gives `max_frame` and, when set, `max_streams`.
    fn with_limits(max_frame: u32, max_streams: Option<usize>, mode: impl Fn(usize) -> Mode + Send + Sync + 'static) -> Server {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let (connections, requests) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let streams = Arc::new(std::sync::Mutex::new(vec![]));
        let (c2, r2, st2) = (connections.clone(), requests.clone(), streams.clone());
        let peak = Arc::new(AtomicUsize::new(0));
        let (peak2, inflight) = (peak.clone(), Arc::new(AtomicUsize::new(0)));
        let mode = Arc::new(mode);
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { continue };
                st2.lock().unwrap().push(s.try_clone().unwrap());
                let m = mode(c2.fetch_add(1, Ordering::SeqCst));
                let r3 = r2.clone();
                let (peak3, inflight3) = (peak2.clone(), inflight.clone());
                std::thread::spawn(move || {
                    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
                    for _ in 0..2 {
                        if read_frame(&mut s).is_none() {
                            return;
                        }
                    }
                    let mut ready = vec![0, 1, 4];
                    ready.extend_from_slice(b"test");
                    ready.extend_from_slice(&max_frame.to_be_bytes());
                    match max_streams {
                        None => ready.push(0),
                        Some(n) => {
                            ready.push(1);
                            ready.extend_from_slice(&[11]);
                            ready.extend_from_slice(b"max_streams");
                            let v = n.to_string();
                            ready.push(v.len() as u8);
                            ready.extend_from_slice(v.as_bytes());
                        }
                    }
                    let _ = s.write_all(&frame(0x02, 1, &ready));
                    let _ = s.write_all(&frame(0x04, 1, &[1, b't', 1, b'p']));
                    while let Some((op, stream)) = read_frame(&mut s) {
                        if op != REQUEST {
                            continue;
                        }
                        r3.fetch_add(1, Ordering::SeqCst);
                        match m {
                            Mode::Json(st) => {
                                let _ = s.write_all(&frame(0x13, stream, &status_body(st)));
                            }
                            Mode::ErrorFrame(st) => {
                                let _ = s.write_all(&frame(0x14, stream, &status_body(st)));
                            }
                            Mode::Silent => {}
                            Mode::Slow => {
                                let now = inflight3.fetch_add(1, Ordering::SeqCst) + 1;
                                peak3.fetch_max(now, Ordering::SeqCst);
                                let (mut w, inflight4) = (s.try_clone().unwrap(), inflight3.clone());
                                let limit = max_streams.unwrap_or(usize::MAX);
                                std::thread::spawn(move || {
                                    std::thread::sleep(Duration::from_millis(40));
                                    inflight4.fetch_sub(1, Ordering::SeqCst);
                                    let st = if now > limit { 429 } else { 200 };
                                    let _ = w.write_all(&frame(0x13, stream, &status_body(st)));
                                });
                            }
                            Mode::Close => {
                                let _ = s.shutdown(std::net::Shutdown::Both);
                                return;
                            }
                        }
                    }
                });
            }
        });
        Server { addr, connections, requests, streams, peak }
    }

    /// Ends the server's side of every connection (a restart).
    fn drop_connections(&self) {
        for s in self.streams.lock().unwrap().drain(..) {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }
}

fn connect(s: &Server) -> Native {
    let n = Native::connect_tcp(&s.addr, "token", "k").unwrap();
    n.set_keepalive(None);
    n
}

fn wait_closed(n: &Native) {
    let t0 = Instant::now();
    while !n.is_closed() {
        assert!(t0.elapsed() < Duration::from_secs(10), "the client did not notice the end of the connection");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_json_frame_with_an_error_status_is_an_error_like_an_error_frame() {
    // Issue 44: the HTTP route's answer comes as a JSON frame (0x13) with its status; the client
    // gave `Ok((409, ..))` for it, and `Err` for the same refusal in an ERROR frame.
    for (st, kind) in [(409, ErrorKind::Conflict), (404, ErrorKind::NotFound), (412, ErrorKind::PreconditionFailed), (403, ErrorKind::Forbidden)] {
        for mode in [Mode::Json(st), Mode::ErrorFrame(st)] {
            let s = Server::start(move |_| mode);
            let n = connect(&s);
            let e = n.write("POST", "Shelf/x", &json!({})).unwrap_err();
            assert_eq!(e.kind(), kind, "{mode:?}: {e}");
            assert_eq!(e.status(), Some(st), "{mode:?}");
            // The problem's members, whichever frame carried them.
            assert_eq!(
                (e.index(), e.existing(), e.limit(), e.field(), e.target(), e.grant()),
                (Some("by_name"), Some("Shelf/s1"), Some(50), Some("label"), Some("Customer/C1"), Some("g1")),
                "{mode:?}"
            );
            let e = n.txn(&json!({})).unwrap_err();
            assert_eq!(e.kind(), kind, "{mode:?}");
        }
    }
    // A success is still `Ok`.
    let s = Server::start(|_| Mode::Json(200));
    assert_eq!(connect(&s).write("POST", "Shelf/x", &json!({})).unwrap(), (200, json!({"ok": true})));
}

#[test]
fn a_request_that_gets_no_answer_ends_at_the_timeout_not_never() {
    // Issue 41: a request on a connection whose server never answers waited for ever.
    let s = Server::start(|_| Mode::Silent);
    let n = connect(&s);
    n.set_timeout(Some(Duration::from_millis(300)));
    let t0 = Instant::now();
    let e = n.write("POST", "Shelf/x", &json!({})).unwrap_err();
    assert!(matches!(e, Error::Io(ref m) if m.contains("300 ms")), "{e:?}");
    assert!(e.outcome_unknown(), "a write that was sent and got no answer is of unknown outcome");
    assert!(t0.elapsed() < Duration::from_secs(5), "waited far too long: {:?}", t0.elapsed());
    assert_eq!(s.requests.load(Ordering::SeqCst), 1, "sent once, never again");
    // A read ends the same way; the connection is still usable (the stream was cancelled).
    let e = n.get("Shelf/x", &[]).map(|_| ()).unwrap_err();
    assert!(matches!(e, Error::Io(ref m) if m.contains("300 ms")), "{e:?}");
    assert!(!n.is_closed());
}

#[test]
fn a_connection_that_ended_is_replaced_and_what_never_left_goes_on_the_new_one() {
    // Issue 51: after a restart every request failed until the application built a new client.
    let s = Server::start(|_| Mode::Json(200));
    let addr = s.addr.clone();
    let n = Native::reconnecting(move || Native::connect_tcp(&addr, "token", "k")).unwrap();
    n.set_keepalive(None);
    assert_eq!(n.write("POST", "Shelf/x", &json!({})).unwrap().0, 200);
    s.drop_connections();
    // The next request finds the connection ended (or ends with it: see the next test) and the
    // write that never left is sent on a new connection.
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(n.write("POST", "Shelf/y", &json!({})).unwrap().0, 200);
    assert_eq!(s.connections.load(Ordering::SeqCst), 2);
    assert_eq!(s.requests.load(Ordering::SeqCst), 2, "each write was sent once");
    assert!(!n.is_closed(), "a reconnecting connection is closed only by close()");
    n.close();
    assert!(n.is_closed());
    // OliviaDB/oliviadb#153: nothing left the process, so it is not an outcome-unknown error.
    let e = n.write("POST", "Shelf/z", &json!({})).unwrap_err();
    assert!(matches!(e, Error::Closed), "{e}");
    assert_eq!(e.kind(), oliviadb::ErrorKind::Unavailable);
    assert!(!e.outcome_unknown() && e.retryable());
    assert_eq!(s.requests.load(Ordering::SeqCst), 2, "the request after close() was not sent");
}

#[test]
fn a_read_is_sent_again_and_a_write_that_was_sent_never_is() {
    // The first connection ends while a request waits; the second answers 404.
    let s = Server::start(|i| if i == 0 { Mode::Close } else { Mode::ErrorFrame(404) });
    let addr = s.addr.clone();
    let n = Native::reconnecting(move || Native::connect_tcp(&addr, "token", "k")).unwrap();
    n.set_keepalive(None);
    let e = n.get("Shelf/x", &[]).map(|_| ()).unwrap_err();
    assert!(e.is_not_found(), "the read went again and met the second connection's answer: {e:?}");
    assert_eq!((s.connections.load(Ordering::SeqCst), s.requests.load(Ordering::SeqCst)), (2, 2));

    let s = Server::start(|i| if i == 0 { Mode::Close } else { Mode::Json(200) });
    let addr = s.addr.clone();
    let n = Native::reconnecting(move || Native::connect_tcp(&addr, "token", "k")).unwrap();
    n.set_keepalive(None);
    let e = n.write("POST", "Shelf/x", &json!({})).unwrap_err();
    assert!(e.outcome_unknown() && matches!(e, Error::Io(_)), "{e:?}");
    assert_eq!(s.requests.load(Ordering::SeqCst), 1, "a write that was sent is not sent again");
    wait_closed_handle(&n);
    // The next request uses a new connection.
    assert_eq!(n.write("POST", "Shelf/y", &json!({})).unwrap().0, 200);
    assert_eq!((s.connections.load(Ordering::SeqCst), s.requests.load(Ordering::SeqCst)), (2, 2));
}

/// A reconnecting connection reports closed only after `close()`; wait for the end through a
/// request that cannot succeed on the old connection instead: the next one replaces it.
fn wait_closed_handle(_n: &Native) {
    std::thread::sleep(Duration::from_millis(200));
}

#[test]
fn nodes_are_tried_in_order_and_a_failing_connector_is_not_sent() {
    let dead = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().to_string()
    };
    let up = Server::start(|_| Mode::Json(200));
    let n = Native::reconnecting_tcp(&[&dead, &up.addr], "token", "k").unwrap();
    assert_eq!(n.write("POST", "Shelf/x", &json!({})).unwrap().0, 200);
    assert_eq!(up.connections.load(Ordering::SeqCst), 1);
    // Nothing to connect to: the request was not sent.
    let n = Native::reconnecting_tcp(&[&up.addr], "token", "k").unwrap();
    let e = Native::reconnecting_tcp(&[&dead], "token", "k").unwrap_err();
    assert!(matches!(e, Error::Connect(_)), "{e:?}");
    drop(n);
}

#[test]
fn a_plain_connection_does_not_reconnect() {
    let s = Server::start(|_| Mode::Json(200));
    let n = connect(&s);
    s.drop_connections();
    wait_closed(&n);
    let e = n.write("POST", "Shelf/x", &json!({})).unwrap_err();
    assert!(matches!(e, Error::Connect(_)), "{e:?}");
    assert_eq!(s.connections.load(Ordering::SeqCst), 1);
}

#[test]
fn a_request_larger_than_max_frame_is_refused_locally_and_the_connection_goes_on() {
    // Issue 175: the client sent it, the server closed the connection, and the caller was told
    // "outcome unknown" (and every other thread lost its connection).
    let s = Server::with_limits(4096, None, |_| Mode::Json(200));
    let n = connect(&s);
    let e = n.write("POST", "Shelf/x", &json!({"memo": "x".repeat(10_000)})).unwrap_err();
    assert_eq!(e.status(), Some(413), "{e:?}");
    assert!(!e.outcome_unknown(), "{e:?}");
    assert_eq!(s.requests.load(Ordering::SeqCst), 0, "nothing was sent");
    assert!(!n.is_closed());
    // The shared connection still serves the next request.
    assert_eq!(n.write("POST", "Shelf/x", &json!({})).unwrap(), (200, json!({"ok": true})));
}

#[test]
fn requests_in_flight_stay_within_the_max_streams_of_ready() {
    // Issue 176: more requests than `max_streams` were sent and the server answered 429 to the
    // excess, which reached the application.
    let s = Server::with_limits(1 << 20, Some(2), |_| Mode::Slow);
    let n = connect(&s);
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let n = n.clone();
            std::thread::spawn(move || n.write("POST", "Shelf/x", &json!({})))
        })
        .collect();
    for t in threads {
        assert_eq!(t.join().unwrap().unwrap().0, 200);
    }
    assert!(s.peak.load(Ordering::SeqCst) <= 2, "{} requests in flight at once", s.peak.load(Ordering::SeqCst));
    assert_eq!(s.requests.load(Ordering::SeqCst), 8);
}

/// A node that accepts the connection and never answers the handshake (OliviaDB/oliviadb#159,
/// #106): the connect fails at its limit instead of hanging, and a connector over an HA pair moves
/// on to the node that answers.
#[test]
fn a_node_that_never_answers_the_handshake_is_given_up_at_the_connect_timeout() {
    // Accepts and says nothing.
    let mute = TcpListener::bind("127.0.0.1:0").unwrap();
    let mute_addr = mute.local_addr().unwrap().to_string();
    let held = std::thread::spawn(move || {
        let mut keep = vec![];
        while let Ok((s, _)) = mute.accept() {
            keep.push(s);
        }
    });
    let t0 = Instant::now();
    let Err(e) = Native::connect_tcp_timeout(&mute_addr, "token", "k", Duration::from_millis(400)) else { panic!("a mute node connected") };
    assert!(matches!(e, Error::Connect(_)), "{e:?}");
    assert!(t0.elapsed() < Duration::from_secs(5), "waited far too long: {:?}", t0.elapsed());
    // The pair: the mute node first, a live one second.
    let live = Server::start(|_| Mode::Json(200));
    let t0 = Instant::now();
    let n = Native::reconnecting_tcp_timeout(&[&mute_addr, &live.addr], "token", "k", Duration::from_millis(400)).unwrap();
    assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
    assert_eq!(n.write("POST", "Shelf/x", &json!({})).unwrap().0, 200);
    // The connection made is not left with the handshake's read limit.
    n.set_keepalive(None);
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(n.write("POST", "Shelf/y", &json!({})).unwrap().0, 200);
    assert_eq!(live.connections.load(Ordering::SeqCst), 1, "no reconnect after the idle time");
    n.close();
    drop(held);
}

/// OliviaDB/oliviadb#108: the `std::io::Error` behind a failure to connect is the error's source,
/// so a caller can read its kind (here a refused connection) and `anyhow`-style reports walk it.
#[test]
fn a_refused_connection_keeps_its_io_error_as_the_source() {
    use std::error::Error as _;
    let addr = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().to_string()
    }; // closed again: nothing listens on it
    let Err(e) = Native::connect_tcp(&addr, "token", "k") else { panic!("nothing listens there") };
    assert!(matches!(e, Error::Connect(_)), "{e}");
    let src = e.source().expect("a source");
    let io = src.source().and_then(|s| s.downcast_ref::<std::io::Error>()).expect("the io::Error");
    assert_eq!(io.kind(), std::io::ErrorKind::ConnectionRefused);
    let Error::Connect(c) = &e else { unreachable!() };
    assert_eq!(c.io_error().map(|x| x.kind()), Some(std::io::ErrorKind::ConnectionRefused));
    assert!(e.to_string().starts_with("not sent: "), "{e}");
}

/// OliviaDB/oliviadb#106: a reconnecting client over TLS exists next to `reconnecting_tcp`, and
/// gives a mute node up at its limit.
#[cfg(feature = "tls")]
#[test]
fn reconnecting_tls_gives_a_mute_node_up_at_the_connect_timeout() {
    let mute = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = mute.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        let mut keep = vec![];
        while let Ok((s, _)) = mute.accept() {
            keep.push(s);
        }
    });
    let t0 = Instant::now();
    // One attempt: what one connect may take is measured here.
    let once = oliviadb::native::Retry { retry_for: Duration::ZERO, retries: 0 };
    let tls = oliviadb::native::TlsOptions::default();
    let r = Native::reconnecting_tls_with(&[&addr], &tls, "token", "k", Duration::from_millis(300), once);
    assert!(matches!(r, Err(Error::Connect(_))), "{:?}", r.err());
    assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
}

/// OliviaDB/oliviadb#106: failed reconnects are not retried at once, one after another: the wait
/// before each grows (50 ms, 100 ms, ...), so a node that is down is not hammered.
#[test]
fn failed_reconnects_back_off() {
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;
    let live = Server::start(|_| Mode::Close);
    let addr = live.addr.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let c2 = calls.clone();
    // One attempt per call: the wait between connects is what is measured, not the retries.
    let once = oliviadb::native::Retry { retry_for: Duration::ZERO, retries: 0 };
    let n = Native::reconnecting_with(once, move || {
        if c2.fetch_add(1, Ordering::SeqCst) == 0 {
            Native::connect_tcp(&addr, "token", "k")
        } else {
            Err(Error::Connect("down".to_string().into()))
        }
    })
    .unwrap();
    let _ = n.admin_report("stats"); // the connection is closed on the request
    std::thread::sleep(Duration::from_millis(100));
    let t0 = Instant::now();
    for _ in 0..3 {
        assert!(matches!(n.admin_report("stats"), Err(Error::Connect(_))));
    }
    // no wait before the first failed connect after the connection ended, then 50 ms, then 100 ms
    assert!(t0.elapsed() >= Duration::from_millis(145), "no back-off: {:?}", t0.elapsed());
    assert!(calls.load(Ordering::SeqCst) >= 4);
}
