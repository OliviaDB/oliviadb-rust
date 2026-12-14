// SPDX-License-Identifier: Apache-2.0
//! Tracing hooks (OliviaDB/oliviadb#111) against stub servers: the HTTP client sends the
//! `traceparent` header (W3C Trace Context 3.2: `00-<32 hex>-<16 hex>-<2 hex>`) asked of the
//! function for each request, and the native client sends it as the request's `traceparent`
//! parameter (spec `native-protocol.md` section 4, the request's parameters); the `on_request`
//! hook is told of each call once when it ends, with the status, and a panicking hook does not
//! fail the request.

use oliviadb::native::Native;
use oliviadb::{new_traceparent, Client, Protocol, Transport};
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Events = Arc<Mutex<Vec<(Protocol, String, String, u16, Option<String>)>>>;

fn http_stub(answer_status: u16) -> (String, Arc<Mutex<Vec<Option<String>>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(vec![]));
    let s2 = seen.clone();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(c) = c else { continue };
            let s3 = s2.clone();
            std::thread::spawn(move || {
                let mut r = BufReader::new(c.try_clone().unwrap());
                loop {
                    let mut tp = None;
                    let mut len = 0usize;
                    let mut first = String::new();
                    if r.read_line(&mut first).unwrap_or(0) == 0 {
                        return;
                    }
                    loop {
                        let mut l = String::new();
                        if r.read_line(&mut l).unwrap_or(0) == 0 {
                            return;
                        }
                        let l = l.trim_end().to_string();
                        if l.is_empty() {
                            break;
                        }
                        if let Some((k, v)) = l.split_once(':') {
                            match k.to_ascii_lowercase().as_str() {
                                "traceparent" => tp = Some(v.trim().to_string()),
                                "content-length" => len = v.trim().parse().unwrap_or(0),
                                _ => {}
                            }
                        }
                    }
                    let mut body = vec![0u8; len];
                    r.read_exact(&mut body).unwrap();
                    s3.lock().unwrap().push(tp);
                    let b = r#"{"ok":true}"#;
                    let mut w = c.try_clone().unwrap();
                    write!(w, "HTTP/1.1 {answer_status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{b}", b.len()).unwrap();
                }
            });
        }
    });
    (url, seen)
}

fn w3c_shape(t: &str) -> bool {
    let p: Vec<&str> = t.split('-').collect();
    p.len() == 4
        && p[0] == "00"
        && p[1].len() == 32
        && p[2].len() == 16
        && p[3].len() == 2
        && t.bytes().all(|b| b == b'-' || b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[test]
fn the_http_client_sends_a_traceparent_per_request_and_tells_the_hook() {
    let (url, seen) = http_stub(404);
    let events: Events = Events::default();
    let e2 = events.clone();
    let n = Arc::new(Mutex::new(0u32));
    let client = Client::builder([url.as_str()])
        .api_key("k")
        .traceparent_with(move || {
            let mut n = n.lock().unwrap();
            *n += 1;
            // The second request has no span: it carries no header.
            (*n != 2).then(|| new_traceparent(true))
        })
        .on_request(move |e| {
            e2.lock().unwrap().push((e.protocol, e.method.to_string(), e.path.to_string(), e.status, e.traceparent.map(String::from)));
            panic!("a hook cannot fail a request");
        })
        .build()
        .unwrap();
    for _ in 0..3 {
        let (status, _) = client.send("GET", "/v1/aggregates/Account/A-1", None).unwrap();
        assert_eq!(status, 404);
    }
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 3);
    assert!(w3c_shape(seen[0].as_deref().unwrap()), "{seen:?}");
    assert_eq!(seen[1], None);
    assert!(w3c_shape(seen[2].as_deref().unwrap()));
    assert_ne!(seen[0], seen[2], "a traceparent per request");
    let ev = events.lock().unwrap().clone();
    assert_eq!(ev.len(), 3, "one event per call");
    assert_eq!((ev[0].0, ev[0].1.as_str(), ev[0].2.as_str(), ev[0].3), (Protocol::Http, "GET", "/v1/aggregates/Account/A-1", 404));
    assert_eq!(ev[0].4, seen[0], "the event names the traceparent that was sent");
    assert_eq!(ev[1].4, None);
}

fn frame(op: u8, stream: u32, body: &[u8]) -> Vec<u8> {
    let mut f = ((6 + body.len()) as u32).to_be_bytes().to_vec();
    f.extend_from_slice(&[op, 0]);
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

#[test]
fn the_native_client_sends_the_traceparent_as_a_parameter_and_tells_the_hook() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        for _ in 0..2 {
            read_frame(&mut s).unwrap();
        }
        let mut ready = vec![0, 1, 4];
        ready.extend_from_slice(b"test");
        ready.extend_from_slice(&(1u32 << 20).to_be_bytes());
        ready.push(0);
        s.write_all(&frame(0x02, 1, &ready)).unwrap();
        s.write_all(&frame(0x04, 1, &[1, b't', 1, b'p'])).unwrap();
        while let Some((op, stream, body)) = read_frame(&mut s) {
            if op == 0x10 {
                let _ = tx.send(body);
                let answer = br#"{"ok":true}"#;
                let mut b = 200u16.to_be_bytes().to_vec();
                b.push(answer.len() as u8);
                b.extend_from_slice(answer);
                s.write_all(&frame(0x13, stream, &b)).unwrap();
            }
        }
    });
    let native = Native::connect_tcp(&addr, "token", "k").unwrap();
    native.set_keepalive(None);
    let events: Events = Events::default();
    let e2 = events.clone();
    let tp = new_traceparent(false);
    let tp2 = tp.clone();
    native.observe(
        Some(oliviadb::Traceparent::from_fn(move || Some(tp2.clone()))),
        Some(Arc::new(move |e| {
            e2.lock().unwrap().push((e.protocol, e.method.to_string(), e.path.to_string(), e.status, e.traceparent.map(String::from)));
        })),
    );
    assert_eq!(native.batch_get(&json!({"paths": []})).unwrap().0, 200);
    let body = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    // route 0x12, empty path, one parameter: traceparent
    assert_eq!(body[0], 0x12);
    let text = String::from_utf8_lossy(&body).to_string();
    assert!(text.contains("traceparent") && text.contains(&tp), "{text}");
    let ev = events.lock().unwrap().clone();
    assert_eq!(ev.len(), 1);
    assert_eq!((ev[0].0, ev[0].1.as_str(), ev[0].3, ev[0].4.as_deref()), (Protocol::Native, "BATCH_GET", 200, Some(tp.as_str())));
    // Without tracing the parameter is not there.
    native.observe(None, None);
    native.txn(&json!({"ops": []})).unwrap();
    let body = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(!String::from_utf8_lossy(&body).contains("traceparent"));
}
