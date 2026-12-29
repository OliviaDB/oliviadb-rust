// SPDX-License-Identifier: Apache-2.0
//! STARTED, the acknowledgement of a change stream (OliviaDB/oliviadb#379; spec
//! `native-protocol.md` 3 (HELLO option `change_started=1`, opcode 0x18) and 4 ("Starting a change
//! stream"); HTTP: the `started` event). The fake servers fix the start of a stream 300 ms after
//! they read the request, as a server that resolves `now` late does: a client that returned
//! before the acknowledgement and wrote at once would write before the start and miss it.
//! The expected behaviour is the spec's: a write made after the call returns is delivered; against
//! a server without the acknowledgement the start is reported as unconfirmed.

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::native::Native;
use oliviadb::{Client, Since};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const LATE: Duration = Duration::from_millis(300);

fn frame(op: u8, stream: u32, body: &[u8]) -> Vec<u8> {
    let mut f = ((6 + body.len()) as u32).to_be_bytes().to_vec();
    f.push(op);
    f.push(0);
    f.extend_from_slice(&stream.to_be_bytes());
    f.extend_from_slice(body);
    f
}

fn read_frame(s: &mut TcpStream) -> Option<(u8, u32, Vec<u8>)> {
    let mut len = [0u8; 4];
    s.read_exact(&mut len).ok()?;
    let mut f = vec![0u8; u32::from_be_bytes(len) as usize];
    s.read_exact(&mut f).ok()?;
    Some((f[0], u32::from_be_bytes(f[2..6].try_into().unwrap()), f[6..].to_vec()))
}

struct Fake {
    addr: String,
    /// The writes the test made (each is one change).
    log: Arc<Mutex<Vec<u8>>>,
    hello: Arc<Mutex<Vec<u8>>>,
}

/// A native server for one connection. `ack`: READY repeats `change_started=1` and STARTED comes
/// first; else neither (a server older than the acknowledgement), and the start is fixed when
/// the server first reads its log, `LATE` after the request.
fn native_server(ack: bool) -> Fake {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let (log, hello) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])));
    let (log2, hello2) = (log.clone(), hello.clone());
    std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        *hello2.lock().unwrap() = read_frame(&mut s).expect("HELLO").2;
        read_frame(&mut s).expect("AUTH");
        let mut ready = vec![0, 1, 4];
        ready.extend_from_slice(b"test");
        ready.extend_from_slice(&(1u32 << 20).to_be_bytes());
        if ack {
            ready.push(1);
            ready.extend_from_slice(&[14]);
            ready.extend_from_slice(b"change_started");
            ready.extend_from_slice(&[1, b'1']);
        } else {
            ready.push(0);
        }
        s.write_all(&frame(0x02, 1, &ready)).unwrap();
        s.write_all(&frame(0x04, 1, &[1, b't', 1, b'p'])).unwrap();
        let (op, stream, _) = read_frame(&mut s).expect("the request");
        assert_eq!(op, 0x10);
        std::thread::sleep(LATE);
        let start = log2.lock().unwrap().len();
        if ack {
            let mut b = vec![start.to_string().len() as u8];
            b.extend_from_slice(start.to_string().as_bytes());
            s.write_all(&frame(0x18, stream, &b)).unwrap();
        }
        let mut sent = start;
        for _ in 0..40 {
            let n = log2.lock().unwrap().len();
            while sent < n {
                s.write_all(&frame(0x15, stream, b"\x00")).unwrap();
                sent += 1;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        s.write_all(&frame(0x16, stream, b"")).unwrap();
        let _ = s.read(&mut [0u8; 1]);
    });
    Fake { addr, log, hello }
}

#[test]
fn a_write_right_after_the_watch_returns_is_delivered() {
    let f = native_server(true);
    let n = Native::connect_tcp(&f.addr, "token", "k").unwrap();
    let mut c = n.changes(&["Note/**"], "now").unwrap();
    assert!(String::from_utf8_lossy(&f.hello.lock().unwrap()).contains("change_started"), "HELLO offers the option");
    assert_eq!(c.start_position(), Some("0"));
    assert!(c.start_confirmed());
    f.log.lock().unwrap().push(1);
    assert!(matches!(c.next(), Some(Ok(_))), "the write made after the call returned is on the stream");
    assert!(c.next().is_none());
}

#[test]
fn a_server_without_started_leaves_the_start_unconfirmed() {
    let f = native_server(false);
    let n = Native::connect_tcp(&f.addr, "token", "k").unwrap();
    let t = std::time::Instant::now();
    let c = n.changes(&["Note/**"], "now").unwrap();
    assert!(t.elapsed() < LATE, "no wait for an acknowledgement that will not come");
    assert_eq!(c.start_position(), None);
    assert!(!c.start_confirmed());
}

