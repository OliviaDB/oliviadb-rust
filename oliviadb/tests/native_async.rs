// SPDX-License-Identifier: Apache-2.0
//! `native::AsyncNative` (feature `async`, OliviaDB/oliviadb#105) against an in-process server that
//! speaks the framing of spec `native-protocol.md` section 3 (HELLO and AUTH, READY and AUTH_OK,
//! REQUEST, JSON 0x13, CHANGE 0x15, END 0x16, CANCEL 0x20): requests share one connection and are
//! answered in any order; **dropping a request's future sends CANCEL for its stream**; so does
//! dropping a change stream; a read is sent again on a new connection, a write is not; a peer
//! that stops reading ends the connection. Every wait is bounded.
#![cfg(feature = "async")]

use futures_core::Stream;
use oliviadb::native::AsyncNative;
use oliviadb::Error;
use serde_json::json;
use std::future::poll_fn;
use std::pin::Pin;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

const REQUEST: u8 = 0x10;
const JSON: u8 = 0x13;
const CHANGE: u8 = 0x15;
const END: u8 = 0x16;
const CANCEL: u8 = 0x20;
const LIMIT: Duration = Duration::from_secs(10);

fn frame(op: u8, stream: u32, body: &[u8]) -> Vec<u8> {
    let mut f = ((6 + body.len()) as u32).to_be_bytes().to_vec();
    f.push(op);
    f.push(0);
    f.extend_from_slice(&stream.to_be_bytes());
    f.extend_from_slice(body);
    f
}

async fn read_frame(s: &mut TcpStream) -> Option<(u8, u32, Vec<u8>)> {
    let mut len = [0u8; 4];
    s.read_exact(&mut len).await.ok()?;
    let mut f = vec![0u8; u32::from_be_bytes(len) as usize];
    s.read_exact(&mut f).await.ok()?;
    Some((f[0], u32::from_be_bytes(f[2..6].try_into().unwrap()), f[6..].to_vec()))
}

async fn handshake(s: &mut TcpStream, max_frame: u32) {
    for _ in 0..2 {
        read_frame(s).await.expect("HELLO and AUTH");
    }
    let mut ready = vec![0, 1, 4];
    ready.extend_from_slice(b"test");
    ready.extend_from_slice(&max_frame.to_be_bytes());
    ready.push(0);
    s.write_all(&frame(0x02, 1, &ready)).await.unwrap();
    s.write_all(&frame(0x04, 1, &[1, b't', 1, b'p'])).await.unwrap();
}

fn json_body(status: u16, text: &str) -> Vec<u8> {
    let mut b = status.to_be_bytes().to_vec();
    // lp string: varint length.
    let mut n = text.len();
    loop {
        let byte = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            b.push(byte);
            break;
        }
        b.push(byte | 0x80);
    }
    b.extend_from_slice(text.as_bytes());
    b
}

/// What the server saw after the handshake: (opcode, stream).
type Seen = mpsc::UnboundedReceiver<(u8, u32)>;

/// A server for one connection that answers JSON requests (`{"n": k}` to the k-th request) only
/// when `answer` says so; it reports every frame it sees.
async fn server(answer: bool) -> (String, Seen) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        handshake(&mut s, 1 << 20).await;
        while let Some((op, stream, _)) = read_frame(&mut s).await {
            let _ = tx.send((op, stream));
            if answer && op == REQUEST {
                s.write_all(&frame(JSON, stream, &json_body(200, "{\"ok\":true}"))).await.unwrap();
            }
        }
    });
    (addr, rx)
}

async fn seen(rx: &mut Seen) -> (u8, u32) {
    tokio::time::timeout(LIMIT, rx.recv()).await.expect("the server saw a frame").expect("the server is up")
}

#[tokio::test]
async fn a_request_is_answered() {
    let (addr, mut rx) = server(true).await;
    let n = AsyncNative::connect_tcp(&addr, "token", "k").await.unwrap();
    let (st, v) = n.txn(&json!({})).await.unwrap();
    assert_eq!((st, v), (200, json!({"ok": true})));
    assert_eq!(seen(&mut rx).await.0, REQUEST);
}

#[tokio::test]
async fn a_dropped_request_cancels_its_stream() {
    let (addr, mut rx) = server(false).await;
    let n = AsyncNative::connect_tcp(&addr, "token", "k").await.unwrap();
    // The server never answers: the caller gives up (a timeout, a select!).
    let r = tokio::time::timeout(Duration::from_millis(200), n.txn(&json!({}))).await;
    assert!(r.is_err(), "no answer came");
    let (op, stream) = seen(&mut rx).await;
    assert_eq!(op, REQUEST);
    // Then the CANCEL of that stream (its id is the body, four bytes big-endian).
    let (op2, _) = seen(&mut rx).await;
    assert_eq!(op2, CANCEL);
    let _ = stream;
}

