// SPDX-License-Identifier: Apache-2.0
//! A token given as a function (OliviaDB/oliviadb#1153), with tokens that expire, against a server
//! with an OAuth issuer of the test's own (a key made by openssl for the run). The server refuses a
//! token from `exp` plus the 60 s of clock leeway it documents (guide "Agent access"), so a token
//! made with `exp = now - 57` is accepted for two to three seconds more.
//! OLIVIADB_SERVER_BIN=/path/oliviadb-server cargo test -p oliviadb --features async --test token

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
#![cfg(all(unix, feature = "http"))]

mod model_support;

use std::collections::VecDeque;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use model_support::{server_bin, ModelServer};
use oliviadb::dsl::{AnyModel, CanWatch, Conn, Db, Path, Raw};
use oliviadb::native::Native;
use oliviadb::{Client, Error, TokenSource, Transport};
use serde_json::{json, Value};

const SCHEMA: &str = r#"
schema token version 1

aggregate Shelf {
  key id: string(32)
  1 label: string(40)
}

profile sdk for service "sdk-agent" {
  consistency strong, as_of allowed
  idempotency keep 1h

  get    Shelf/{id}/**
  list   Shelf limit 100
  insert Shelf
  update Shelf/{id} fields(label)
  watch  Shelf/**
}
"#;

/// `exp` relative to now of a token the server still takes, for 2 to 3 seconds.
const ENDING: i64 = -57;
const LAPSE: Duration = Duration::from_secs(4);
const ISSUER: &str = "https://idp.test";
const AUDIENCE: &str = "urn:oliviadb:test";

fn base64url(data: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let (mut out, mut bits, mut n) = (String::new(), 0u32, 0);
    for b in data {
        bits = (bits << 8) | u32::from(*b);
        n += 8;
        while n >= 6 {
            n -= 6;
            out.push(A[(bits >> n) as usize & 63] as char);
        }
    }
    if n > 0 {
        out.push(A[(bits << (6 - n)) as usize & 63] as char);
    }
    out
}

fn openssl(args: &[&str], input: &[u8]) -> Vec<u8> {
    let mut c = Command::new("openssl").args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    c.stdin.take().unwrap().write_all(input).unwrap();
    let out = c.wait_with_output().unwrap();
    assert!(out.status.success(), "openssl {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    out.stdout
}

struct Issuer {
    dir: std::path::PathBuf,
    issued: AtomicUsize,
}

impl Issuer {
    fn new(name: &str) -> Issuer {
        let dir = std::env::temp_dir().join(format!("oliviadb-token-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pem = dir.join("idp.pem");
        openssl(&["genrsa", "-out", pem.to_str().unwrap(), "2048"], b"");
        let out = String::from_utf8(openssl(&["rsa", "-in", pem.to_str().unwrap(), "-noout", "-modulus"], b"")).unwrap();
        let hex = out.trim().split_once('=').unwrap().1;
        let modulus: Vec<u8> = (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()).collect();
        let key = json!({"kty": "RSA", "kid": "k1", "alg": "RS256", "n": base64url(&modulus), "e": "AQAB"});
        std::fs::write(dir.join("jwks.json"), json!({"keys": [key]}).to_string()).unwrap();
        Issuer { dir, issued: AtomicUsize::new(0) }
    }

    fn token(&self, lives: i64) -> String {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let claims = json!({"iss": ISSUER, "aud": AUDIENCE, "sub": "sdk-agent", "azp": "sdk-agent", "oliviadb_tenant": "t",
            "scope": "oliviadb.read oliviadb.write", "exp": now + lives, "jti": format!("{}-{}", now, self.issued.fetch_add(1, Ordering::SeqCst))});
        let head = base64url(json!({"alg": "RS256", "typ": "JWT", "kid": "k1"}).to_string().as_bytes());
        let body = format!("{head}.{}", base64url(claims.to_string().as_bytes()));
        let signature = openssl(&["dgst", "-sha256", "-sign", self.dir.join("idp.pem").to_str().unwrap()], body.as_bytes());
        format!("{body}.{}", base64url(&signature))
    }
}

impl Drop for Issuer {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct World {
    server: ModelServer,
    issuer: Arc<Issuer>,
}

fn world(name: &str) -> Option<World> {
    let bin = server_bin()?;
    let issuer = Arc::new(Issuer::new(name));
    let jwt = json!({"issuer": ISSUER, "audience": AUDIENCE, "jwks_file": issuer.dir.join("jwks.json")});
    let server = ModelServer::start_with(&bin, &format!("token-{name}"), SCHEMA, "sdk-agent", json!({"jwt": jwt}));
    Some(World { server, issuer })
}

/// A token function: the lifetimes in turn, then an hour; and what was asked of it.
fn tokens(w: &World, lives: &[i64]) -> (TokenSource, Arc<AtomicUsize>) {
    let asked = Arc::new(AtomicUsize::new(0));
    let (issuer, count) = (w.issuer.clone(), asked.clone());
    let lives = Mutex::new(VecDeque::from(lives.to_vec()));
    let source = TokenSource::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
        let lives = lives.lock().unwrap().pop_front().unwrap_or(3600);
        Ok::<_, Error>(issuer.token(lives))
    });
    (source, asked)
}

fn asked(n: &AtomicUsize) -> usize {
    n.load(Ordering::SeqCst)
}

fn key() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!("k{}", NEXT.fetch_add(1, Ordering::SeqCst))
}

fn client(w: &World, source: &TokenSource) -> Client {
    Client::builder([w.server.url.as_str()]).token_source(source.clone()).build().unwrap()
}

/// An insert: run twice it is refused.
fn put(client: &Client, key: &str) -> oliviadb::Result<()> {
    let (status, body) = client.send("POST", &format!("/v1/aggregates/Shelf/{key}"), Some(&json!({"fields": {"label": "a"}}).to_string()))?;
    assert!((200..300).contains(&status), "{status} {body}");
    Ok(())
}

fn insert(key: &str) -> Value {
    json!({"ops": [{"op": "insert", "path": format!("Shelf/{key}"), "fields": {"label": "a"}}]})
}

fn put_native(n: &Native, key: &str) {
    let (status, body) = n.txn(&insert(key)).unwrap();
    assert!((200..300).contains(&status), "{status} {body}");
}

struct Shelves;
struct Shelf;
impl AnyModel for Shelf {
    fn from_any(_: &Raw) -> oliviadb::Result<Self> {
        Ok(Shelf)
    }
}
impl CanWatch for Shelves {
    type Change = Shelf;
    fn watch_path(&self) -> Path {
        Path::root("Shelf")
    }
}

/// A stream opened with a token that ends goes on with the next one.
fn outlives_the_token(w: &World, db: Db, tokens: &AtomicUsize) {
    let mut stream = db.watch(Shelves).poll(Duration::from_millis(200)).stream().unwrap();
    std::thread::sleep(LAPSE);
    let key = key();
    put(&w.server.client("k-rw"), &key).unwrap();
    let change = stream.next().expect("open").expect("a change");
    assert!(change.path.to_string().ends_with(&key), "{}", change.path);
    assert_eq!(asked(tokens), 2);
}

#[test]
fn http() {
    let Some(w) = world("http") else { return };
    // Refused with 401, asked again, sent once more.
    let (source, n) = tokens(&w, &[ENDING]);
    let c = client(&w, &source);
    put(&c, &key()).unwrap();
    assert_eq!(asked(&n), 1);
    std::thread::sleep(LAPSE);
    put(&c, &key()).unwrap();
    assert_eq!(asked(&n), 2);

    // Asked again before `exp`, with no request refused.
    let (source, n) = tokens(&w, &[3]);
    let retried = Arc::new(AtomicUsize::new(0));
    let r = retried.clone();
    let c = Client::builder([w.server.url.as_str()])
        .token_source(source)
        .on_retry(move |_| {
            r.fetch_add(1, Ordering::SeqCst);
        })
        .build()
        .unwrap();
    put(&c, &key()).unwrap();
    put(&c, &key()).unwrap();
    assert_eq!(asked(&n), 1);
    std::thread::sleep(Duration::from_millis(3100));
    put(&c, &key()).unwrap();
    assert_eq!((asked(&n), asked(&retried)), (2, 0));

    // One refresh for parallel callers.
    let (source, n) = tokens(&w, &[ENDING]);
    let c = client(&w, &source);
    put(&c, &key()).unwrap();
    std::thread::sleep(LAPSE);
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| put(&c, &key()).unwrap());
        }
    });
    assert_eq!(asked(&n), 2);

    // The same token again: the 401, after one more question.
    let old = w.issuer.token(-120);
    let n = Arc::new(AtomicUsize::new(0));
    let count = n.clone();
    let c = Client::builder([w.server.url.as_str()])
        .token_fn(move || {
            count.fetch_add(1, Ordering::SeqCst);
            Ok::<_, Error>(old.clone())
        })
        .build()
        .unwrap();
    let (status, body) = c.send("GET", &format!("/v1/aggregates/Shelf/{}", key()), None).unwrap();
    assert_eq!(status, 401, "{body}");
    assert_eq!(asked(&n), 2);

    // Without a token the function's failure reaches the caller: nothing was sent.
    let c = Client::builder([w.server.url.as_str()]).token_fn(|| Err::<String, _>("the identity provider is away")).build().unwrap();
    let e = put(&c, &key()).unwrap_err();
    assert!(matches!(e, Error::Token(_)) && !e.outcome_unknown() && e.to_string().contains("identity provider"), "{e}");

    let (source, n) = tokens(&w, &[ENDING]);
    outlives_the_token(&w, Db::new(Conn::Http(Box::new(client(&w, &source)))), &n);
}

#[test]
fn native() {
    let Some(w) = world("native") else { return };
    let addr = w.server.native.as_str();

    let (source, n) = tokens(&w, &[ENDING]);
    let c = Native::reconnecting_tcp_token(&[addr], &source).unwrap();
    put_native(&c, &key());
    std::thread::sleep(LAPSE);
    put_native(&c, &key());
    assert_eq!(asked(&n), 2);

    // A new connection before `exp`: the request is not refused.
    let (source, n) = tokens(&w, &[3]);
    let c = Native::reconnecting_tcp_token(&[addr], &source).unwrap();
    let moved = Arc::new(AtomicUsize::new(0));
    let m = moved.clone();
    c.on_reconnect(move |_| {
        m.fetch_add(1, Ordering::SeqCst);
    });
    put_native(&c, &key());
    assert_eq!((asked(&n), asked(&moved)), (1, 0));
    std::thread::sleep(Duration::from_millis(3100));
    put_native(&c, &key());
    assert_eq!((asked(&n), asked(&moved)), (2, 1));

    let (source, n) = tokens(&w, &[]);
    put_native(&Native::connect_tcp_token(addr, &source).unwrap(), &key());
    assert_eq!(asked(&n), 1);

    let (source, n) = tokens(&w, &[ENDING]);
    let c = Native::reconnecting_tcp_token(&[addr], &source).unwrap();
    outlives_the_token(&w, Db::new(Conn::Native(c)), &n);
}

#[cfg(feature = "async")]
#[tokio::test(flavor = "multi_thread")]
async fn native_on_tokio() {
    use oliviadb::native::AsyncNative;

    let Some(w) = world("tokio") else { return };
    let addr = w.server.native.clone();
    let (source, n) = tokens(&w, &[3]);
    let c = AsyncNative::reconnecting_tcp_token(&[&addr], &source).await.unwrap();
    let send = |c: AsyncNative| async move {
        let (status, body) = c.txn(&insert(&key())).await.unwrap();
        assert!((200..300).contains(&status), "{status} {body}");
    };
    send(c.clone()).await;
    tokio::time::sleep(Duration::from_millis(3100)).await;
    let all: Vec<_> = (0..16).map(|_| tokio::spawn(send(c.clone()))).collect();
    for task in all {
        task.await.unwrap();
    }
    assert_eq!(asked(&n), 2);

    let (source, n) = tokens(&w, &[ENDING]);
    let c = AsyncNative::reconnecting_tcp_token(&[&addr], &source).await.unwrap();
    send(c.clone()).await;
    tokio::time::sleep(LAPSE).await;
    send(c).await;
    assert_eq!(asked(&n), 2);

    let (source, n) = tokens(&w, &[]);
    send(AsyncNative::connect_tcp_token(&addr, &source).await.unwrap()).await;
    assert_eq!(asked(&n), 1);

    // A typed change stream goes on with the next token.
    let (source, n) = tokens(&w, &[ENDING]);
    let c = AsyncNative::reconnecting_tcp_token(&[&addr], &source).await.unwrap();
    let db = Db::new(Conn::from(oliviadb::dsl::AsyncConn::new(c)));
    let mut stream = db.watch(Shelves).stream_async().await.unwrap();
    tokio::time::sleep(LAPSE).await;
    let key = key();
    let (other, path) = (w.server.client("k-rw"), key.clone());
    tokio::task::spawn_blocking(move || put(&other, &path).unwrap()).await.unwrap();
    let change = stream.next_async().await.expect("open").expect("a change");
    assert!(change.path.ends_with(&key), "{}", change.path);
    assert_eq!(asked(&n), 2);
}
