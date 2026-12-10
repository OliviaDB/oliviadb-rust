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
}

impl Server {
    fn start(mode: impl Fn(usize) -> Mode + Send + Sync + 'static) -> Server {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let (connections, requests) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let streams = Arc::new(std::sync::Mutex::new(vec![]));
        let (c2, r2, st2) = (connections.clone(), requests.clone(), streams.clone());
        let mode = Arc::new(mode);
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { continue };
                st2.lock().unwrap().push(s.try_clone().unwrap());
                let m = mode(c2.fetch_add(1, Ordering::SeqCst));
                let r3 = r2.clone();
                std::thread::spawn(move || {
                    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
                    for _ in 0..2 {
                        if read_frame(&mut s).is_none() {
                            return;
                        }
                    }
                    let mut ready = vec![0, 1, 4];
                    ready.extend_from_slice(b"test");
                    ready.extend_from_slice(&(1u32 << 20).to_be_bytes());
                    ready.push(0);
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
                            Mode::Close => {
                                let _ = s.shutdown(std::net::Shutdown::Both);
                                return;
                            }
                        }
                    }
                });
            }
        });
        Server { addr, connections, requests, streams }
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
    assert!(matches!(n.write("POST", "Shelf/z", &json!({})), Err(Error::Io(ref m)) if m.contains("closed by the client")));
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
