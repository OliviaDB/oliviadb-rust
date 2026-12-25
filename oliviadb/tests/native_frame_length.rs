// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#968: a frame longer than the connection accepts is refused at its header,
//! before its body arrives (spec `native-protocol.md` section 2, "The length a client accepts"),
//! against an in-process server that announces a length and sends no body.

use oliviadb::native::Native;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

const MIB: u64 = 1 << 20;
const ROWS: u8 = 0x12;
const JSON: u8 = 0x13;
const CHANGE: u8 = 0x15;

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

/// Answers one handshake with `max_frame` and the first request with the bare header of a frame
/// of `size` bytes in all.
fn server(max_frame: u32, op: u8, size: u64) -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        read_frame(&mut s);
        read_frame(&mut s);
        let mut ready = vec![0, 1, 4];
        ready.extend_from_slice(b"test");
        ready.extend_from_slice(&max_frame.to_be_bytes());
        ready.push(0);
        s.write_all(&frame(0x02, 1, &ready)).unwrap();
        s.write_all(&frame(0x04, 1, &[1, b't', 1, b'p'])).unwrap();
        let request = read_frame(&mut s);
        let mut header = ((size - 4) as u32).to_be_bytes().to_vec();
        header.extend_from_slice(&[op, 0]);
        header.extend_from_slice(&request[2..6]);
        s.write_all(&header).unwrap();
        let _ = s.read(&mut [0u8; 64]); // until the client closes
    });
    addr
}

/// max_frame of READY, the opcode, the size announced, the bound the refusal names.
const CASES: [(u32, u8, u64, u64); 6] = [
    (1 << 20, JSON, MIB + 1, MIB),
    (4 << 20, JSON, 4 * MIB + 1, 4 * MIB),
    (1 << 20, ROWS, u32::MAX as u64, 4 * MIB),
    // A server's smaller max_frame does not go below the default.
    (4096, JSON, MIB + 1, MIB),
    // A CHANGE and a result's last ROWS frame may be four times as long.
    (1 << 20, CHANGE, 4 * MIB + 1, 4 * MIB),
    (1 << 20, ROWS, 4 * MIB + 1, 4 * MIB),
];

#[test]
fn a_frame_above_max_frame_is_refused_at_its_header() {
    for (max_frame, op, size, most) in CASES {
        let addr = server(max_frame, op, size);
        let n = Native::connect_tcp_timeout(&addr, "token", "k", Duration::from_secs(10)).unwrap();
        let Err(e) = n.get("Acct/A00001", &[]) else { panic!("a frame above max_frame was read") };
        let e = e.to_string();
        assert!(e.contains(&format!("above max_frame (at most {most} here)")), "{e}");
    }
}

#[cfg(feature = "async")]
#[tokio::test]
async fn the_async_client_refuses_it_too() {
    for (max_frame, op, size, most) in CASES {
        let addr = server(max_frame, op, size);
        let n = oliviadb::native::AsyncNative::connect_tcp_timeout(&addr, "token", "k", Duration::from_secs(10)).await.unwrap();
        let Err(e) = n.get("Acct/A00001", &[]).await else { panic!("a frame above max_frame was read") };
        let e = e.to_string();
        assert!(e.contains(&format!("above max_frame (at most {most} here)")), "{e}");
    }
}
