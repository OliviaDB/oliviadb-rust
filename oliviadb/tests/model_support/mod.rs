// SPDX-License-Identifier: Apache-2.0
//! A development server for the model tests: OLIVIADB_SERVER_BIN, as tests/v2_live.rs.

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

pub struct ModelServer {
    pub url: String,
    /// The native protocol's address (plain TCP on loopback).
    #[allow(dead_code)]
    pub native: String,
    dir: PathBuf,
    child: Child,
}

/// The binary, or none: the test says that it did not run.
pub fn server_bin() -> Option<String> {
    match std::env::var("OLIVIADB_SERVER_BIN").ok().filter(|v| !v.is_empty()) {
        Some(bin) => Some(bin),
        None => {
            assert!(std::env::var("OLIVIADB_REQUIRE_SPAWN").as_deref() != Ok("1"), "OLIVIADB_REQUIRE_SPAWN=1 but OLIVIADB_SERVER_BIN is not set");
            eprintln!("OLIVIADB_SERVER_BIN is not set: the model tests are NOT run");
            None
        }
    }
}

fn hash(bin: &str, key: &str) -> String {
    use std::io::Write;
    let mut c = Command::new(bin).args(["--hash-key", "-"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    c.stdin.take().unwrap().write_all(key.as_bytes()).unwrap();
    String::from_utf8(c.wait_with_output().unwrap().stdout).unwrap().trim().to_string()
}

impl ModelServer {
    /// A server of the schema with the API keys `k-rw` (read, write) and `k-read` (read).
    #[allow(dead_code)]
    pub fn start(bin: &str, name: &str, schema: &str) -> ModelServer {
        ModelServer::start_with(bin, name, schema, "app", serde_json::json!({}))
    }

    /// [`ModelServer::start`] with the keys' principal and more members of the configuration.
    pub fn start_with(bin: &str, name: &str, schema: &str, principal: &str, extra: serde_json::Value) -> ModelServer {
        let mut free = || TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        ModelServer::start_on(bin, name, schema, principal, extra, &mut free)
    }

    /// [`ModelServer::start_with`] on ports from `free`. A port can be taken between its choice
    /// and the server's bind: then other ports, three times in all.
    pub fn start_on(bin: &str, name: &str, schema: &str, principal: &str, extra: serde_json::Value, free: &mut dyn FnMut() -> u16) -> ModelServer {
        let dir = std::env::temp_dir().join(format!("oliviadb-model-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let keys: Vec<serde_json::Value> = [("k-rw", vec!["read", "write"]), ("k-read", vec!["read"])]
            .into_iter()
            .map(|(text, scopes)| serde_json::json!({"sha256": hash(bin, text), "tenant": "t", "principal": principal, "scopes": scopes}))
            .collect();
        std::fs::write(dir.join("schema.olv"), schema).unwrap();
        for attempt in 1.. {
            let (port, native) = (free(), free());
            let mut config = serde_json::json!({"listen": format!("127.0.0.1:{port}"), "dir": "data", "schema": "schema.olv", "native_listen": format!("127.0.0.1:{native}"), "api_keys": keys});
            config.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            std::fs::write(dir.join("config.json"), config.to_string()).unwrap();
            let log = std::fs::File::create(dir.join("server.log")).unwrap();
            let child = Command::new(bin).args(["--config", "config.json"]).current_dir(&dir).stdout(log.try_clone().unwrap()).stderr(log).spawn().unwrap();
            let mut server = ModelServer { url: format!("http://127.0.0.1:{port}"), native: format!("127.0.0.1:{native}"), dir: dir.clone(), child };
            for _ in 0..300 {
                if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
                    && oliviadb::Transport::send(&server.client("k-rw"), "GET", "/v1/capabilities", None).is_ok_and(|a| a.0 == 200)
                {
                    return server;
                }
                if server.child.try_wait().unwrap().is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let log = std::fs::read_to_string(server.dir.join("server.log")).unwrap_or_default();
            if attempt == 3 || !log.contains("Address already in use") {
                panic!("the server did not start: {log}");
            }
            // The next attempt uses the directory: end this process, keep the files.
            server.dir = std::path::PathBuf::new();
        }
        unreachable!()
    }

    /// `kill -9`: the connections are cut without a word.
    #[allow(dead_code)]
    pub fn kill(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    #[allow(dead_code)]
    pub fn client(&self, key: &str) -> oliviadb::Client {
        oliviadb::Client::builder([self.url.as_str()]).token(key).build().unwrap()
    }
}

impl Drop for ModelServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
