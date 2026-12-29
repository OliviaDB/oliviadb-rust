// SPDX-License-Identifier: Apache-2.0
//! A small server that fails on purpose, one way per instance: the faults of the spec's
//! `transport-errors.md`, over HTTP and the native protocol.

// rustls 0.23.48 deprecates the ring provider constructor (no post-quantum key exchange); the
// ring provider is chosen on purpose, so the warning is allowed in this file.
#![allow(deprecated)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub const DETAIL: &str = "fault server says no";

/// A throwaway self-signed certificate: its PEM and the server configuration for it.
#[derive(Clone)]
pub struct Cert {
    pub pem: String,
    der: rustls_pki_types::CertificateDer<'static>,
    key: Vec<u8>,
}

pub fn certificate(name: &str) -> Cert {
    let ck = rcgen::generate_simple_self_signed(vec![name.into()]).unwrap();
    Cert { pem: ck.cert.pem(), der: ck.cert.der().clone(), key: ck.signing_key.serialize_der() }
}

fn config(c: &Cert, native: bool) -> Arc<rustls::ServerConfig> {
    let key = rustls_pki_types::PrivateKeyDer::Pkcs8(c.key.clone().into());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![c.der.clone()], key)
        .unwrap();
    cfg.alpn_protocols = vec![if native { b"oliviadb/1".to_vec() } else { b"http/1.1".to_vec() }];
    Arc::new(cfg)
}

pub fn closed_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// `fault` is a row id of the fixture, `ok`, or `stream-error-retryable|final`.
pub struct FaultServer {
    pub port: u16,
    connections: Arc<AtomicUsize>,
    requests: Arc<AtomicUsize>,
}

impl FaultServer {
    pub fn start(fault: &str, native: bool, cert: Option<&Cert>, port: u16) -> FaultServer {
        let l = TcpListener::bind(("127.0.0.1", port)).unwrap();
        let port = l.local_addr().unwrap().port();
        let (connections, requests) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let tls = cert.map(|c| config(c, native));
        let fault = fault.to_string();
        let (c2, r2) = (connections.clone(), requests.clone());
        std::thread::spawn(move || {
            for sock in l.incoming().flatten() {
                c2.fetch_add(1, Ordering::SeqCst);
                let (fault, tls, requests) = (fault.clone(), tls.clone(), r2.clone());
                std::thread::spawn(move || serve(&fault, native, tls, sock, &requests));
            }
        });
        FaultServer { port, connections, requests }
    }

    pub fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    pub fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }
}

/// Reads until the peer closes, so that what was written is not lost to a reset.
fn drain(s: &mut TcpStream) {
    let _ = s.shutdown(Shutdown::Write);
    let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
    let mut b = [0u8; 4096];
    while matches!(s.read(&mut b), Ok(n) if n > 0) {}
}

fn serve(fault: &str, native: bool, tls: Option<Arc<rustls::ServerConfig>>, mut sock: TcpStream, requests: &AtomicUsize) {
    let mut first = [0u8; 4096];
    match fault {
        "setup-timeout" => std::thread::sleep(Duration::from_secs(4)),
        // Data left unread in the socket makes the close a reset.
        "closed-in-setup" => {
            let _ = sock.read(&mut first[..1]);
        }
        "tls-to-plain" => {
            let _ = sock.read(&mut first);
            let _ = sock.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            drain(&mut sock);
        }
        "plain-to-tls" => {
            let _ = sock.read(&mut first);
            let _ = sock.write_all(&[0x15, 0x03, 0x03, 0x00, 0x02, 0x02, 0x32]);
            drain(&mut sock);
        }
        _ => match tls {
            Some(cfg) => {
                let Ok(conn) = rustls::ServerConnection::new(cfg) else { return };
                let mut s = rustls::StreamOwned::new(conn, sock);
                while s.conn.is_handshaking() {
                    if s.conn.complete_io(&mut s.sock).is_err() {
                        return;
                    }
                }
                talk(fault, native, s, requests);
            }
            None => talk(fault, native, sock, requests),
        },
    }
}

fn talk<S: Read + Write>(fault: &str, native: bool, s: S, requests: &AtomicUsize) {
    if native {
        talk_native(fault, s, requests);
    } else {
        talk_http(fault, s, requests);
    }
}

