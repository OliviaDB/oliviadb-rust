// SPDX-License-Identifier: Apache-2.0
//! A change stream's client-side queue is bounded (OliviaDB/oliviadb#310): a reader that does
//! not read while the server sends more frames than the queue holds gets the frames that were
//! queued, then the error "change buffer full" (status 503), and the client cancels the stream
//! (spec `native-protocol.md` section 3, CANCEL 0x20). The protocol has no per-stream credit,
//! so the limit is the client's own. In-process server: HELLO and AUTH, READY and AUTH_OK,
//! REQUEST, then CHANGE frames (0x15).

use oliviadb::native::Native;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

const REQUEST: u8 = 0x10;
const CHANGE: u8 = 0x15;
const CANCEL: u8 = 0x20;
const LIMIT: Duration = Duration::from_secs(10);
const SENT: usize = 50;
const CAP: usize = 10;

fn frame(op: u8, stream: u32, body: &[u8]) -> Vec<u8> {
    let mut f = ((6 + body.len()) as u32).to_be_bytes().to_vec();
    f.push(op);
    f.push(0);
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

/// A server for one connection that answers the first REQUEST with `SENT` CHANGE frames and
/// reports the opcodes it reads after that.
fn server() -> (String, Receiver<u8>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        for _ in 0..2 {
            read_frame(&mut s).expect("HELLO and AUTH");
        }
        let mut ready = vec![0, 1, 4];
        ready.extend_from_slice(b"test");
        ready.extend_from_slice(&(1u32 << 20).to_be_bytes());
        ready.push(0);
        s.write_all(&frame(0x02, 1, &ready)).unwrap();
        s.write_all(&frame(0x04, 1, &[1, b't', 1, b'p'])).unwrap();
        let (op, stream, _) = read_frame(&mut s).expect("the request");
        assert_eq!(op, REQUEST);
        for _ in 0..SENT {
            s.write_all(&frame(CHANGE, stream, b"\x00")).unwrap();
        }
        while let Some((op, _, _)) = read_frame(&mut s) {
            let _ = tx.send(op);
        }
    });
    (addr, rx)
}

#[test]
fn a_change_stream_queue_is_bounded_and_overflow_is_an_error() {
    let (addr, rx) = server();
    let n = Native::connect_tcp(&addr, "token", "k").unwrap();
    let mut c = n.changes_buffered(&["Note/**"], "now", CAP).unwrap();
    // The server cancels nothing; the client does, once its queue is full.
    let seen = rx.recv_timeout(LIMIT).expect("the client cancels the stream when its queue is full");
    assert_eq!(seen, CANCEL);
    for i in 0..CAP {
        assert!(matches!(c.next(), Some(Ok(_))), "frame {i} was queued");
    }
    let e = c.next().expect("the overflow").err().expect("an error, not another frame");
    assert_eq!(e.status(), Some(503), "{e}");
    assert!(e.to_string().contains("change buffer full"), "{e}");
    assert!(c.next().is_none(), "the stream is over");
}

#[cfg(feature = "async")]
#[tokio::test]
async fn an_async_change_stream_queue_is_bounded_and_overflow_is_an_error() {
    use futures_core::Stream;
    use oliviadb::native::AsyncNative;
    use std::future::poll_fn;
    use std::pin::Pin;
    let (addr, rx) = server();
    let n = AsyncNative::connect_tcp(&addr, "token", "k").await.unwrap();
    let mut c = n.changes_buffered(&["Note/**"], "now", CAP).await.unwrap();
    let seen = tokio::task::spawn_blocking(move || rx.recv_timeout(LIMIT)).await.unwrap().expect("the client cancels the stream when its queue is full");
    assert_eq!(seen, CANCEL);
    for i in 0..CAP {
        let item = poll_fn(|cx| Pin::new(&mut c).poll_next(cx)).await;
        assert!(matches!(item, Some(Ok(_))), "frame {i} was queued");
    }
    let e = poll_fn(|cx| Pin::new(&mut c).poll_next(cx)).await.expect("the overflow").err().expect("an error, not another frame");
    assert_eq!(e.status(), Some(503), "{e}");
    assert!(e.to_string().contains("change buffer full"), "{e}");
    assert!(poll_fn(|cx| Pin::new(&mut c).poll_next(cx)).await.is_none(), "the stream is over");
}
