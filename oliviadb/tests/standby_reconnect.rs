// SPDX-License-Identifier: Apache-2.0
//! A node that does not serve (a standby, or one shutting down) is left together with its
//! connection: behind one address for both nodes of a high-availability pair (a Kubernetes
//! Service, a TCP load balancer) the node is picked per connection, so a request sent again on the
//! kept connection reaches the same node for ever. The 503 is the one of the HA listener (core
//! `docs/ha.md`).

use oliviadb::Client;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Seen = Arc<Mutex<Vec<(usize, u16)>>>;

/// The first connection reaches the node that answers `kind` 503, later ones a node that serves:
/// the URL and, per request, its connection and status.
fn service(kind: &'static str) -> (String, Seen) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(vec![]));
    let log = seen.clone();
    std::thread::spawn(move || {
        for (conn, c) in l.incoming().enumerate() {
            let (Ok(c), log) = (c, log.clone()) else { continue };
            std::thread::spawn(move || {
                let mut r = BufReader::new(c.try_clone().unwrap());
                let mut w = c;
                loop {
                    let (mut len, mut line) = (0usize, String::new());
                    if r.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    while line.trim_end() != "" {
                        line.clear();
                        r.read_line(&mut line).unwrap();
                        if let Some((k, v)) = line.split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                len = v.trim().parse().unwrap();
                            }
                        }
                    }
                    r.read_exact(&mut vec![0; len]).unwrap();
                    let status = if conn == 0 { 503 } else { 200 };
                    log.lock().unwrap().push((conn, status));
                    let body = if status == 503 {
                        format!(r#"{{"type":"{kind}","status":503,"retryable":true}}"#)
                    } else {
                        r#"{"path":"Shelf/s1","key":{"id":"s1"},"fields":{},"layout":"sha256:0","version":5}"#.to_string()
                    };
                    let after = if status == 503 { "retry-after-ms: 10\r\n" } else { "" };
                    let head = format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n{after}\r\n", body.len());
                    if w.write_all(format!("{head}{body}").as_bytes()).is_err() {
                        return;
                    }
                }
            });
        }
    });
    (url, seen)
}

fn client(url: &str) -> Client {
    Client::builder([url]).api_key("k").retries(2).retry_for(Duration::ZERO).build().unwrap()
}

#[test]
fn the_next_try_after_a_node_that_does_not_serve_is_a_new_connection() {
    for kind in ["unavailable", "shutting-down"] {
        let (url, seen) = service(kind);
        client(&url).path("Shelf/s1").unwrap();
        assert_eq!(*seen.lock().unwrap(), [(0, 503), (1, 200)], "{kind}");
    }
}

#[test]
fn a_busy_node_keeps_its_connection() {
    let (url, seen) = service("busy");
    client(&url).path("Shelf/s1").unwrap_err();
    assert_eq!(*seen.lock().unwrap(), [(0, 503), (0, 503), (0, 503)]);
}
