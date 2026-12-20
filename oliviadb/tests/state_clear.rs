// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#538: `state_clear` is one `state_delete` with `all`; a server of an earlier
//! release refuses the argument with 422 and gets a delete per document. The stand-in answers
//! the state routes of one namespace holding `a` and `b`, so the counts are what the client sends.

use oliviadb::Client;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

fn stand(takes_all: bool) -> (String, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let mut c = c.unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let (head, body) = loop {
                let n = c.read(&mut chunk).unwrap();
                if n == 0 {
                    break (String::new(), String::new());
                }
                buf.extend_from_slice(&chunk[..n]);
                let t = String::from_utf8_lossy(&buf).to_string();
                if let Some(i) = t.find("\r\n\r\n") {
                    let len = t[..i]
                        .to_lowercase()
                        .split("content-length:")
                        .nth(1)
                        .map(|r| r.trim().split("\r\n").next().unwrap().parse::<usize>().unwrap())
                        .unwrap_or(0);
                    if t.len() >= i + 4 + len {
                        break (t[..i].to_string(), t[i + 4..i + 4 + len].to_string());
                    }
                }
            };
            let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
            s2.lock().unwrap().push(format!("{path} {body}"));
            let (status, answer) = if path == "/v1/state/list" {
                ("200 OK", r#"{"items":[{"key":"a"},{"key":"b"}],"next":null}"#.to_string())
            } else if body.contains("\"all\"") {
                if takes_all {
                    ("200 OK", r#"{"deleted":2}"#.to_string())
                } else {
                    (
                        "422 Unprocessable Entity",
                        r#"{"type":"about:blank","title":"x","detail":"state_delete: unknown argument `all`","retryable":false}"#.to_string(),
                    )
                }
            } else {
                ("200 OK", r#"{"deleted":1}"#.to_string())
            };
            let r = format!("HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}", answer.len());
            c.write_all(r.as_bytes()).unwrap();
        }
    });
    (url, seen)
}

#[test]
fn one_request_with_all() {
    let (url, seen) = stand(true);
    let c = Client::builder([url]).api_key("k").build().unwrap();
    assert_eq!(c.state_clear(&["s"]).unwrap(), 2);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(seen[0].starts_with("/v1/state/delete ") && seen[0].contains("\"all\":true"), "{seen:?}");
}

#[test]
fn an_older_server_gets_a_delete_per_document() {
    let (url, seen) = stand(false);
    let c = Client::builder([url]).api_key("k").build().unwrap();
    assert_eq!(c.state_clear(&["s"]).unwrap(), 2);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 4, "{seen:?}");
    assert!(seen[3].contains("\"key\":\"b\"") && !seen[3].contains("prefix"), "{seen:?}");
}
