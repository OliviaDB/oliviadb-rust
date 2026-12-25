// SPDX-License-Identifier: Apache-2.0
//! A certificate the client does not trust is a connect error that is not retryable
//! (OliviaDB/oliviadb#944).

// rustls 0.23.48 deprecates the ring provider constructor (no post-quantum key exchange); the
// ring provider is chosen on purpose, so the warning is allowed in this file.
#![allow(deprecated)]
#![cfg(feature = "tls")]

use oliviadb::native::{Native, TlsOptions};
use std::net::TcpListener;
use std::process::Command;
use std::sync::Arc;

#[test]
fn an_untrusted_certificate_is_not_retryable() {
    let dir = std::env::temp_dir().join(format!("oliviadb-untrusted-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["server", "other"] {
        let made = Command::new("openssl")
            .args(["req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-days", "2"])
            .args(["-subj", "/CN=localhost", "-addext", "subjectAltName=IP:127.0.0.1", "-addext", "basicConstraints=critical,CA:FALSE"])
            .arg("-keyout")
            .arg(dir.join(format!("{name}.key")))
            .arg("-out")
            .arg(dir.join(format!("{name}.pem")))
            .output()
            .expect("openssl");
        assert!(made.status.success());
    }
    use rustls_pki_types::pem::PemObject;
    let cert = rustls_pki_types::CertificateDer::from_pem_file(dir.join("server.pem")).unwrap();
    let key = rustls_pki_types::PrivateKeyDer::from_pem_file(dir.join("server.key")).unwrap();
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut tls = rustls::ServerConnection::new(Arc::new(config.clone())).unwrap();
            while tls.is_handshaking() && tls.complete_io(&mut stream).is_ok() {}
        }
    });
    let options = TlsOptions { ca_file: Some(dir.join("other.pem")), ..Default::default() };
    let Err(e) = Native::connect_tls(&addr, &options, "token", "k") else { panic!("an untrusted certificate") };
    assert!(!e.retryable(), "{e}");
    let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().to_string();
    let Err(e) = Native::connect_tls(&closed, &options, "token", "k") else { panic!("a closed port") };
    assert!(e.retryable(), "{e}");
    std::fs::remove_dir_all(&dir).unwrap();
}
