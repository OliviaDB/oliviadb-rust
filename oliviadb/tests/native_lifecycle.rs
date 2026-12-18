// SPDX-License-Identifier: Apache-2.0
//! The native connection's lifecycle against an in-process server that speaks the handshake
//! of spec `native-protocol.md` section 3 (HELLO and AUTH, then READY and AUTH_OK) and answers
//! every REQUEST with a JSON frame (section 3, opcode 0x13): the last handle closes the socket,
//! an idle connection sends PING (section 3, "Clients send PING to keep a quiet connection
//! open"), and a request on a connection that ended fails instead of waiting for an answer.
//! Every wait is bounded and ends on what the socket shows.

use oliviadb::native::Native;
use serde_json::json;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

const REQUEST: u8 = 0x10;
const JSON: u8 = 0x13;
const PING: u8 = 0x21;
const LIMIT: Duration = Duration::from_secs(10);
/// The server's read timeout: longer than LIMIT, so that a test fails on LIMIT first.
const SERVER_WAIT: Duration = Duration::from_secs(30);

/// What the server saw.
#[derive(Debug, PartialEq)]
enum Seen {
    Request(Vec<u8>),
    Ping,
    Eof,
}

fn frame(op: u8, stream: u32, body: &[u8]) -> Vec<u8> {
    let mut f = ((6 + body.len()) as u32).to_be_bytes().to_vec();
    f.push(op);
    f.push(0);
    f.extend_from_slice(&stream.to_be_bytes());
    f.extend_from_slice(body);
    f
}

/// A frame, `None` at the client's end of file; a read that times out panics (the server
/// thread then ends without reporting an end of file).
fn read_frame(s: &mut TcpStream) -> Option<(u8, u32, Vec<u8>)> {
    let mut len = [0u8; 4];
    match s.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof || e.kind() == std::io::ErrorKind::ConnectionReset => return None,
        Err(e) => panic!("the server's read: {e}"),
    }
    let mut f = vec![0u8; u32::from_be_bytes(len) as usize];
    s.read_exact(&mut f).unwrap();
    Some((f[0], u32::from_be_bytes(f[2..6].try_into().unwrap()), f[6..].to_vec()))
}

/// A server for one connection: the handshake, then (unless `close_at_once`) a JSON answer
/// `{"ok": true}` with status 200 to each REQUEST, until the client's end of file.
fn server(close_at_once: bool) -> (String, Receiver<Seen>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        s.set_read_timeout(Some(SERVER_WAIT)).unwrap();
        // HELLO and AUTH.
        for _ in 0..2 {
            read_frame(&mut s).expect("HELLO and AUTH");
        }
        // READY: version 1, server name, max_frame, no options; AUTH_OK: tenant, principal.
        let mut ready = vec![0, 1, 4];
        ready.extend_from_slice(b"test");
        ready.extend_from_slice(&(1u32 << 20).to_be_bytes());
        ready.push(0);
        s.write_all(&frame(0x02, 1, &ready)).unwrap();
        s.write_all(&frame(0x04, 1, &[1, b't', 1, b'p'])).unwrap();
        if close_at_once {
            drop(s);
            let _ = tx.send(Seen::Eof);
            return;
        }
        loop {
            match read_frame(&mut s) {
                Some((REQUEST, stream, body)) => {
                    let _ = tx.send(Seen::Request(body));
                    let answer = br#"{"ok":true}"#;
                    let mut b = 200u16.to_be_bytes().to_vec();
                    b.push(answer.len() as u8);
                    b.extend_from_slice(answer);
                    s.write_all(&frame(JSON, stream, &b)).unwrap();
                }
                Some((PING, _, _)) => {
                    let _ = tx.send(Seen::Ping);
                }
                Some(_) => {}
                None => {
                    let _ = tx.send(Seen::Eof);
                    return;
                }
            }
        }
    });
    (addr, rx)
}

fn next(rx: &Receiver<Seen>) -> Seen {
    rx.recv_timeout(LIMIT).expect("the server saw nothing within 10 s")
}

