// SPDX-License-Identifier: Apache-2.0
//! `AsyncNative` against a live server (tools/test-server.sh): the same reads as the blocking
//! `Native`, many of them at once on one connection, a write, and a change stream that sees it.
//! Skipped without OLIVIADB_NATIVE_ADDR (a failure under OLIVIADB_REQUIRE_SERVER=1).
#![cfg(feature = "async-tls")]

use futures_core::Stream;
use oliviadb::native::{AsyncNative, Native, TlsOptions};
use oliviadb::{AggPath, Client};
use serde_json::json;
use std::future::poll_fn;
use std::pin::Pin;
use std::time::Duration;

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

async fn connect(addr: &str, key: &str) -> oliviadb::Result<AsyncNative> {
    if env("OLIVIADB_NATIVE_TLS").as_deref() == Some("1") {
        let tls = TlsOptions { ca_file: env("OLIVIADB_CA_FILE").map(Into::into), server_name: None };
        AsyncNative::connect_tls(addr, &tls, "token", key).await
    } else {
        AsyncNative::connect_tcp(addr, "token", key).await
    }
}

#[tokio::test]
async fn async_native_reads_writes_and_watches_like_the_blocking_client() {
    let Some(addr) = env("OLIVIADB_NATIVE_ADDR") else {
        assert!(env("OLIVIADB_REQUIRE_SERVER").as_deref() != Some("1"), "OLIVIADB_REQUIRE_SERVER=1 but OLIVIADB_NATIVE_ADDR is not set");
        eprintln!("OLIVIADB_NATIVE_ADDR not set: the async native tests are NOT run");
        return;
    };
    let key = env("OLIVIADB_API_KEY").unwrap();
    let mut b = Client::builder([env("OLIVIADB_SERVER_URL").unwrap()]).api_key(&key);
    if let Some(ca) = env("OLIVIADB_CA_FILE") {
        b = b.ca_file(ca).unwrap();
    }
    let http = b.build().unwrap();
    let a = connect(&addr, &key).await.unwrap();
    let s = format!("a{}", std::process::id());
    let shelf = AggPath::new("Shelf").key([&s]);
    // A change stream, then a write over the async connection. The stream starts at the start of
    // history and this shelf's record is looked for in it: a stream from "now" has no
    // acknowledgement, so a write made before the server has taken the request (the connection's
    // requests are handled concurrently, and under load the write can overtake it) would
    // precede "now" and never be delivered.
    let mut changes = a.changes(&["Shelf/*"], "start").await.unwrap();
    let (st, _) = a.write("POST", shelf.as_str(), &json!({"fields": {"label": "Async shelf", "count": 1}})).await.unwrap();
    assert_eq!(st, 201);
    let want_path = format!("Shelf/{s}");
    let seen = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let rec = poll_fn(|cx| Pin::new(&mut changes).poll_next(cx)).await.expect("not ended").unwrap();
            let j = rec.to_json().unwrap();
            if j["path"] == want_path.as_str() {
                return j;
            }
        }
    })
    .await
    .expect("this shelf's change in the stream");
    assert_eq!(seen["op"], "insert");
    drop(changes);
    // Many reads at once on the one connection, each as the blocking client reads it.
    let blocking = if env("OLIVIADB_NATIVE_TLS").as_deref() == Some("1") {
        let tls = TlsOptions { ca_file: env("OLIVIADB_CA_FILE").map(Into::into), server_name: None };
        Native::connect_tls(&addr, &tls, "token", &key).unwrap()
    } else {
        Native::connect_tcp(&addr, "token", &key).unwrap()
    };
    let want = blocking.get(shelf.as_str(), &[]).unwrap().to_json(false).unwrap();
    let mut tasks = vec![];
    for _ in 0..200 {
        let (a, p) = (a.clone(), shelf.as_str().to_string());
        tasks.push(tokio::spawn(async move { a.get(&p, &[]).await.unwrap().to_json(false).unwrap() }));
    }
    for t in tasks {
        assert_eq!(t.await.unwrap(), want);
    }
    // An error is the server's, as for the blocking client.
    assert_eq!(a.get("Shelf/does-not-exist", &[]).await.err().and_then(|e| e.status()), Some(404));
    let _ = http;
}
