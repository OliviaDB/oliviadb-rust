// SPDX-License-Identifier: Apache-2.0
//! Transaction handles (spec `native-protocol.md` 4.15) against a server written here: what is sent
//! with and without the capability `txn.id`, a fresh handle per write, its place, the handle of an
//! unknown outcome and the lookup. The route vector is worked out from the format by hand.

use oliviadb::{new_txn_id, txn_route, Client, ErrorKind, Transport};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
struct Seen {
    path: String,
    handle: Option<String>,
    body: String,
}

/// A server that records the writes; `lose`: it closes the connection instead of answering one.
fn fake(features: &'static str, lose: bool) -> (Client, Arc<Mutex<Vec<Seen>>>) {
    let (url, seen, _) = serve(features, lose, 200);
    (client(&[url]), seen)
}

fn client(urls: &[String]) -> Client {
    Client::builder(urls.to_vec()).api_key("k").retries(0).retry_for(std::time::Duration::ZERO).build().unwrap()
}

/// `caps_status` 0: the capabilities are never answered. The URL, the writes, how often asked.
fn serve(features: &'static str, lose: bool, caps_status: u16) -> (String, Arc<Mutex<Vec<Seen>>>, Arc<AtomicUsize>) {
    let asked = Arc::new(AtomicUsize::new(0));
    let asks = asked.clone();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let kept = kept.clone();
            let asks = asks.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let path = line.split(' ').nth(1).unwrap_or_default().to_string();
                    let (mut length, mut handle) = (0, None);
                    loop {
                        let mut h = String::new();
                        reader.read_line(&mut h).unwrap();
                        let Some((k, v)) = h.trim().split_once(':') else { break };
                        match k.to_ascii_lowercase().as_str() {
                            "content-length" => length = v.trim().parse().unwrap(),
                            "oliviadb-txn-id" => handle = Some(v.trim().to_string()),
                            _ => {}
                        }
                    }
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    let body = String::from_utf8(body).unwrap();
                    let mut status = 200;
                    let answer = if path == "/v1/capabilities" {
                        asks.fetch_add(1, Ordering::SeqCst);
                        if caps_status == 0 {
                            std::thread::sleep(std::time::Duration::from_secs(10));
                            return;
                        }
                        status = caps_status;
                        format!("{{\"features\":[{features}],\"limits\":{{}}}}")
                    } else {
                        let lookup = body.contains("\"lookup\":true");
                        kept.lock().unwrap().push(Seen { path, handle, body });
                        if lookup {
                            "{\"state\":\"never\"}".to_string()
                        } else if lose {
                            let _ = stream.shutdown(std::net::Shutdown::Both);
                            return;
                        } else {
                            "{\"version\":\"1\",\"results\":[]}".to_string()
                        }
                    };
                    write!(stream, "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{answer}", answer.len()).unwrap();
                }
            });
        }
    });
    (url, seen, asked)
}

fn route_of(handle: &str) -> String {
    let mut bits = 0u32;
    let mut n = 0;
    let mut raw = Vec::new();
    for c in handle.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => panic!("not base64url without padding: {handle}"),
        };
        bits = bits << 6 | u32::from(v);
        n += 6;
        if n >= 8 {
            n -= 8;
            raw.push((bits >> n) as u8);
        }
    }
    assert_eq!(raw[0], 1);
    String::from_utf8(raw[17..].to_vec()).unwrap()
}

fn member(body: &str, name: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(body).unwrap();
    v[name].as_str().map(String::from)
}

const TXN: &str = r#"{"ops":[{"op":"insert","path":"Shop/c1/Line/+"}]}"#;

#[test]
fn format_and_route() {
    assert_eq!(route_of(&new_txn_id(&["Shop/c1/Line/1"])), "/Shop/c1");
    assert_eq!(new_txn_id(&[]).len(), 23);
    assert_ne!(new_txn_id(&["Shop/c1"]), new_txn_id(&["Shop/c1"]));
    assert_eq!(txn_route(&["Shop/+", "Shop/$a/Line/1", "Shop/c2"]), "/Shop/c2");
    assert_eq!(txn_route(&["Shop"]), "");
    assert_eq!(txn_route(&["Shop/*"]), "");
    assert_eq!(txn_route(&["/Shop/a%2Fb/Line"]), "/Shop/a%2Fb");
    assert_eq!(txn_route(&[&format!("Shop/{}", "x".repeat(2043))]), "");
}

