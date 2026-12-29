// SPDX-License-Identifier: Apache-2.0
//! A request that waits for a free stream (the server's `max_streams` requests are in flight, here
//! a change stream that holds the only one) keeps the connection's timeout, and fails as not sent.
//! The handshake bytes are those of spec `native-protocol.md` section 3.

use oliviadb::native::Native;
use serde_json::json;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{channel, Sender};
use std::time::Duration;

fn frame(op: u8, stream: u32, body: &[u8]) -> Vec<u8> {
    let mut f = ((6 + body.len()) as u32).to_be_bytes().to_vec();
    f.push(op);
    f.push(0);
    f.extend_from_slice(&stream.to_be_bytes());
    f.extend_from_slice(body);
    f
}

fn read_frame(s: &mut std::net::TcpStream) {
    let mut len = [0u8; 4];
    s.read_exact(&mut len).unwrap();
    let mut f = vec![0u8; u32::from_be_bytes(len) as usize];
    s.read_exact(&mut f).unwrap();
}

/// A server with `max_streams` 1 that answers nothing after the handshake.
fn server() -> (String, Sender<()>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let (end, hold) = channel::<()>();
    std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        for _ in 0..2 {
            read_frame(&mut s);
        }
        let mut ready = vec![0, 1, 4];
        ready.extend_from_slice(b"test");
        ready.extend_from_slice(&(1u32 << 20).to_be_bytes());
        ready.push(1);
        ready.push(11);
        ready.extend_from_slice(b"max_streams");
        ready.push(1);
        ready.push(b'1');
        s.write_all(&frame(0x02, 1, &ready)).unwrap();
        s.write_all(&frame(0x04, 1, &[1, b't', 1, b'p'])).unwrap();
        let _ = hold.recv_timeout(Duration::from_secs(60));
    });
    (addr, end)
}

#[test]
fn a_request_waiting_for_a_stream_keeps_its_timeout() {
    let (addr, end) = server();
    let n = Native::connect_tcp(&addr, "token", "k").unwrap();
    let _holds = n.changes(&["Note/*"], "now").unwrap();
    n.set_timeout(Some(Duration::from_millis(500)));
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(n.write("POST", "Note/N1", &json!({"text": "x"})));
    });
    let e = rx.recv_timeout(Duration::from_secs(10)).expect("the wait for a stream ends with the timeout").unwrap_err();
    assert!(!e.outcome_unknown(), "nothing was sent: {e}");
    drop(end);
}

#[cfg(feature = "async")]
#[tokio::test]
async fn an_async_request_waiting_for_a_stream_keeps_its_timeout() {
    let (addr, end) = server();
    let n = oliviadb::native::AsyncNative::connect_tcp(&addr, "token", "k").await.unwrap();
    let _holds = n.changes(&["Note/*"], "now").await.unwrap();
    n.set_timeout(Some(Duration::from_millis(500)));
    let body = json!({"text": "x"});
    let e = tokio::time::timeout(Duration::from_secs(10), n.write("POST", "Note/N1", &body))
        .await
        .expect("the wait for a stream ends with the timeout")
        .unwrap_err();
    assert!(!e.outcome_unknown(), "nothing was sent: {e}");
    drop(end);
}
