// SPDX-License-Identifier: Apache-2.0
//! The table of the spec's `transport-errors.md` (`conformance/transport-errors.json`), every row
//! over every transport against `fault_server` (OliviaDB/oliviadb#1009, #1014, #1015).
#![cfg(all(feature = "http", feature = "tls", feature = "async-tls"))]

mod fault_server;

use fault_server::{certificate, closed_port, Cert, FaultServer, DETAIL};
use oliviadb::native::{AsyncNative, Native, Retry, TlsOptions};
use oliviadb::typed::Transport;
use oliviadb::{Client, Error, ErrorKind, Since};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const RETRY_FOR: Duration = Duration::from_millis(1200);
const TIMEOUT: Duration = Duration::from_millis(500);
const TLS_HTTP: [&str; 6] = ["closed-in-setup", "setup-timeout", "untrusted-cert", "wrong-name", "missing-ca-file", "tls-to-plain"];
const TLS_NATIVE: [&str; 4] = ["untrusted-cert", "wrong-name", "missing-ca-file", "tls-to-plain"];
const AT_REQUEST: [&str; 6] = ["reset-after-send", "timeout-after-send", "refused-credential", "503-retry-after", "503-bare", "503-final"];
const MISSING: &str = "/nonexistent/oliviadb-ca.pem";

fn certs() -> &'static [Cert; 3] {
    static C: OnceLock<[Cert; 3]> = OnceLock::new();
    C.get_or_init(|| [certificate("localhost"), certificate("localhost"), certificate("other.example")])
}

/// The PEM of a certificate in a file of this run.
fn pem_file(c: &Cert, tag: &str) -> PathBuf {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let p = std::env::temp_dir().join(format!("oliviadb-fault-{tag}-{}-{n}.pem", std::process::id()));
    std::fs::write(&p, &c.pem).unwrap();
    p
}

struct Setup {
    host: String,
    port: u16,
    tls: bool,
    ca: Option<PathBuf>,
    nodes: Vec<(String, u16)>,
    bad: Option<FaultServer>,
    good: Option<FaultServer>,
}

impl Drop for Setup {
    fn drop(&mut self) {
        if let Some(p) = self.ca.as_ref().filter(|p| p.to_str() != Some(MISSING)) {
            let _ = std::fs::remove_file(p);
        }
    }
}

fn setup(fault: &str, transport: &str, pair: bool) -> Setup {
    let native = transport.starts_with("native");
    let tls = if native { TLS_NATIVE.contains(&fault) } else { TLS_HTTP.contains(&fault) };
    let [server, other, name] = certs();
    let presented = if fault == "wrong-name" { name } else { server };
    let ca = tls.then(|| match fault {
        "missing-ca-file" => PathBuf::from(MISSING),
        "untrusted-cert" => pem_file(other, "other"),
        _ => pem_file(presented, "server"),
    });
    let server_cert = (tls || fault == "plain-to-tls").then_some(presented);
    let mut host = if tls { "localhost" } else { "127.0.0.1" }.to_string();
    let mut bad = None;
    let port = match fault {
        "unknown-host" => {
            host = "nonexistent.invalid".into();
            1
        }
        "refused" => closed_port(),
        _ => {
            let s = FaultServer::start(fault, native, server_cert, 0);
            let p = s.port;
            bad = Some(s);
            p
        }
    };
    let mut nodes = vec![(host.clone(), port)];
    let good = pair.then(|| {
        let s = FaultServer::start("ok", native, server_cert.filter(|_| tls), 0);
        nodes.push((host.clone(), s.port));
        s
    });
    Setup { host, port, tls, ca, nodes, bad, good }
}

fn http_client(s: &Setup) -> Result<Client, Error> {
    let scheme = if s.tls { "https" } else { "http" };
    let mut b = Client::builder(s.nodes.iter().map(|(h, p)| format!("{scheme}://{h}:{p}")))
        .api_key("k")
        .retry_for(RETRY_FOR)
        .retries(1)
        .timeout(TIMEOUT)
        .connect_timeout(TIMEOUT);
    if let Some(ca) = &s.ca {
        b = b.ca_file(ca)?;
    }
    b.build()
}

