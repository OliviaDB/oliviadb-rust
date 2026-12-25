// SPDX-License-Identifier: Apache-2.0
//! A redirect is an error that names the status and the `Location`: it is never followed and
//! never taken as success, so a write that did not reach the server does not look done.

use oliviadb::{Client, Transport};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

#[test]
fn a_redirect_is_an_error() {
    let status = Arc::new(Mutex::new(302));
    let followed = Arc::new(Mutex::new(Vec::<String>::new()));
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let (st, fw) = (status.clone(), followed.clone());
    std::thread::spawn(move || {
        for c in l.incoming() {
            let mut c = c.unwrap();
            let mut r = BufReader::new(c.try_clone().unwrap());
            let (mut first, mut line, mut length) = (String::new(), String::new(), 0);
            if r.read_line(&mut first).unwrap_or(0) == 0 {
                continue;
            }
            while r.read_line(&mut line).unwrap() > 2 {
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
                line.clear();
            }
            r.read_exact(&mut vec![0; length]).unwrap();
            let head = if first.contains(" /elsewhere") {
                fw.lock().unwrap().push(first);
                "200 OK".to_string()
            } else {
                format!("{} Moved\r\nlocation: /elsewhere", st.lock().unwrap())
            };
            let _ = c.write_all(format!("HTTP/1.1 {head}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").as_bytes());
        }
    });
    let client = Client::builder([url.as_str()]).api_key("k").retries(0).build().unwrap();
    for s in [301, 302, 303, 307, 308] {
        *status.lock().unwrap() = s;
        for (method, body) in [("POST", Some("{}")), ("GET", None)] {
            let (got, text) = client.send(method, "/v1/state/put", body).unwrap();
            assert_eq!(got, s, "{method}: {text}");
            assert!(text.contains("/elsewhere"), "{method} {s}: {text}");
        }
    }
    assert_eq!(*followed.lock().unwrap(), Vec::<String>::new());
}