#[test]
fn admin_json_routes_use_the_documented_envelope() {
    let (addr, rx) = server(false);
    let native = Native::connect_tcp(&addr, "token", "k").unwrap();
    native.set_keepalive(None);
    let id = "sha256:example";
    for (reply, route, path, body) in [
        (native.layout_get(id), 0x0A, id, &b""[..]),
        (native.admin_layouts(None), 0x0B, "", b""),
        (native.admin_layouts(Some(id)), 0x0B, id, b""),
        (native.agg_erase_subject("Shelf", "S1", None), 0x0C, "", br#"{"aggregate":"Shelf","subject":"S1"}"#),
        (native.agg_erase_subject("Shelf", "S1", Some("ae_state")), 0x0C, "", br#"{"aggregate":"Shelf","request_state":"ae_state","subject":"S1"}"#),
        (native.admin_report("stats"), 0x0D, "", b""),
        (native.admin_report("check"), 0x0E, "", b""),
        (native.memory_index_purge(), 0x0F, "", b"{}"),
    ] {
        assert_eq!(reply.unwrap(), (200, json!({"ok": true})));
        let mut want = vec![route, path.len() as u8];
        want.extend_from_slice(path.as_bytes());
        want.extend_from_slice(&[0, body.len() as u8]);
        want.extend_from_slice(body);
        assert_eq!(next(&rx), Seen::Request(want));
    }
    assert!(matches!(native.admin_report("invalid"), Err(oliviadb::Error::Config(_))));
}

/// FIND (spec native-protocol.md, route 0x15): the type is the path, `by` and `key` are
/// parameters (the key parts percent-encoded), the answer the HTTP route's JSON.
#[test]
fn find_is_route_0x15_with_by_and_key() {
    let (addr, rx) = server(false);
    let native = Native::connect_tcp(&addr, "token", "k").unwrap();
    native.set_keepalive(None);
    assert_eq!(native.find("Shelf/Book", &["isbn"], &["a,b"], &[("limit", "5")]).unwrap(), (200, json!({"ok": true})));
    let mut want = vec![0x15, 10];
    want.extend_from_slice(b"Shelf/Book");
    want.push(3);
    for t in ["by", "isbn", "key", "a%2Cb", "limit", "5"] {
        want.push(t.len() as u8);
        want.extend_from_slice(t.as_bytes());
    }
    want.push(0);
    assert_eq!(next(&rx), Seen::Request(want));
    assert!(matches!(native.find("Shelf", &["a", "b"], &["1"], &[]), Err(oliviadb::Error::Config(_))));
}

#[test]
fn the_last_handle_closes_the_connection() {
    let (addr, rx) = server(false);
    let a = Native::connect_tcp(&addr, "token", "k").unwrap();
    a.set_keepalive(None);
    let b = a.clone();
    drop(a);
    // Another handle is left: the connection still serves it.
    assert_eq!(b.write("POST", "Shelf/x", &json!({})).unwrap(), (200, json!({"ok": true})));
    assert!(matches!(next(&rx), Seen::Request(_)));
    drop(b);
    assert_eq!(next(&rx), Seen::Eof, "dropping the last handle must close the socket");
}

#[test]
fn close_ends_the_connection_for_every_handle() {
    let (addr, rx) = server(false);
    let a = Native::connect_tcp(&addr, "token", "k").unwrap();
    a.set_keepalive(None);
    let b = a.clone();
    b.close();
    assert_eq!(next(&rx), Seen::Eof);
    assert!(a.is_closed());
    let e = a.write("POST", "Shelf/x", &json!({})).unwrap_err();
    // OliviaDB/oliviadb#153: not sent, so not "outcome unknown".
    assert!(matches!(e, oliviadb::Error::Closed), "{e}");
    assert!(!e.outcome_unknown());
}

#[test]
fn an_idle_connection_sends_ping() {
    let (addr, rx) = server(false);
    let n = Native::connect_tcp(&addr, "token", "k").unwrap();
    n.set_keepalive(Some(Duration::from_millis(50)));
    assert_eq!(next(&rx), Seen::Ping);
    n.set_keepalive(None);
}

#[test]
fn a_request_on_a_connection_the_server_closed_fails() {
    let (addr, rx) = server(true);
    let n = Native::connect_tcp(&addr, "token", "k").unwrap();
    assert_eq!(next(&rx), Seen::Eof);
    // The reader notices the end of file; until then a request may still be in the race.
    let t0 = Instant::now();
    while !n.is_closed() {
        assert!(t0.elapsed() < LIMIT, "the client did not notice the closed connection");
        std::thread::yield_now();
    }
    // The request fails at once: run it on a thread, so that a request waiting for an answer
    // that cannot come fails the test instead of hanging it.
    let (tx, done) = channel();
    let n2 = n.clone();
    std::thread::spawn(move || {
        let _ = tx.send(n2.write("POST", "Shelf/x", &json!({})));
    });
    let r = done.recv_timeout(LIMIT).expect("a request on a closed connection must not wait");
    // The request never left the client: not sent (Connect), so sending it again is safe.
    assert!(matches!(r, Err(oliviadb::Error::Connect(ref m)) if m.contains("closed")), "{r:?}");
}

/// OliviaDB/oliviadb#106, part 2: a connector that is slow (a node that takes its time to
/// answer) must not stop other callers of the same client that do not need a new connection:
/// the current connection is replaced after the connect, not locked while it runs.
#[test]
fn a_slow_reconnect_does_not_hold_the_lock_of_the_connection() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    let (first, _rx1) = server(true);
    let (second, _rx2) = server(false);
    let calls = Arc::new(AtomicUsize::new(0));
    let c2 = calls.clone();
    let native = Native::reconnecting(move || {
        if c2.fetch_add(1, Ordering::SeqCst) == 0 {
            Native::connect_tcp(&first, "token", "k")
        } else {
            std::thread::sleep(Duration::from_millis(1500));
            Native::connect_tcp(&second, "token", "k")
        }
    })
    .unwrap();
    std::thread::sleep(Duration::from_millis(300)); // the first connection has ended
    let n2 = native.clone();
    let t = std::thread::spawn(move || n2.admin_report("stats"));
    std::thread::sleep(Duration::from_millis(300)); // the reconnect is under way
    let t0 = Instant::now();
    let _ = native.layout_fields("sha256:none");
    assert!(t0.elapsed() < Duration::from_millis(500), "a caller waited {:?} for another's connect", t0.elapsed());
    assert_eq!(t.join().unwrap().unwrap().0, 200);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}