/// One request of the kind; what it failed with.
fn call(s: &Setup, transport: &str, request: &str) -> Option<Error> {
    let body = r#"{"fields":{"a":1}}"#;
    let retry = Retry { retry_for: RETRY_FOR, retries: 1 };
    let keyed = json!({"ops": [], "idempotency_key": "k1"});
    let plain = json!({"fields": {"a": 1}});
    let addrs: Vec<String> = s.nodes.iter().map(|(h, p)| format!("{h}:{p}")).collect();
    let addrs: Vec<&str> = addrs.iter().map(String::as_str).collect();
    let tls = TlsOptions { ca_file: s.ca.clone(), server_name: None };
    let out: Result<(), Error> = match transport {
        "http" => http_client(s).and_then(|c| match request {
            "read" => c.send("GET", "/v1/aggregates/Note/n1", None).and_then(status),
            "keyed-write" => c.send_keyed("POST", "/v1/aggregates/Note/n1", Some(body), "k1").and_then(status),
            _ => c.send("POST", "/v1/aggregates/Note/n1", Some(body)).and_then(status),
        }),
        "stream" => http_client(s).and_then(|c| c.change_stream_started(&["Note/*"], &Since::Now).map(drop)),
        "native" => {
            let n = if s.tls {
                Native::reconnecting_tls_with(&addrs, &tls, "token", "k", TIMEOUT, retry)
            } else {
                Native::reconnecting_tcp_with(&addrs, "token", "k", TIMEOUT, retry)
            };
            n.and_then(|n| {
                n.set_timeout(Some(TIMEOUT));
                match request {
                    "read" => n.get("Note/n1", &[]).map(drop),
                    "keyed-write" => n.txn(&keyed).map(drop),
                    _ => n.write("POST", "Note/n1", &plain).map(drop),
                }
            })
        }
        _ => {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async {
                let n = if s.tls {
                    let all: Vec<String> = addrs.iter().map(|a| a.to_string()).collect();
                    let next = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
                    AsyncNative::reconnecting_with(retry, move || {
                        let (all, tls, next) = (all.clone(), tls.clone(), next.clone());
                        async move {
                            let mut last = None;
                            for k in 0..all.len() {
                                let i = (next.load(std::sync::atomic::Ordering::SeqCst) + k) % all.len();
                                match AsyncNative::connect_tls_timeout(&all[i], &tls, "token", "k", TIMEOUT).await {
                                    Ok(n) => return Ok(n),
                                    Err(e) => last = Some(e),
                                }
                            }
                            Err(last.expect("an address"))
                        }
                    })
                    .await?
                } else {
                    AsyncNative::reconnecting_tcp_with(&addrs, "token", "k", TIMEOUT, retry).await?
                };
                n.set_timeout(Some(TIMEOUT));
                match request {
                    "read" => n.get("Note/n1", &[]).await.map(drop),
                    "keyed-write" => n.txn(&keyed).await.map(drop),
                    _ => n.write("POST", "Note/n1", &plain).await.map(drop),
                }
            })
        }
    };
    out.err()
}

fn status((status, body): (u16, String)) -> Result<(), Error> {
    if status < 400 {
        return Ok(());
    }
    let v: Value = serde_json::from_str(&body).unwrap_or_default();
    Err(Error::Api(oliviadb::Problem {
        status,
        kind: v["type"].as_str().unwrap_or_default().into(),
        detail: v["detail"].as_str().unwrap_or_default().into(),
        retryable: v["retryable"].as_bool().unwrap_or(false),
        ..Default::default()
    }))
}

