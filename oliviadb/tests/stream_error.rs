// SPDX-License-Identifier: Apache-2.0
//! The server's `error` event, with which it ends a stream (a drain at SIGTERM), is never handed out
//! as a change: the stream resumes after the last event (OliviaDB/oliviadb#939).

use oliviadb::{Client, Since};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;

#[test]
fn an_error_event_is_not_a_change_and_the_stream_resumes() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let answers = [
            "id: 1\nevent: change\ndata: {}\n\nevent: error\ndata: {\"title\":\"shutting down\",\"status\":503,\"retryable\":true}\n\n",
            "id: 2\nevent: change\ndata: {}\n\nevent: error\ndata: {\"title\":\"unauthorized\",\"status\":401,\"retryable\":false}\n\n",
        ];
        let mut resumed_after = vec![];
        for body in answers {
            let (mut s, _) = l.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("last-event-id:") {
                    resumed_after.push(v.trim().to_string());
                }
            }
            write!(s, "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{body}").unwrap();
        }
        resumed_after
    });
    let c = Client::builder([url.as_str()]).api_key("k").build().unwrap();
    let mut s = c.change_stream(&["Note/**"], &Since::Now);
    for id in ["1", "2"] {
        let e = s.next().unwrap().unwrap();
        assert_eq!((e.kind.as_str(), e.id.as_deref()), ("change", Some(id)));
    }
    let e = s.next().unwrap().unwrap_err();
    assert_eq!(e.status(), Some(401), "{e}");
    assert_eq!(server.join().unwrap(), ["1"]);
}