#[cfg(feature = "async")]
#[tokio::test]
async fn async_native_waits_for_started() {
    use futures_core::Stream;
    let f = native_server(true);
    let n = oliviadb::native::AsyncNative::connect_tcp(&f.addr, "token", "k").await.unwrap();
    let mut c = Box::pin(n.changes(&["Note/**"], "now").await.unwrap());
    assert_eq!(c.start_position(), Some("0"));
    f.log.lock().unwrap().push(1);
    let item = std::future::poll_fn(|cx| c.as_mut().poll_next(cx)).await;
    assert!(matches!(item, Some(Ok(_))));
}

#[cfg(feature = "async")]
#[tokio::test]
async fn async_native_without_started_is_unconfirmed() {
    let f = native_server(false);
    let n = oliviadb::native::AsyncNative::connect_tcp(&f.addr, "token", "k").await.unwrap();
    let c = n.changes(&["Note/**"], "now").await.unwrap();
    assert_eq!(c.start_position(), None);
}

/// An HTTP stub for one stream request: `LATE` after the request it fixes the start, says
/// `started` when `ack`, then one `change` event for each write.
fn sse_server(ack: bool) -> (String, Arc<Mutex<Vec<u8>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let log = Arc::new(Mutex::new(vec![]));
    let log2 = log.clone();
    std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        loop {
            let mut line = String::new();
            if r.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                break;
            }
        }
        s.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-store\r\nconnection: close\r\n\r\n").unwrap();
        std::thread::sleep(LATE);
        let start = log2.lock().unwrap().len();
        if ack {
            write!(s, "event: started\ndata: {{\"position\": \"{start}\"}}\n\n").unwrap();
        }
        let mut sent = start;
        for _ in 0..40 {
            let n = log2.lock().unwrap().len();
            while sent < n {
                sent += 1;
                write!(s, "id: {sent}\nevent: change\ndata: {{\"position\": \"{sent}\"}}\n\n").unwrap();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    (url, log)
}

#[test]
fn the_event_stream_waits_for_started() {
    let (url, log) = sse_server(true);
    let c = Client::builder([url.as_str()]).api_key("k").build().unwrap();
    let mut s = c.change_stream_started(&["Note/**"], &Since::Now).unwrap();
    assert_eq!(s.start_position(), Some("0"));
    log.lock().unwrap().push(1);
    let e = s.next().unwrap().unwrap();
    assert_eq!(e.kind, "change", "started is not delivered as an event");
    assert_eq!(e.id.as_deref(), Some("1"));
}

#[test]
fn an_event_stream_without_started_is_unconfirmed_after_the_wait() {
    let (url, log) = sse_server(false);
    let c = Client::builder([url.as_str()]).api_key("k").build().unwrap();
    let s = c.change_stream_started_within(&["Note/**"], &Since::Now, Duration::from_millis(100)).unwrap();
    assert!(!s.start_confirmed());
    assert_eq!(s.start_position(), None);
    drop(log);
}

struct Watched;
struct Any;
impl oliviadb::dsl::AnyModel for Any {
    fn from_any(_: &oliviadb::dsl::Raw) -> oliviadb::Result<Self> {
        Ok(Any)
    }
}
impl oliviadb::dsl::CanWatch for Watched {
    type Change = Any;
    fn watch_path(&self) -> oliviadb::dsl::Path {
        oliviadb::dsl::Path::root("Note")
    }
}

#[test]
fn the_typed_change_stream_exposes_the_start() {
    let f = native_server(true);
    let n = Native::connect_tcp(&f.addr, "token", "k").unwrap();
    let t = std::time::Instant::now();
    let s = oliviadb::dsl::Db::new(n).watch(Watched).stream().unwrap();
    assert!(t.elapsed() >= LATE, "returned only after the start was fixed");
    assert_eq!(s.start_position(), Some("0"));
    assert!(s.start_confirmed());
}

#[test]
fn the_typed_change_stream_of_an_older_server_is_unconfirmed() {
    let f = native_server(false);
    let n = Native::connect_tcp(&f.addr, "token", "k").unwrap();
    let s = oliviadb::dsl::Db::new(n).watch(Watched).stream().unwrap();
    assert_eq!(s.start_position(), None);
    assert!(!s.start_confirmed());
}

#[cfg(feature = "async")]
#[tokio::test]
async fn the_typed_async_change_stream_exposes_the_start() {
    let f = native_server(true);
    let n = oliviadb::native::AsyncNative::connect_tcp(&f.addr, "token", "k").await.unwrap();
    let s = oliviadb::dsl::Db::new(oliviadb::dsl::AsyncConn::new(n)).watch(Watched).stream_async().await.unwrap();
    assert_eq!(s.start_position(), Some("0"));
}