fn cell(row: &Value, transport: &str, request: &str, pair: bool) -> Result<(), String> {
    let fault = row["id"].as_str().unwrap();
    let untold = &row["if_it_cannot_tell"][request];
    let cannot_tell = transport == "http" && untold.is_object();
    let want = if cannot_tell {
        untold
    } else if row["by_request"].is_object() {
        &row["by_request"][request]
    } else {
        row
    };
    let retried = want["retried"].as_bool().unwrap();
    let s = setup(fault, transport, pair);
    let t = Instant::now();
    let e = call(&s, transport, request);
    let elapsed = t.elapsed();
    let said = e.as_ref().map(|e| format!("{e}")).unwrap_or_default();
    let check = |ok: bool, what: &str| if ok { Ok(()) } else { Err(format!("{what} ({elapsed:?}): {said}")) };
    check(elapsed < Duration::from_secs(8), "too long")?;
    if pair {
        let good = s.good.as_ref().unwrap();
        if retried {
            return check(good.requests() > 0, "the second address was not asked");
        }
        if (AT_REQUEST.contains(&fault) && fault != "refused-credential") || request == "plain-write" {
            return check(good.requests() == 0, "the second address was asked");
        }
        check(elapsed < RETRY_FOR + TIMEOUT, "not at once")?;
        if !retried && TLS_NATIVE.contains(&fault) {
            // Spec 2.1: each address once at most, no second round, and the failure stays final.
            let tried = s.bad.as_ref().map_or(0, |b| b.connections()).max(good.connections());
            check(tried <= 1, "a second round")?;
            if fault == "untrusted-cert" || fault == "wrong-name" {
                check(e.as_ref().is_some_and(|e| !e.retryable()), "retryable")?;
                check(said.contains("certificate"), "not the certificate's error")?;
            }
        }
        return Ok(());
    }
    let Some(e) = &e else { return Err("no error".into()) };
    match &s.bad {
        Some(bad) => {
            let tried = if AT_REQUEST.contains(&fault) { bad.requests() } else { bad.connections() };
            // A write without a handle asks the node's capabilities first: a connection of its own.
            let once = if cannot_tell { 2 } else { 1 };
            check(if retried { tried > 1 } else { tried <= once }, if retried { "not retried" } else { "retried" })?;
        }
        None if retried => check(elapsed > RETRY_FOR.mul_f64(0.6), "not retried")?,
        None => {}
    }
    if !retried {
        check(elapsed < RETRY_FOR + TIMEOUT, "not at once")?;
    }
    let kind = want["error"].as_str().unwrap();
    let ok = match kind {
        "unavailable" => e.kind() == ErrorKind::Unavailable && !e.outcome_unknown(),
        "outcome-unknown" => e.outcome_unknown(),
        "authentication" => e.status() == Some(401),
        "configuration" => matches!(e, Error::Config(_)),
        _ => false,
    };
    check(ok, &format!("not {kind}: {e:?}"))?;
    if kind != "configuration" {
        check(e.retryable() == want["retryable"].as_bool().unwrap(), "retryable")?;
    }
    let text = said.to_lowercase();
    for piece in row["text"].as_array().unwrap() {
        let piece = piece.as_str().unwrap();
        // This HTTP library does not say whether a connection ended during its TLS handshake.
        if piece == "handshake" && row["http_may_not_tell"] == true && !transport.starts_with("native") {
            continue;
        }
        let wanted = piece
            .replace("{host}", &s.host)
            .replace("{port}", &s.port.to_string())
            .replace("{path}", MISSING)
            .replace("{detail}", DETAIL)
            .replace("{ca_option}", "ca_file");
        check(text.contains(&wanted.to_lowercase()), &format!("`{wanted}` not in the text"))?;
        if piece == "{host}:{port}" {
            check(said.matches(&wanted).count() == 1, "the address is there once")?;
        }
    }
    check(!said.trim_end().ends_with(':'), "the text ends in a colon")
}

/// An address that refuses for a moment (a restart, a failover behind one address).
fn come_back(transport: &str) -> Result<(), String> {
    let port = closed_port();
    let native = transport.starts_with("native");
    let server = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        FaultServer::start("ok", native, None, port)
    });
    let s = Setup { host: "127.0.0.1".into(), port, tls: false, ca: None, nodes: vec![("127.0.0.1".into(), port)], bad: None, good: None };
    let e = call(&s, transport, "read");
    let good = server.join().unwrap();
    if good.requests() > 0 {
        Ok(())
    } else {
        Err(format!("not ridden out: {e:?}"))
    }
}

fn stream_end(retryable: bool) -> Result<(), String> {
    let s = FaultServer::start(if retryable { "stream-error-retryable" } else { "stream-error-final" }, false, None, 0);
    let c = Client::builder([format!("http://127.0.0.1:{}", s.port)]).api_key("k").retry_for(RETRY_FOR).build().map_err(|e| e.to_string())?;
    let mut events = c.change_stream(&["Note/*"], &Since::Now);
    if retryable {
        // Resumes by itself: the stream is opened again, until it gives up without an event.
        let first = events.next();
        return if s.requests() > 1 { Ok(()) } else { Err(format!("not opened again: {first:?}")) };
    }
    match events.next() {
        Some(Err(e)) if !e.retryable() => {}
        other => return Err(format!("{other:?}")),
    }
    let after = events.next();
    if after.is_none() && s.requests() == 1 {
        Ok(())
    } else {
        Err(format!("went on: {after:?}, {} requests", s.requests()))
    }
}

/// OliviaDB/oliviadb#659: a refusal of the second copy says nothing about the first.
#[test]
fn a_keyed_write_whose_resend_is_refused_stays_unknown() {
    let transports = if cfg!(feature = "async") { &["http", "native", "native-async"][..] } else { &["http", "native"][..] };
    for transport in transports {
        let s = setup("lost-then-503-final", transport, false);
        let e = call(&s, transport, "keyed-write").expect("an error");
        assert!(e.outcome_unknown(), "{transport}: {e:?}");
        assert_eq!(s.bad.as_ref().expect("server").requests(), 2, "{transport}");
    }
}