fn problem(status: u16, retryable: bool, kind: &str) -> String {
    format!(r#"{{"type":"https://olivia-db.com/problems/{kind}","status":{status},"detail":"{DETAIL}","retryable":{retryable}}}"#)
}

/// status, retryable, problem kind, Retry-After
fn answer(fault: &str) -> (u16, bool, &'static str, Option<&'static str>) {
    match fault {
        "refused-credential" => (401, false, "unauthorized", None),
        "503-retry-after" => (503, true, "unavailable", Some("1")),
        "503-bare" | "lost-then-503" | "504-then-503" => (503, true, "unavailable", None),
        // "lost-then-503-final": the first copy of a request gets no answer, the next one this
        "503-final" | "lost-then-503-final" => (503, false, "unavailable", None),
        _ => (404, false, "not-found", None),
    }
}

fn talk_http<S: Read + Write>(fault: &str, s: S, requests: &AtomicUsize) {
    let mut s = BufReader::new(s);
    loop {
        let mut head = String::new();
        let mut length = 0;
        loop {
            let mut line = String::new();
            if s.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            if line == "\r\n" {
                break;
            }
            if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = v.trim().parse().unwrap_or(0);
            }
            head.push_str(&line);
        }
        let mut body = vec![0; length];
        if s.read_exact(&mut body).is_err() {
            return;
        }
        let respond = |w: &mut S, status: u16, body: &str, extra: &str| {
            let text = format!("HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra}\r\n{body}", body.len());
            let _ = w.write_all(text.as_bytes()).and_then(|()| w.flush());
        };
        let path = head.split(' ').nth(1).unwrap_or_default().to_string();
        if path == "/v1/capabilities" {
            respond(s.get_mut(), 200, r#"{"features":[]}"#, "");
            continue;
        }
        let seq = requests.fetch_add(1, Ordering::SeqCst);
        if seq == 0 && (fault == "lost-then-503-final" || fault == "lost-then-503") {
            return;
        }
        if seq == 0 && fault == "504-then-503" {
            let p = r#"{"type":"https://olivia-db.com/problems/outcome-unknown","status":504,"detail":"committed on this node, not confirmed by the standby","retryable":true}"#;
            respond(s.get_mut(), 504, p, "Retry-After-Ms: 10\r\n");
            continue;
        }
        if fault == "504-then-503" || fault == "lost-then-503" {
            let p = r#"{"type":"https://olivia-db.com/problems/unavailable","status":503,"detail":"standby behind: durable writes blocked","retryable":true}"#;
            respond(s.get_mut(), 503, p, "Retry-After-Ms: 10\r\n");
            continue;
        }
        match fault {
            "reset-after-send" => return,
            "timeout-after-send" => return std::thread::sleep(Duration::from_secs(4)),
            "stream-error-retryable" | "stream-error-final" => {
                let p = if fault.ends_with("retryable") { problem(503, true, "shutting-down") } else { problem(401, false, "unauthorized") };
                let text = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: started\ndata: {{\"position\":\"1\"}}\n\nevent: error\ndata: {p}\n\n");
                let w = s.get_mut();
                let _ = w.write_all(text.as_bytes()).and_then(|()| w.flush());
                return;
            }
            _ => {
                let (status, retryable, kind, after) = answer(fault);
                let extra = after.map(|a| format!("Retry-After: {a}\r\n")).unwrap_or_default();
                respond(s.get_mut(), status, &problem(status, retryable, kind), &extra);
            }
        }
    }
}

fn frame(op: u8, stream: u32, body: &[u8]) -> Vec<u8> {
    let mut f = ((6 + body.len()) as u32).to_be_bytes().to_vec();
    f.extend_from_slice(&[op, 0]);
    f.extend_from_slice(&stream.to_be_bytes());
    f.extend_from_slice(body);
    f
}

fn error_frame_raw(stream: u32, status: u16, p: &str) -> Vec<u8> {
    let mut body = status.to_be_bytes().to_vec();
    if p.len() >= 128 {
        body.extend_from_slice(&[(p.len() & 0x7f) as u8 | 0x80, (p.len() >> 7) as u8]);
    } else {
        body.push(p.len() as u8);
    }
    body.extend_from_slice(p.as_bytes());
    frame(0x14, stream, &body)
}

fn error_frame(stream: u32, status: u16, retryable: bool, kind: &str) -> Vec<u8> {
    error_frame_raw(stream, status, &problem(status, retryable, kind))
}

fn read_frame(s: &mut impl Read) -> Option<(u8, u32)> {
    let mut n = [0u8; 4];
    s.read_exact(&mut n).ok()?;
    let n = u32::from_be_bytes(n) as usize;
    if !(6..1 << 20).contains(&n) {
        return None;
    }
    let mut f = vec![0; n];
    s.read_exact(&mut f).ok()?;
    Some((f[0], u32::from_be_bytes(f[2..6].try_into().ok()?)))
}

fn talk_native<S: Read + Write>(fault: &str, mut s: S, requests: &AtomicUsize) {
    let send = |s: &mut S, b: Vec<u8>| s.write_all(&b).and_then(|()| s.flush()).is_ok();
    if read_frame(&mut s).is_none() || read_frame(&mut s).is_none() {
        return;
    }
    if fault == "refused-credential" {
        send(&mut s, error_frame(1, 401, false, "unauthorized"));
        return;
    }
    let mut ready = vec![0, 1, 5];
    ready.extend_from_slice(b"fault");
    ready.extend_from_slice(&(1u32 << 20).to_be_bytes());
    ready.push(0);
    if !send(&mut s, frame(0x02, 1, &ready)) || !send(&mut s, frame(0x04, 1, &[1, b't', 1, b'p'])) {
        return;
    }
    while let Some((op, stream)) = read_frame(&mut s) {
        if op != 0x10 {
            continue;
        }
        let seq = requests.fetch_add(1, Ordering::SeqCst);
        if seq == 0 && (fault == "lost-then-503-final" || fault == "lost-then-503") {
            return;
        }
        if seq == 0 && fault == "504-then-503" {
            let p = r#"{"type":"https://olivia-db.com/problems/outcome-unknown","status":504,"detail":"committed on this node, not confirmed by the standby","retryable":true}"#;
            send(&mut s, error_frame_raw(stream, 504, p));
            continue;
        }
        if fault == "504-then-503" || fault == "lost-then-503" {
            let p = r#"{"type":"https://olivia-db.com/problems/unavailable","status":503,"detail":"standby behind: durable writes blocked","retryable":true}"#;
            send(&mut s, error_frame_raw(stream, 503, p));
            continue;
        }
        match fault {
            "reset-after-send" => return,
            "timeout-after-send" => return std::thread::sleep(Duration::from_secs(4)),
            _ => {
                let (status, retryable, kind, _) = answer(fault);
                send(&mut s, error_frame(stream, status, retryable, kind));
            }
        }
    }
}