#[test]
fn without_the_capability_nothing_is_sent() {
    let (c, seen) = fake("\"txn.conditions\"", false);
    c.send("POST", "/v1/txn", Some(TXN)).unwrap();
    c.send("PATCH", "/v1/aggregates/Shop/c1", Some("{}")).unwrap();
    for s in seen.lock().unwrap().iter() {
        assert_eq!(s.handle, None);
        assert_eq!(member(&s.body, "txn_id"), None);
    }
    assert!(matches!(c.outcome(&new_txn_id(&[])), Err(oliviadb::Error::NotSupported(_))));
    let mine = c.send_handled("PATCH", "/v1/aggregates/Shop/c1", Some("{}"), &new_txn_id(&[]));
    assert!(matches!(mine, Err(oliviadb::Error::NotSupported(_))));
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[test]
fn a_fresh_handle_per_write_in_its_place() {
    let (c, seen) = fake("\"txn.id\"", false);
    c.send("POST", "/v1/txn", Some(TXN)).unwrap();
    c.send("POST", "/v1/txn", Some(TXN)).unwrap();
    c.send("DELETE", "/v1/aggregates/Shop/c1/Line/1", Some("{}")).unwrap();
    c.send_keyed("PATCH", "/v1/aggregates/Shop/c1", Some("{}"), "k2").unwrap();
    let s = seen.lock().unwrap().clone();
    let a = member(&s[0].body, "txn_id").unwrap();
    assert_ne!(Some(&a), member(&s[1].body, "txn_id").as_ref());
    assert_eq!(route_of(&a), "/Shop/c1");
    assert_eq!(route_of(s[2].handle.as_deref().unwrap()), "/Shop/c1");
    assert_eq!(s[3].handle, None);
    assert!(s.iter().all(|s| !s.path.contains(&a)));
    assert_eq!(c.outcome(&a).unwrap()["state"], "never");
    let last = seen.lock().unwrap().last().unwrap().clone();
    assert_eq!(member(&last.body, "txn_id"), Some(a));
}

#[test]
fn a_lost_answer_carries_the_handle() {
    let (c, seen) = fake("\"txn.id\"", true);
    let one = c.send("POST", "/v1/txn", Some(TXN)).unwrap_err();
    assert_eq!(one.kind(), ErrorKind::OutcomeUnknown, "{one}");
    assert_eq!(one.txn_id(), member(&seen.lock().unwrap()[0].body, "txn_id").as_deref());
    let two = c.send("PATCH", "/v1/aggregates/Shop/c1", Some("{}")).unwrap_err();
    assert_eq!(two.txn_id(), seen.lock().unwrap().last().unwrap().handle.as_deref());
    assert!(two.txn_id().is_some());
    assert_ne!(one.txn_id(), two.txn_id());
}

#[test]
fn the_capabilities_never_fail_or_hold_a_write() {
    for status in [401, 403, 404, 500, 503, 0] {
        let (url, seen, asked) = serve("\"txn.id\"", false, status);
        let c = client(&[url]);
        let t0 = std::time::Instant::now();
        c.send("POST", "/v1/txn", Some(TXN)).unwrap();
        c.send("PATCH", "/v1/aggregates/Shop/c1", Some("{}")).unwrap();
        assert!(t0.elapsed() < std::time::Duration::from_secs(4), "status {status}");
        assert_eq!(asked.load(Ordering::SeqCst), 1, "status {status}");
        assert_eq!(member(&seen.lock().unwrap()[0].body, "txn_id"), None);
        assert_eq!(seen.lock().unwrap()[1].handle, None);
        // A handle the caller stored is never dropped: the write is refused, not sent.
        assert!(c.send_handled("PATCH", "/v1/aggregates/Shop/c1", Some("{}"), &new_txn_id(&[])).is_err());
        assert_eq!(seen.lock().unwrap().len(), 2);
    }
}

#[test]
fn first_writes_at_once_ask_once() {
    let (url, seen, asked) = serve("\"txn.id\"", false, 200);
    let c = client(&[url]);
    std::thread::scope(|s| {
        for _ in 0..5 {
            s.spawn(|| c.send("POST", "/v1/txn", Some(TXN)).unwrap());
        }
    });
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    let handles: std::collections::HashSet<_> = seen.lock().unwrap().iter().map(|s| member(&s.body, "txn_id")).collect();
    assert_eq!(handles.len(), 5);
}

#[test]
fn a_node_without_the_capability_never_gets_the_member() {
    // A pair in a rolling upgrade: one node knows the capability, the other does not.
    let (older, seen, _) = serve("\"txn.conditions\"", false, 200);
    let (newer, _, asked) = serve("\"txn.id\"", false, 200);
    let c = client(&[older, newer]);
    c.send("POST", "/v1/txn", Some(TXN)).unwrap();
    c.send("DELETE", "/v1/aggregates/Shop/c1", Some("{}")).unwrap();
    let s = seen.lock().unwrap().clone();
    assert_eq!(member(&s[0].body, "txn_id"), None);
    assert_eq!(s[1].handle, None);
    assert_eq!(asked.load(Ordering::SeqCst), 0);
}
