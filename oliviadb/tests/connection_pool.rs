// SPDX-License-Identifier: Apache-2.0
//! The HTTP client keeps the connections of concurrent callers: ureq's own default is 3 idle
//! connections per host, so with more callers than that connections were closed and opened all
//! the time, and a busy program could use up its local ports.

use oliviadb::Client;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// A node that keeps every connection open and counts them: the URL and the count.
fn service() -> (String, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let connections = Arc::new(AtomicUsize::new(0));
    let count = connections.clone();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(c) = c else { continue };
            count.fetch_add(1, Ordering::SeqCst);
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
                    let body = r#"{"path":"Shelf/s1","key":{"id":"s1"},"fields":{},"layout":"sha256:0","version":5}"#;
                    let head = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n", body.len());
                    if w.write_all(format!("{head}{body}").as_bytes()).is_err() {
                        return;
                    }
                }
            });
        }
    });
    (url, connections)
}

#[test]
fn concurrent_callers_reuse_their_connections() {
    const CALLERS: usize = 32;
    const REQUESTS: usize = 2000;
    let (url, connections) = service();
    let client = Client::builder([url.as_str()]).api_key("k").build().unwrap();
    let taken = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..CALLERS {
            s.spawn(|| {
                while taken.fetch_add(1, Ordering::SeqCst) < REQUESTS {
                    client.path("Shelf/s1").unwrap();
                }
            });
        }
    });
    let opened = connections.load(Ordering::SeqCst);
    assert!(opened <= CALLERS, "{opened} connections for {CALLERS} callers and {REQUESTS} requests");
}
