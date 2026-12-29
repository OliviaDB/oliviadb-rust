// SPDX-License-Identifier: Apache-2.0
//! A body the server refuses (413) is a 413, not "may have been applied" (OliviaDB/oliviadb#175,
//! the point of #167). The stub answers and closes before it has read the body, as a server with
//! a body limit does; the client's send then fails with EPIPE or a reset and the answer is still
//! there to read. The rule is the network API's retry contract (core `docs/network-api.md`,
//! "Errors"): an answer that says "not done" ends the request; with no answer the failure stands.

use oliviadb::memory::StatePut;
use oliviadb::{Client, Error};
use std::io::{Read, Write};
use std::net::TcpListener;

const PROBLEM: &str = r#"{"type":"https://olivia-db.com/problems/payload-too-large","title":"too large","detail":"body","retryable":false}"#;

fn refusing(answer: bool) -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { continue };
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut b = [0u8; 4096];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match c.read(&mut b) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&b[..n]),
                    }
                }
                if answer {
                    let _ = write!(
                        c,
                        "HTTP/1.1 413 Payload Too Large\r\nContent-Type: application/problem+json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{PROBLEM}",
                        PROBLEM.len()
                    );
                }
                // closed without reading the body
            });
        }
    });
    url
}

fn big() -> StatePut {
    StatePut {
        namespace: vec!["big".into()],
        key: "k".into(),
        value: serde_json::json!({"c": "x".repeat(8_000_000)}),
        ttl_ms: None,
        expected_revision: None,
        index: None,
        ..Default::default()
    }
}

#[test]
fn a_refusal_is_read_before_the_send_failure_counts() {
    let c = Client::connect(&refusing(true), "k").unwrap();
    match c.state_put(&big()) {
        Err(e @ Error::Api(_)) => assert_eq!(e.status(), Some(413)),
        other => panic!("expected the 413, got {other:?}"),
    }
}

#[test]
fn no_answer_stays_an_io_failure() {
    let c = Client::connect(&refusing(false), "k").unwrap();
    assert!(matches!(c.state_put(&big()), Err(Error::Io(_))), "no answer: the outcome is unknown");
}
