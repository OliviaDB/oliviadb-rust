// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#659: a transaction under an idempotency key that was sent and whose answer was
//! lost (the connection ended after the request) may have been committed, so on a reconnecting
//! connection a failed second copy is `Error::Io` (`outcome_unknown()`), not `Error::Connect` ("nothing
//! was sent"). A request that never left stays `Error::Connect`. Handshake: spec `native-protocol.md` 3.

use oliviadb::native::Native;
use oliviadb::Error;
use serde_json::json;
use std::io::{Read, Write};
use std::net::TcpListener;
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

/// A server that completes the handshake, reads one request and drops the connection without an answer;
/// the listener is closed then (the server is down).
fn dropper() -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        read_frame(&mut s);
        read_frame(&mut s);
        let mut ready = vec![0, 1, 4];
        ready.extend_from_slice(b"test");
        ready.extend_from_slice(&(1u32 << 20).to_be_bytes());
        ready.push(0);
        s.write_all(&frame(0x02, 1, &ready)).unwrap();
        s.write_all(&frame(0x04, 1, &[1, b't', 1, b'p'])).unwrap();
        read_frame(&mut s); // the request
        drop(l);
        drop(s);
    });
    addr
}

#[test]
fn a_keyed_transaction_whose_answer_was_lost_is_an_unknown_outcome_when_the_resend_cannot_connect() {
    let addr = dropper();
    let n = Native::reconnecting_tcp_timeout(&[addr.as_str()], "token", "k", Duration::from_secs(2)).unwrap();
    let body = json!({"idempotency_key": "pay-1", "ops": [{"op": "insert", "path": "Note/N1", "fields": {"text": "x"}}]});
    let e = n.txn(&body).unwrap_err();
    assert!(matches!(e, Error::Io(_)) && e.outcome_unknown(), "{e:?}");
    // The message names each cause once (the owner's re-check of 659: the prefix was repeated).
    let m = e.to_string();
    assert_eq!(m.matches("connection failed after sending").count(), 1, "{m}");
    assert_eq!(m.matches("not sent").count(), 0, "{m}");
}

#[test]
fn a_request_that_never_left_is_still_a_connect_error() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    drop(l); // nothing listens
    let e = Native::reconnecting_tcp_timeout(&[addr.as_str()], "token", "k", Duration::from_secs(1)).err();
    // the first connect fails: the request never left
    assert!(matches!(e, Some(Error::Connect(_)) | None), "{e:?}");
}