#[tokio::test]
async fn requests_share_one_connection_and_are_answered_in_any_order() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        handshake(&mut s, 1 << 20).await;
        let (_, a, _) = read_frame(&mut s).await.unwrap();
        let (_, b, _) = read_frame(&mut s).await.unwrap();
        // The second request first.
        s.write_all(&frame(JSON, b, &json_body(200, "{\"which\":\"second\"}"))).await.unwrap();
        s.write_all(&frame(JSON, a, &json_body(200, "{\"which\":\"first\"}"))).await.unwrap();
        while read_frame(&mut s).await.is_some() {}
    });
    let n = AsyncNative::connect_tcp(&addr, "token", "k").await.unwrap();
    let n2 = n.clone();
    let first = tokio::spawn(async move { n2.txn(&json!({"a": 1})).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let second = n.txn(&json!({"b": 2})).await.unwrap();
    assert_eq!(second.1, json!({"which": "second"}));
    assert_eq!(first.await.unwrap().unwrap().1, json!({"which": "first"}));
}

#[tokio::test]
async fn a_change_stream_ends_at_end_and_cancels_when_dropped() {
    // Ended by the server: no CANCEL is needed.
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let (tx, mut rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        for round in 0..2 {
            let (mut s, _) = l.accept().await.unwrap();
            handshake(&mut s, 1 << 20).await;
            let (_, stream, _) = read_frame(&mut s).await.unwrap();
            if round == 0 {
                // A CHANGE with a body the client does not decode here, then END.
                s.write_all(&frame(CHANGE, stream, b"\x00")).await.unwrap();
                s.write_all(&frame(END, stream, b"")).await.unwrap();
            }
            while let Some((op, st, _)) = read_frame(&mut s).await {
                let _ = tx.send((round, op, st));
            }
        }
    });
    let n = AsyncNative::connect_tcp(&addr, "token", "k").await.unwrap();
    let mut c = n.changes(&["Note/**"], "now").await.unwrap();
    let first = poll_fn(|cx| Pin::new(&mut c).poll_next(cx)).await;
    assert!(matches!(first, Some(Ok(_))), "one record");
    assert!(poll_fn(|cx| Pin::new(&mut c).poll_next(cx)).await.is_none(), "END ends the stream");
    drop(c);
    drop(n);
    // A stream dropped while it waits: the server sees CANCEL.
    let n = AsyncNative::connect_tcp(&addr, "token", "k").await.unwrap();
    let c = n.changes(&["Note/**"], "now").await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(c);
    let got = tokio::time::timeout(LIMIT, async {
        loop {
            let (round, op, _) = rx.recv().await.unwrap();
            if round == 1 && op == CANCEL {
                return;
            }
        }
    })
    .await;
    assert!(got.is_ok(), "CANCEL after the drop of a change stream");
}

#[tokio::test]
async fn a_reconnecting_connection_sends_a_read_again_and_not_a_write() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        // First connection: takes one request and closes without answering.
        let (mut s, _) = l.accept().await.unwrap();
        handshake(&mut s, 1 << 20).await;
        read_frame(&mut s).await.unwrap();
        drop(s);
        // Second: answers everything.
        let (mut s, _) = l.accept().await.unwrap();
        handshake(&mut s, 1 << 20).await;
        while let Some((op, stream, _)) = read_frame(&mut s).await {
            if op == REQUEST {
                s.write_all(&frame(JSON, stream, &json_body(200, "{\"ok\":true}"))).await.unwrap();
            }
        }
    });
    let n = AsyncNative::reconnecting_tcp(&[&addr], "token", "k").await.unwrap();
    // A read (batchGet) that lost its connection is sent again.
    let r = tokio::time::timeout(LIMIT, n.batch_get(&json!({}))).await.unwrap();
    assert_eq!(r.unwrap().1, json!({"ok": true}));
}

#[tokio::test]
async fn a_write_that_lost_its_connection_is_not_sent_again() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let (tx, mut rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        handshake(&mut s, 1 << 20).await;
        read_frame(&mut s).await.unwrap();
        drop(s);
        // A second connection must not receive the write.
        if let Ok((mut s, _)) = tokio::time::timeout(Duration::from_secs(2), l.accept()).await.unwrap() {
            handshake(&mut s, 1 << 20).await;
            if let Some(f) = read_frame(&mut s).await {
                let _ = tx.send(f.0);
            }
        }
    });
    let n = AsyncNative::reconnecting_tcp(&[&addr], "token", "k").await.unwrap();
    let r = tokio::time::timeout(LIMIT, n.txn(&json!({}))).await.unwrap();
    assert!(matches!(r, Err(Error::Io(_))), "{r:?}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(rx.try_recv().is_err(), "the write was sent again");
}

