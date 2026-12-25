// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#952: `to_json(false)` is for a node read; of a listing's answer it is the
//! caller's mistake and says so, against an in-process server that answers a listing.

use oliviadb::native::Native;
use oliviadb::Error;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

fn frame(op: u8, stream: u32, body: &[u8]) -> Vec<u8> {
    let mut f = ((6 + body.len()) as u32).to_be_bytes().to_vec();
    f.push(op);
    f.push(0);
    f.extend_from_slice(&stream.to_be_bytes());
    f.extend_from_slice(body);
    f
}

fn read_frame(s: &mut TcpStream) -> Vec<u8> {
    let mut len = [0u8; 4];
    s.read_exact(&mut len).unwrap();
    let mut f = vec![0u8; u32::from_be_bytes(len) as usize];
    s.read_exact(&mut f).unwrap();
    f
}

/// Answers the first request with an empty listing (a ROWS frame: version, base, no node).
fn server() -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        read_frame(&mut s);
        read_frame(&mut s);
        let mut ready = vec![0, 1, 4];
        ready.extend_from_slice(b"test");
        ready.extend_from_slice(&(1u32 << 20).to_be_bytes());
        ready.push(0);
        s.write_all(&frame(0x02, 1, &ready)).unwrap();
        s.write_all(&frame(0x04, 1, &[1, b't', 1, b'p'])).unwrap();
        let request = read_frame(&mut s);
        let stream = u32::from_be_bytes(request[2..6].try_into().unwrap());
        let mut rows = vec![5];
        rows.extend_from_slice(&9u64.to_be_bytes());
        rows.extend_from_slice(b"\x04Acct");
        s.write_all(&frame(0x12, stream, &rows)).unwrap();
        let _ = s.read(&mut [0u8; 64]);
    });
    addr
}

#[test]
fn a_listing_is_not_a_node_read() {
    let n = Native::connect_tcp(&server(), "token", "k").unwrap();
    let r = n.get("Acct", &[]).unwrap();
    let e = r.to_json(false).unwrap_err();
    assert!(matches!(&e, Error::Config(m) if m.contains("pass true to to_json")), "{e:?}");
    assert_eq!(r.to_json(true).unwrap()["nodes"].as_array().map(Vec::len), Some(0));
}
