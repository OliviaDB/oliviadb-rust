// SPDX-License-Identifier: Apache-2.0
//! The change stream of the typed layer (spec `sdk-dsl.md` 8, OliviaDB/oliviadb#333, #354):
//! credit granted as records are taken, and the named error of a position that expired. In-process
//! peers that answer as the spec says.

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::dsl::{AnyModel, CanWatch, Conn, Db, Path, Raw};
use oliviadb::native::Native;
use oliviadb::{Error, Transport};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

const REQUEST: u8 = 0x10;
const CHANGE: u8 = 0x15;
const CREDIT: u8 = 0x23;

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

fn lp(s: &str) -> Vec<u8> {
    let mut v = vec![s.len() as u8];
    v.extend_from_slice(s.as_bytes());
    v
}

/// A server that lists `watch.start-ack` (it does credit), sends eight CHANGE frames for the first
/// request and reports the request body and each frame that follows.
fn server() -> (String, Receiver<(u8, Vec<u8>)>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        for _ in 0..2 {
            read_frame(&mut s).expect("HELLO and AUTH");
        }
        let mut ready = vec![0, 1];
        ready.extend(lp("test"));
        ready.extend_from_slice(&(1u32 << 20).to_be_bytes());
        ready.push(1);
        ready.extend(lp("features"));
        ready.extend(lp("limits,watch.start-ack"));
        s.write_all(&frame(0x02, 1, &ready)).unwrap();
        s.write_all(&frame(0x04, 1, &[1, b't', 1, b'p'])).unwrap();
        let (op, stream, body) = read_frame(&mut s).expect("the request");
        assert_eq!(op, REQUEST);
        let _ = tx.send((op, body));
        for _ in 0..8 {
            s.write_all(&frame(CHANGE, stream, b"\x00")).unwrap();
        }
        while let Some((op, _, b)) = read_frame(&mut s) {
            let _ = tx.send((op, b));
        }
    });
    (addr, rx)
}

#[test]
fn credit_is_the_buffer_and_is_granted_back_as_records_are_taken() {
    let (addr, rx) = server();
    let n = Native::connect_tcp(&addr, "token", "k").unwrap();
    let mut c = n.changes_buffered(&["Note/*"], "now", 4).unwrap();
    let (_, request) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    // The parameter map holds `credit` = "4" (strings are length-prefixed).
    let want = [lp("credit"), lp("4")].concat();
    assert!(request.windows(want.len()).any(|w| w == want), "{request:?}");
    // Nothing is granted before a record is taken; after two of four, two more.
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err(), "credit granted before anything was taken");
    assert!(matches!(c.next(), Some(Ok(_))));
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err(), "one record is less than half of the buffer");
    assert!(matches!(c.next(), Some(Ok(_))));
    assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), (CREDIT, vec![2]));
}

struct Notes;
struct Note;
impl AnyModel for Note {
    fn from_any(_: &Raw) -> oliviadb::Result<Self> {
        Ok(Note)
    }
}
impl CanWatch for Notes {
    type Change = Note;
    fn watch_path(&self) -> Path {
        Path::root("Note")
    }
}

/// `GET /v1/changes` answers 410 `gone` (spec `native-protocol.md` 4, "A position that is too old").
struct Gone(&'static str);
impl Transport for Gone {
    fn send(&self, _: &str, _: &str, _: Option<&str>) -> oliviadb::Result<(u16, String)> {
        Ok((410, self.0.into()))
    }
    fn owned(&self) -> Option<Box<dyn Transport + Send + Sync>> {
        Some(Box::new(Gone(self.0)))
    }
}

fn expired(body: &'static str) -> Error {
    let db = Db::new(Conn::Http(Box::new(Gone(body))));
    db.watch(Notes).from("agg_1").stream().err().expect("refused")
}

#[test]
fn an_expired_position_is_named_with_the_position() {
    let e = expired(
        r#"{"type":"https://olivia-db.com/problems/gone","title":"gone","status":410,"reason":"position-expired","position":"agg_1","oldest_position":"agg_9"}"#,
    );
    let p = e.position_expired().expect("position-expired");
    // The type the method returns can be named outside the crate.
    let p: oliviadb::PositionExpired<'_> = p;
    assert_eq!((p.position, p.oldest_position), (Some("agg_1"), Some("agg_9")));
    // A server older than 0.7 says only `gone`: the error is named all the same.
    let e = expired(r#"{"type":"https://olivia-db.com/problems/gone","title":"gone","status":410}"#);
    let p = e.position_expired().expect("position-expired");
    assert_eq!((p.position, p.oldest_position), (Some("agg_1"), None));
}