/// OliviaDB/oliviadb#1230: once a copy of a write got 504 `outcome-unknown` (case a) or no answer
/// (case b), retries that give up on 503 end as outcome unknown with the last refusal in its text
/// (including `remember`, keyed transactions, and async clients).
#[test]
fn outcome_unknown_then_503_stays_unknown_with_last_refusal() {
    let refused = "standby behind: durable writes blocked";
    let keyed_txn = serde_json::json!({"ops": [], "idempotency_key": "k1"});
    for fault in ["504-then-503", "lost-then-503"] {
        // HTTP remember with step_id
        {
            let srv = FaultServer::start(fault, false, None, 0);
            let c = Client::builder([format!("http://127.0.0.1:{}", srv.port)])
                .api_key("k")
                .retries(1)
                .retry_for(Duration::from_millis(100))
                .timeout(TIMEOUT)
                .build()
                .unwrap();
            let e = c.remember(&oliviadb::memory::Remember { thread: "t".into(), text: "x".into(), step_id: "s1".into(), ..Default::default() }).unwrap_err();
            assert!(e.outcome_unknown(), "remember {fault}: {e:?}");
            assert!(e.to_string().contains(refused), "remember {fault} missing last refusal: {e}");
            assert!(srv.requests() >= 2, "remember {fault} not retried: {}", srv.requests());
        }
        // HTTP keyed write (send_keyed)
        {
            let srv = FaultServer::start(fault, false, None, 0);
            let c = Client::builder([format!("http://127.0.0.1:{}", srv.port)])
                .api_key("k")
                .retries(1)
                .retry_for(Duration::from_millis(100))
                .timeout(TIMEOUT)
                .build()
                .unwrap();
            let e = c.send_keyed("POST", "/v1/aggregates/Note/n1", Some(r#"{"fields":{"a":1}}"#), "k1").unwrap_err();
            assert!(e.outcome_unknown(), "http keyed {fault}: {e:?}");
            assert!(e.to_string().contains(refused), "http keyed {fault} missing last refusal: {e}");
            assert!(srv.requests() >= 2, "http keyed {fault} not retried: {}", srv.requests());
        }
        // Native sync keyed txn
        {
            let srv = FaultServer::start(fault, true, None, 0);
            let retry = Retry { retries: 1, retry_for: Duration::from_millis(100) };
            let addr = format!("127.0.0.1:{}", srv.port);
            let n = Native::reconnecting_tcp_with(&[addr.as_str()], "token", "k", TIMEOUT, retry).unwrap();
            let e = n.txn(&keyed_txn).unwrap_err();
            assert!(e.outcome_unknown(), "native {fault}: {e:?}");
            assert!(e.to_string().contains(refused), "native {fault} missing last refusal: {e}");
            assert!(srv.requests() >= 2, "native {fault} not retried: {}", srv.requests());
        }
        // Native async keyed txn
        #[cfg(feature = "async")]
        {
            let srv = FaultServer::start(fault, true, None, 0);
            let retry = Retry { retries: 1, retry_for: Duration::from_millis(100) };
            let addr = format!("127.0.0.1:{}", srv.port);
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let e = rt.block_on(async {
                let n = AsyncNative::reconnecting_tcp_with(&[addr.as_str()], "token", "k", TIMEOUT, retry).await.unwrap();
                n.txn(&keyed_txn).await.unwrap_err()
            });
            assert!(e.outcome_unknown(), "native-async {fault}: {e:?}");
            assert!(e.to_string().contains(refused), "native-async {fault} missing last refusal: {e}");
            assert!(srv.requests() >= 2, "native-async {fault} not retried: {}", srv.requests());
        }
    }
}

#[test]
fn the_table() {
    let table: Value = serde_json::from_str(include_str!("conformance/transport-errors.json")).unwrap();
    let mut failed = vec![];
    let mut cells = 0;
    let mut record = |name: String, r: Result<(), String>| {
        cells += 1;
        if let Err(e) = r {
            failed.push(format!("{name}: {e}"));
        }
    };
    for row in table["rows"].as_array().unwrap() {
        let id = row["id"].as_str().unwrap();
        for transport in row["transports"].as_array().unwrap().iter().map(|t| t.as_str().unwrap()) {
            let requests: Vec<String> = match row["by_request"].as_object() {
                Some(m) if transport != "stream" => m.keys().cloned().collect(),
                _ => vec!["read".into()],
            };
            for request in &requests {
                for pair in [false, true] {
                    if pair && ["unknown-host", "missing-ca-file", "plain-to-tls"].contains(&id) {
                        continue;
                    }
                    record(format!("{id}/{transport}/{request}{}", if pair { "/pair" } else { "" }), cell(row, transport, request, pair));
                }
            }
            if transport == "http" && row["if_it_cannot_tell"].is_object() {
                for pair in [false, true] {
                    record(format!("{id}/http/plain-write{}", if pair { "/pair" } else { "" }), cell(row, "http", "plain-write", pair));
                }
            }
        }
    }
    for transport in ["http", "native", "native-async", "stream"] {
        record(format!("come-back/{transport}"), come_back(transport));
    }
    record("stream-end/retryable".into(), stream_end(true));
    record("stream-end/final".into(), stream_end(false));
    assert!(failed.is_empty(), "{} of {cells} cells red:\n{}", failed.len(), failed.join("\n"));
}
