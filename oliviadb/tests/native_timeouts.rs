// SPDX-License-Identifier: Apache-2.0
//! The time limit of a connection (OliviaDB/oliviadb#106): the limit given to `connect_tcp_timeout`
//! also bounds a **write** after the handshake. A server that completes the handshake and then
//! stops reading must not hold a request, and the connection's lock, for ever: the request
//! fails (outcome unknown, part of the frame was sent) and the connection is closed, since the
//! next frame would follow a partial one. The expected behaviour is the one the issue asks for;
//! the handshake bytes are those of spec `native-protocol.md` section 3.

use oliviadb::native::Native;
use serde_json::json;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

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

#[test]
fn a_write_to_a_peer_that_stopped_reading_times_out_and_closes_the_connection() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let (hold_tx, hold_rx) = channel::<()>();
    std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        for _ in 0..2 {
            read_frame(&mut s);
        }
        let mut ready = vec![0, 1, 4];
        ready.extend_from_slice(b"test");
        ready.extend_from_slice(&(64u32 << 20).to_be_bytes());
        ready.push(0);
        s.write_all(&frame(0x02, 1, &ready)).unwrap();
        s.write_all(&frame(0x04, 1, &[1, b't', 1, b'p'])).unwrap();
        // Never read again; keep the socket open until the test is over.
        let _ = hold_rx.recv_timeout(Duration::from_secs(60));
    });
    let n = Native::connect_tcp_timeout(&addr, "token", "k", Duration::from_millis(500)).unwrap();
    let (tx, rx) = channel();
    let n2 = n.clone();
    std::thread::spawn(move || {
        let t0 = Instant::now();
        let r = n2.write("POST", "Note/N1", &json!({"text": "x".repeat(24 << 20)}));
        let _ = tx.send((r.is_err(), t0.elapsed()));
    });
    let (failed, took) = rx.recv_timeout(Duration::from_secs(20)).expect("the write must time out, not wait for ever");
    assert!(failed, "the write cannot have succeeded");
    assert!(took < Duration::from_secs(15), "took {took:?}");
    assert!(n.is_closed(), "a partly written frame ends the connection");
    drop(hold_tx);
}
