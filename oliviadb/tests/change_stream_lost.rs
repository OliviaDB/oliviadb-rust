// SPDX-License-Identifier: Apache-2.0
//! A lost connection is no end of a change stream: every stream gives a retryable error
//! (spec `transport-errors.md` 4; OliviaDB/oliviadb#1167). A server of `OLIVIADB_SERVER_BIN`.

mod model_support;

use model_support::{server_bin, ModelServer};
use oliviadb::native::Native;
use oliviadb::Since;

const SCHEMA: &str = r#"
schema tok version 1
aggregate Box {
  key id: string(20)
  1 name: string(80)
}
profile app for service "app" {
  consistency strong
  get Box/{id}
  watch Box/*
}
"#;

/// `next()` of a stream whose server is gone, on a thread: a stream that hangs fails the test.
fn lost<T: Send + 'static>(mut stream: impl Iterator<Item = oliviadb::Result<T>> + Send + 'static) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(stream.next().map(|r| r.map(drop))));
    let got = rx.recv_timeout(std::time::Duration::from_secs(60)).expect("the stream still waits");
    let e = got.expect("the stream ended like a finished loop").expect_err("a change of a killed server");
    assert!(e.retryable(), "{e:?}");
}

#[test]
fn a_killed_server_over_http() {
    let Some(bin) = server_bin() else { return };
    let mut server = ModelServer::start(&bin, "lost-http", SCHEMA);
    let stream = server.client("k-rw").change_stream_started(&["Box/*"], &Since::Now).unwrap();
    server.kill();
    // The stream resumes by itself; with no server that fails, retryably.
    lost(stream);
}

#[test]
fn a_killed_server_over_the_native_protocol() {
    let Some(bin) = server_bin() else { return };
    let mut server = ModelServer::start(&bin, "lost-native", SCHEMA);
    let native = Native::connect_tcp(&server.native, "Bearer", "k-rw").unwrap();
    let stream = native.changes(&["Box/*"], "now").unwrap();
    server.kill();
    lost(stream);
}

#[cfg(feature = "async")]
#[tokio::test(flavor = "multi_thread")]
async fn a_killed_server_over_the_async_native_client() {
    let Some(bin) = server_bin() else { return };
    let mut server = ModelServer::start(&bin, "lost-async", SCHEMA);
    let native = oliviadb::native::AsyncNative::connect_tcp(&server.native, "Bearer", "k-rw").await.unwrap();
    let mut stream = native.changes(&["Box/*"], "now").await.unwrap();
    server.kill();
    let got = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        std::future::poll_fn(|cx| futures_core::Stream::poll_next(std::pin::Pin::new(&mut stream), cx)),
    )
    .await
    .expect("the stream still waits");
    let e = got.expect("the stream ended like a finished loop").err().expect("a change of a killed server");
    assert!(e.retryable(), "{e:?}");
}
