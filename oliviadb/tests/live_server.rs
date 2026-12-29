// SPDX-License-Identifier: Apache-2.0
//! Against a live server that the test starts itself (tools/spawn-server.py, which needs the
//! server tools/test-server.sh built from a core): the 413 a server or a frame limit gives is a
//! clean 413 and not "outcome unknown" (OliviaDB/oliviadb#175), and a reconnecting native
//! connection goes on after the server process was killed and started again, with growing waits
//! between the connects that fail meanwhile (#158). insert_many against the server is in
//! tests/generated/sdk_main.rs (#117). Skipped without OLIVIADB_TEST_DIR (a failure under
//! OLIVIADB_REQUIRE_SPAWN=1).
#![cfg(feature = "tls")]

use oliviadb::memory::StatePut;
use oliviadb::native::{Native, TlsOptions};
use oliviadb::{Client, Error};
use serde_json::json;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

/// A server of its own in `dir`, started by tools/spawn-server.py; killed (by its pid) on drop.
struct Spawned {
    dir: PathBuf,
    max_frame: Option<u32>,
    child: Option<Child>,
    url: String,
    native: String,
    ca: String,
}

impl Spawned {
    fn start(tag: &str, max_frame: Option<u32>) -> Option<Spawned> {
        if env("OLIVIADB_TEST_DIR").is_none() || env("OLIVIADB_SERVER_BIN").is_none() {
            // Only a test server started from a core build can be started again (tools/test-server.sh
            // exports OLIVIADB_REQUIRE_SPAWN then); against an image or a URL these tests do not run.
            assert!(env("OLIVIADB_REQUIRE_SPAWN").as_deref() != Some("1"), "OLIVIADB_REQUIRE_SPAWN=1 but no core build to start a server from");
            eprintln!("no server of the test's own (OLIVIADB_TEST_DIR): live_server tests are NOT run");
            return None;
        }
        let dir = std::env::temp_dir().join(format!("oliviadb-live-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = Spawned { dir, max_frame, child: None, url: String::new(), native: String::new(), ca: String::new() };
        let info = s.spawn();
        s.url = info["url"].as_str().unwrap().into();
        s.native = info["native_addr"].as_str().unwrap().into();
        s.ca = info["ca"].as_str().unwrap().into();
        s.wait_healthy();
        Some(s)
    }

    /// Starts the script and returns the contents of instance.json once it is complete.
    fn spawn(&mut self) -> serde_json::Value {
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tools/spawn-server.py");
        let mut c = Command::new("python3");
        c.arg(script).arg(&self.dir);
        if let Some(m) = self.max_frame {
            c.arg("--max-frame").arg(m.to_string());
        }
        self.child = Some(c.stdin(Stdio::null()).spawn().unwrap());
        // The script writes instance.json before it becomes the server, and the file exists
        // before it is complete: wait until a whole one parses .
        wait_for_info(&self.dir.join("instance.json"), Duration::from_secs(30)).unwrap_or_else(|e| panic!("spawn-server.py: {e}"))
    }

    fn wait_healthy(&self) {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(60) {
            if Native::connect_tls(&self.native, &self.tls().unwrap(), "token", &key()).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("the spawned server did not answer");
    }

    fn tls(&self) -> Option<TlsOptions> {
        Some(TlsOptions { ca_file: Some(self.ca.clone().into()), server_name: None })
    }

    /// SIGKILL to the server this struct started (its pid), and wait for it to be gone.
    fn kill(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for Spawned {
    fn drop(&mut self) {
        self.kill();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The JSON object of `path` once the file holds a complete one with the three fields the tests
/// read; `Err` after `limit`. A file that exists but is empty or cut short (the writer has not
/// finished) is not an answer: reading it at once gave a serde EOF under load.
fn wait_for_info(path: &std::path::Path, limit: Duration) -> Result<serde_json::Value, String> {
    let t = Instant::now();
    loop {
        if let Ok(bytes) = std::fs::read(path) {
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                if ["url", "native_addr", "ca"].iter().all(|k| v[k].is_string()) {
                    return Ok(v);
                }
            }
        }
        if t.elapsed() >= limit {
            return Err(format!("no complete {} within {limit:?}", path.display()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn instance_json_is_waited_for_until_it_is_complete() {
    let dir = std::env::temp_dir().join(format!("oliviadb-info-wait-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("instance.json");
    // The file exists and is empty, then cut short, then whole.
    std::fs::write(&path, "").unwrap();
    let w = path.clone();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        std::fs::write(&w, r#"{"url": "https://localhost:1", "nat"#).unwrap();
        std::thread::sleep(Duration::from_millis(150));
        std::fs::write(&w, r#"{"url": "https://localhost:1", "native_addr": "localhost:2", "ca": "ca.pem"}"#).unwrap();
    });
    let v = wait_for_info(&path, Duration::from_secs(10)).unwrap();
    assert_eq!(v["native_addr"], "localhost:2");
    writer.join().unwrap();
    // A file that never completes is an error after the limit, not a hang or a panic in serde.
    std::fs::write(&path, "{").unwrap();
    assert!(wait_for_info(&path, Duration::from_millis(200)).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

fn key() -> String {
    env("OLIVIADB_API_KEY").unwrap()
}

#[test]
fn a_body_over_the_servers_limit_is_a_413_and_not_an_unknown_outcome() {
    let Some(s) = Spawned::start("http413", None) else { return };
    let c = Client::builder([s.url.as_str()]).api_key(&key()).ca_file(&s.ca).unwrap().build().unwrap();
    // The server's limit is 1 MiB (core docs/network-api.md, "Errors", 413): 2 MiB of value.
    let p = StatePut {
        namespace: vec!["big".into()],
        key: "k".into(),
        value: json!({"c": "x".repeat(2 << 20)}),
        ttl_ms: None,
        expected_revision: None,
        index: None,
        ..Default::default()
    };
    match c.state_put(&p) {
        Err(e @ Error::Api(_)) => {
            assert_eq!(e.status(), Some(413), "{e:?}");
            assert!(!e.outcome_unknown(), "{e:?}");
        }
        other => panic!("expected the 413, got {other:?}"),
    }
    // The client is fine afterwards.
    let small = StatePut { value: json!({"c": "x"}), ..p };
    c.state_put(&small).unwrap();
}

#[test]
fn a_native_request_over_the_frame_limit_is_a_413_and_the_connection_goes_on() {
    // The server's READY gives max_frame (4096 here, the least the server accepts).
    let Some(s) = Spawned::start("frame413", Some(4096)) else { return };
    let n = Native::connect_tls(&s.native, &s.tls().unwrap(), "token", &key()).unwrap();
    let e = n.write("POST", "Shelf/big1", &json!({"fields": {"label": "x".repeat(10_000), "count": 1}})).unwrap_err();
    assert_eq!(e.status(), Some(413), "{e:?}");
    assert!(!e.outcome_unknown(), "{e:?}");
    assert!(!n.is_closed());
    // The same connection serves a request that fits.
    let (st, _) = n.write("POST", "Shelf/small1", &json!({"fields": {"label": "ok", "count": 1}})).unwrap();
    assert_eq!(st, 201);
    assert_eq!(n.get("Shelf/small1", &[]).unwrap().nodes().count(), 1);
}

#[test]
fn a_reconnecting_connection_survives_a_killed_and_restarted_server_with_growing_waits() {
    let Some(mut s) = Spawned::start("reconnect", None) else { return };
    let tls = s.tls().unwrap();
    // The connector records when each connect started.
    let attempts: Arc<Mutex<Vec<Instant>>> = Arc::default();
    let (a, addr, k) = (attempts.clone(), s.native.clone(), key());
    let n = Native::reconnecting(move || {
        a.lock().unwrap().push(Instant::now());
        Native::connect_tls(&addr, &tls, "token", &k)
    })
    .unwrap();
    let events: Arc<Mutex<Vec<(String, u16)>>> = Arc::default();
    let ev = events.clone();
    n.observe(None, Some(Arc::new(move |e| ev.lock().unwrap().push((e.method.to_string(), e.status)))));
    assert_eq!(n.write("POST", "Shelf/r1", &json!({"fields": {"label": "before", "count": 1}})).unwrap().0, 201);
    let before = attempts.lock().unwrap().len();

    s.kill();
    // While the server is down every request fails and each failed connect waits longer than
    // the one before (50 ms, doubling, at most 2 s: the client's documented back-off).
    let mut errors = 0;
    while attempts.lock().unwrap().len() < before + 5 {
        assert!(n.get("Shelf/r1", &[]).is_err());
        errors += 1;
        assert!(errors < 50, "no connect attempts were made");
    }
    let times = attempts.lock().unwrap().clone();
    let gaps: Vec<u128> = times[before..].windows(2).map(|w| (w[1] - w[0]).as_millis()).collect();
    assert!(gaps.len() >= 4, "{gaps:?}");
    for (i, g) in gaps.iter().enumerate() {
        let floor = 50u128 << i.min(5); // wait before connect number i + 2 (failures: i + 1)
        assert!(*g + 20 >= floor.min(2000), "gap {i} is {g} ms, expected at least {floor}: {gaps:?}");
    }
    assert!(gaps[3] > gaps[0], "the waits grow: {gaps:?}");

    // The server is started again on its directory: the same connection serves the next read,
    // and the node written before the kill is there (the data survived).
    s.spawn();
    s.wait_healthy();
    let t = Instant::now();
    let rows = loop {
        match n.get("Shelf/r1", &[]) {
            Ok(r) => break r,
            Err(e) => assert!(t.elapsed() < Duration::from_secs(30), "no reconnect: {e:?}"),
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(rows.nodes().count(), 1);
    assert!(!n.is_closed());
    assert_eq!(n.write("POST", "Shelf/r2", &json!({"fields": {"label": "after", "count": 2}})).unwrap().0, 201);
    // The #111 hook was told of the requests before, during (status 0: no answer) and after.
    let ev = events.lock().unwrap();
    assert!(ev.iter().any(|(_, st)| (200..300).contains(st)), "{ev:?}");
    assert!(ev.iter().any(|(_, st)| *st == 0), "{ev:?}");
    assert!((200..300).contains(&ev.last().unwrap().1), "{ev:?}");
}
