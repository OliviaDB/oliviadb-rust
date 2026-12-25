// SPDX-License-Identifier: Apache-2.0
//! `Native::connect_tls` against an in-process TLS server (no OliviaDB server needed): the
//! client offers ALPN `oliviadb/1` and refuses a server that selects none (spec
//! `native-protocol.md` section 1, RFC 7301). The contract tests over TLS against a real server
//! are in tests/native.rs.

// rustls 0.23.48 deprecates the ring provider constructor (no post-quantum key exchange); the
// ring provider is chosen on purpose, so the warning is allowed in this file.
#![allow(deprecated)]
#![cfg(feature = "tls")]

use oliviadb::native::{Native, TlsOptions};
use std::io::Read;
use std::net::TcpListener;
use std::sync::Arc;

/// A server for one connection with a fresh certificate for localhost and the given ALPN list;
/// returns its address and the certificate's PEM file.
fn server(alpn: Vec<Vec<u8>>, tag: &str) -> (String, std::path::PathBuf, std::thread::JoinHandle<Option<Vec<u8>>>) {
    let ck = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let pem = std::env::temp_dir().join(format!("oliviadb-native-tls-{tag}-{}.pem", std::process::id()));
    std::fs::write(&pem, ck.cert.pem()).unwrap();
    let cert = ck.cert.der().clone();
    let key = rustls_pki_types::PrivateKeyDer::Pkcs8(ck.signing_key.serialize_der().into());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    cfg.alpn_protocols = alpn;
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("localhost:{}", l.local_addr().unwrap().port());
    let h = std::thread::spawn(move || {
        let (mut sock, _) = l.accept().unwrap();
        let mut conn = rustls::ServerConnection::new(Arc::new(cfg)).unwrap();
        while conn.is_handshaking() {
            if conn.complete_io(&mut sock).is_err() {
                return None;
            }
        }
        // The first bytes the client sends after the handshake (its HELLO), then close.
        let mut buf = [0u8; 64];
        let mut s = rustls::Stream::new(&mut conn, &mut sock);
        let n = s.read(&mut buf).unwrap_or(0);
        Some(buf[..n].to_vec())
    });
    (addr, pem, h)
}

#[test]
fn alpn_oliviadb_1_is_offered_and_a_server_without_it_is_refused() {
    // A server that selects no protocol: the client refuses after the handshake, sends nothing.
    let (addr, pem, h) = server(vec![], "none");
    let tls = TlsOptions { ca_file: Some(pem.clone()), server_name: None };
    let e = Native::connect_tls(&addr, &tls, "token", "k").expect_err("no ALPN must be refused");
    assert!(e.to_string().contains("ALPN"), "{e}");
    let _ = h.join();
    let _ = std::fs::remove_file(pem);

    // A server that accepts oliviadb/1 only: the handshake succeeds (so the client offered
    // it) and the client's first frame arrives over TLS; the server then closes.
    let (addr, pem, h) = server(vec![b"oliviadb/1".to_vec()], "alpn");
    let tls = TlsOptions { ca_file: Some(pem.clone()), server_name: None };
    let e = Native::connect_tls(&addr, &tls, "token", "k").expect_err("the server closes after HELLO");
    assert!(!e.to_string().contains("TLS handshake") && !e.to_string().contains("ALPN"), "{e}");
    let first = h.join().unwrap().expect("handshake with ALPN oliviadb/1");
    assert!(!first.is_empty(), "the client's HELLO frame over TLS");
    let _ = std::fs::remove_file(pem);
}