#[tokio::test]
async fn a_write_to_a_peer_that_stopped_reading_ends_the_connection() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        handshake(&mut s, 64 << 20).await;
        tokio::time::sleep(Duration::from_secs(60)).await;
    });
    let n = AsyncNative::connect_tcp_timeout(&addr, "token", "k", Duration::from_millis(500)).await.unwrap();
    let r = tokio::time::timeout(Duration::from_secs(20), n.write("POST", "Note/N1", &json!({"text": "x".repeat(24 << 20)}))).await.expect("the write ends");
    assert!(r.is_err());
    assert!(n.is_closed());
}

#[tokio::test]
async fn a_server_that_never_answers_the_handshake_is_given_up() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let (_s, _) = l.accept().await.unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
    });
    let e = AsyncNative::connect_tcp_timeout(&addr, "token", "k", Duration::from_millis(300)).await.expect_err("no READY");
    assert!(matches!(e, Error::Connect(_)), "{e}");
}

// ---- the typed Db over AsyncNative (OliviaDB/oliviadb#105) ----

/// A typed request made through `AsyncDb::native` goes over the async connection, and dropping the
/// future of `run` sends CANCEL for it (the blocking client would only abandon the wait, and its
/// own timeout is 30 s: the bound here is `LIMIT`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(deprecated)] // tests deprecated aio::AsyncDb::native
async fn a_typed_request_over_async_native_is_cancelled_when_its_future_is_dropped() {
    use oliviadb::aio::AsyncDb;
    use oliviadb::dsl::doc_fixture::NotePath;
    let (addr, mut rx) = server(false).await;
    let n = AsyncNative::connect_tcp(&addr, "token", "k").await.unwrap();
    let db = AsyncDb::native(n);
    let r = tokio::time::timeout(Duration::from_millis(300), db.run(|db| db.get(NotePath).send())).await;
    assert!(r.is_err(), "no answer came");
    assert_eq!(seen(&mut rx).await.0, REQUEST);
    assert_eq!(seen(&mut rx).await.0, CANCEL, "the typed request was cancelled on the server");
}

/// A typed read is decoded from the answer of the async connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(deprecated)] // tests deprecated aio::AsyncDb::native
async fn a_typed_error_answer_over_async_native_is_an_api_error() {
    use oliviadb::aio::AsyncDb;
    use oliviadb::dsl::doc_fixture::NotePath;
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        handshake(&mut s, 1 << 20).await;
        while let Some((op, stream, _)) = read_frame(&mut s).await {
            if op == REQUEST {
                // ERROR 0x14: a status and the problem body.
                let body = json_body(404, r#"{"type":"about:blank","title":"not found","status":404,"detail":"no such node"}"#);
                s.write_all(&frame(0x14, stream, &body)).await.unwrap();
            }
        }
    });
    let n = AsyncNative::connect_tcp(&addr, "token", "k").await.unwrap();
    let db = AsyncDb::native(n);
    let e = tokio::time::timeout(LIMIT, db.run(|db| db.get(NotePath).send())).await.expect("answered").err().expect("an error");
    assert_eq!(e.status(), Some(404), "{e}");
}

// OliviaDB/oliviadb#111: the async client tells the request hook of each call (with the
// `traceparent` it was asked for, sent as the request's parameter) and the reconnect hook each time
// it connects again.
#[tokio::test]
async fn the_async_client_tells_the_request_and_reconnect_hooks() {
    use oliviadb::trace::Traceparent;
    use std::sync::{Arc, Mutex};
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        handshake(&mut s, 1 << 20).await;
        read_frame(&mut s).await.unwrap();
        drop(s);
        let (mut s, _) = l.accept().await.unwrap();
        handshake(&mut s, 1 << 20).await;
        while let Some((op, stream, _)) = read_frame(&mut s).await {
            if op == REQUEST {
                s.write_all(&frame(JSON, stream, &json_body(200, "{\"ok\":true}"))).await.unwrap();
            }
        }
    });
    let n = AsyncNative::reconnecting_tcp(&[&addr], "token", "k").await.unwrap();
    type Events = Arc<Mutex<Vec<(String, u16, Option<String>)>>>;
    let events: Events = Default::default();
    let reconnects: Arc<Mutex<Vec<(u32, bool)>>> = Default::default();
    let e2 = events.clone();
    n.observe(Some(Traceparent::fixed("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01")), None);
    n.add_listener(move |e| e2.lock().unwrap().push((e.method.to_string(), e.status, e.traceparent.map(String::from))));
    let r2 = reconnects.clone();
    n.on_reconnect(move |e| r2.lock().unwrap().push((e.failures, e.error.is_some())));
    let r = tokio::time::timeout(LIMIT, n.batch_get(&json!({}))).await.unwrap();
    assert_eq!(r.unwrap().1, json!({"ok": true}));
    assert_eq!(*reconnects.lock().unwrap(), vec![(0, false)]);
    let ev = events.lock().unwrap().clone();
    assert_eq!(ev, vec![("BATCH_GET".to_string(), 200, Some("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01".to_string()))]);
}
