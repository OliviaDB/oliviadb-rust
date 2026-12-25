// SPDX-License-Identifier: Apache-2.0
//! A request the server answers 503 `busy` (OliviaDB/oliviadb#262): the request was not carried out
//! and the answer is `retryable`, so the native client sends it again with a growing pause, for
//! 10 s by default, as the Python, TypeScript and Java clients do. Expected behaviour: spec
//! `server-limits.md` section 8; frame layouts: spec `native-protocol.md`.

use oliviadb::native::Native;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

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

fn error(status: u16, json: &str) -> Vec<u8> {
    let mut b = status.to_be_bytes().to_vec();
    b.push(json.len() as u8);
    b.extend_from_slice(json.as_bytes());
    b
}

/// A server that answers the first `busy` requests 503 busy and every later one 404.
fn server(busy: usize) -> (String, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let seen = Arc::new(AtomicUsize::new(0));
    let seen2 = seen.clone();
    std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        read_frame(&mut s).expect("HELLO");
        read_frame(&mut s).expect("AUTH");
        let mut ready = vec![0, 1, 4];
        ready.extend_from_slice(b"test");
        ready.extend_from_slice(&(1u32 << 20).to_be_bytes());
        ready.push(0);
        s.write_all(&frame(0x02, 1, &ready)).unwrap();
        s.write_all(&frame(0x04, 1, &[1, b't', 1, b'p'])).unwrap();
        while let Some((_, stream, _)) = read_frame(&mut s) {
            let n = seen2.fetch_add(1, Ordering::SeqCst);
            let body = if n < busy {
                error(503, r#"{"type":"https://olivia-db.com/problems/busy","status":503,"retryable":true}"#)
            } else {
                error(404, r#"{"type":"https://olivia-db.com/problems/not-found","status":404}"#)
            };
            s.write_all(&frame(0x14, stream, &body)).unwrap();
        }
    });
    (addr, seen)
}

#[test]
fn a_busy_answer_is_sent_again_until_the_server_has_room() {
    let (addr, seen) = server(3);
    let n = Native::connect_tcp(&addr, "token", "k").unwrap();
    let t = Instant::now();
    let e = n.get("Note/N1", &[]).err().expect("an error");
    assert_eq!(e.status(), Some(404), "the answer after the busy ones is the caller's: {e}");
    assert_eq!(seen.load(Ordering::SeqCst), 4, "three busy answers, then the fourth try");
    // Each pause is drawn from its upper half.
    assert!(t.elapsed() >= Duration::from_millis(25 + 50 + 100), "the pause grows: {:?}", t.elapsed());
}

#[test]
fn a_write_is_sent_again_as_well_because_a_busy_request_was_not_run() {
    let (addr, seen) = server(2);
    let n = Native::connect_tcp(&addr, "token", "k").unwrap();
    let e = n.write("POST", "Note/N1", &serde_json::json!({"text": "x"})).unwrap_err();
    assert_eq!(e.status(), Some(404), "{e}");
    assert_eq!(seen.load(Ordering::SeqCst), 3);
}

#[test]
fn busy_retry_zero_returns_the_first_busy_answer() {
    let (addr, seen) = server(100);
    let n = Native::connect_tcp(&addr, "token", "k").unwrap().busy_retry(Duration::ZERO);
    let e = n.get("Note/N1", &[]).err().expect("an error");
    assert_eq!(e.status(), Some(503), "{e}");
    assert_eq!(seen.load(Ordering::SeqCst), 1);
}

#[test]
fn a_busy_server_is_given_up_after_the_wait() {
    let (addr, seen) = server(1000);
    let n = Native::connect_tcp(&addr, "token", "k").unwrap().busy_retry(Duration::from_millis(400));
    let t = Instant::now();
    let e = n.get("Note/N1", &[]).err().expect("an error");
    assert_eq!(e.status(), Some(503), "{e}");
    assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
    assert!(seen.load(Ordering::SeqCst) >= 2);
}
