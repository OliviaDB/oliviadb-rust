// SPDX-License-Identifier: Apache-2.0
//! An OliviaDB server in a Docker container for tests (feature `testing`), with the standard
//! library and the `docker` command only: the same calls as the Java, Python and JavaScript
//! test libraries (OliviaDB/oliviadb#119).
//!
//! ```no_run
//! use oliviadb::testing::OliviaDbContainer;
//!
//! # fn main() -> oliviadb::Result<()> {
//! let mut db = OliviaDbContainer::new("ghcr.io/oliviadb/oliviadb:0.7.1").schema("ledger.olv");
//! db.add_key("teller")?;
//! db.add_key_with("support", &[("branch", "B1")], &["read", "write"])?;
//! db.start()?;
//! let http = db.http("teller")?; // oliviadb::Client, trusts the container's certificate
//! let native = db.connect("teller")?; // oliviadb::native::Native over TLS
//! db.restart_with("ledger-v2.olv")?; // same ports, keys and data
//! let out = db.cli(&["schema", "check", "/data/schema.olv"])?;
//! assert!(out.success);
//! # let _ = (http, native); Ok(()) }
//! ```
//!
//! Keys are configuration: give them before [`start`](OliviaDbContainer::start). The server is the
//! image's `oliviadb-server` with a certificate made at the first start; the network API and the
//! native protocol keep their ports across a restart. The container is removed when the value
//! is dropped.

use crate::{Error, Result};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const JWT_ISSUER: &str = "oliviadb-test";
const JWT_AUDIENCE: &str = "oliviadb-test";
const JWT_TENANT_CLAIM: &str = "oliviadb_tenant";
const JWT_KID: &str = "test-1";
/// Operations per transaction of [`load_ndjson`] (the server's default `txn scope cross` bound).
pub const DEFAULT_BATCH_SIZE: usize = 16;

const HTTP_PORT: u16 = 8443;
const NATIVE_PORT: u16 = 7655;

const START: &str = "set -e; umask 077; if [ ! -s /data/tls/server.pem ]; then mkdir -p /data/tls; \
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 30 -subj /CN=localhost \
-addext 'subjectAltName=DNS:localhost,IP:127.0.0.1' -addext 'basicConstraints=critical,CA:FALSE' \
-keyout /data/tls/server.key -out /data/tls/server.pem 2>/dev/null; fi; \
if [ ! -s /data/jwks.json ]; then \
openssl ecparam -name prime256v1 -genkey -noout -out /data/jwt.pem 2>/dev/null; \
openssl ec -in /data/jwt.pem -pubout -outform DER 2>/dev/null | tail -c 64 > /tmp/xy; \
x=$(head -c 32 /tmp/xy | openssl base64 -A | tr '+/' '-_' | tr -d =); \
y=$(tail -c 32 /tmp/xy | openssl base64 -A | tr '+/' '-_' | tr -d =); \
printf '{\"keys\":[{\"kty\":\"EC\",\"crv\":\"P-256\",\"alg\":\"ES256\",\"use\":\"sig\",\"kid\":\"test-1\",\"x\":\"%s\",\"y\":\"%s\"}]}' \"$x\" \"$y\" > /data/jwks.json; fi; \
exec oliviadb-server --config /data/config.json";

struct Key {
    tenant: String,
    principal: String,
    attrs: Vec<(String, String)>,
    scopes: Vec<String>,
    secret: String,
}

/// The result of [`OliviaDbContainer::cli`].
#[derive(Debug, Clone)]
pub struct CliOutput {
    /// `true` when the CLI process exited with status 0.
    pub success: bool,
    /// Process exit status code, or `None` if terminated by a signal.
    pub code: Option<i32>,
    /// Captured standard output decoded as UTF-8.
    pub stdout: String,
    /// Captured standard error decoded as UTF-8.
    pub stderr: String,
}

/// A started or not yet started container.
pub struct OliviaDbContainer {
    image: String,
    tenant: String,
    schema: Option<PathBuf>,
    keys: Vec<Key>,
    startup_timeout: Duration,
    http_port: u16,
    native_port: u16,
    id: Option<String>,
    dir: Option<PathBuf>,
    jwt_attr_claims: Vec<String>,
    fresh: std::sync::atomic::AtomicU32,
    ephemeral: bool,
    ports: Option<(u16, u16)>,
    port_range: (u16, u16),
    name: Option<String>,
}

fn io(what: &str, e: impl std::fmt::Display) -> Error {
    Error::Config(format!("OliviaDbContainer: {what}: {e}"))
}

fn docker(args: &[&str]) -> Result<std::process::Output> {
    Command::new("docker").args(args).stdin(Stdio::null()).output().map_err(|e| io("the docker command", e))
}

fn docker_ok(args: &[&str]) -> Result<String> {
    let o = docker(args)?;
    if !o.status.success() {
        return Err(io(&format!("docker {}", args.first().copied().unwrap_or("")), String::from_utf8_lossy(&o.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// Random hexadecimal text from the operating system's source, falling back on the process's
/// randomly seeded hasher.
fn random_hex(bytes: usize) -> String {
    use std::io::Read;
    let mut buf = vec![0u8; bytes];
    let ok = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut buf)).is_ok();
    if !ok {
        use std::hash::{BuildHasher, Hasher};
        for chunk in buf.chunks_mut(8) {
            let r = std::collections::hash_map::RandomState::new().build_hasher().finish().to_le_bytes();
            chunk.copy_from_slice(&r[..chunk.len()]);
        }
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// A port of `[low, high)` (by default below the system's ephemeral range), free on 127.0.0.1 and
/// not `not`. `high` is a `u32` so that a range up to port 65535 can be given with its upper bound
/// included (`high` = that bound + 1); `who` names the helper in the error.
fn free_port(low: u16, high: u32, not: u16, who: &str) -> Result<u16> {
    for _ in 0..200 {
        let r = u32::from(u16::from_str_radix(&random_hex(2), 16).unwrap_or(0));
        let p = (u32::from(low) + r % (high - u32::from(low))) as u16;
        if p != not && std::net::TcpListener::bind(("127.0.0.1", p)).is_ok() {
            return Ok(p);
        }
    }
    Err(Error::Config(format!("{who}: ports: no free port in {low}-{}", high - 1)))
}

/// SHA-256 (FIPS 180-4), for the digests of the configuration's API keys.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
        0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
        0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
        0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for block in msg.chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([block[4 * i], block[4 * i + 1], block[4 * i + 2], block[4 * i + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let mut v = h;
        for i in 0..64 {
            let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
            let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
            let t1 = v[7].wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
            let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
            let t2 = s0.wrapping_add(maj);
            v = [t1.wrapping_add(t2), v[0], v[1], v[2], v[3].wrapping_add(t1), v[4], v[5], v[6]];
        }
        for i in 0..8 {
            h[i] = h[i].wrapping_add(v[i]);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

impl OliviaDbContainer {
    /// A container of `image` (not started). The tenant of its keys is `test`.
    pub fn new(image: &str) -> Self {
        OliviaDbContainer {
            image: image.to_string(),
            tenant: "test".into(),
            schema: None,
            keys: vec![],
            startup_timeout: Duration::from_secs(120),
            http_port: 0,
            native_port: 0,
            id: None,
            dir: None,
            jwt_attr_claims: vec![],
            fresh: std::sync::atomic::AtomicU32::new(0),
            ephemeral: false,
            ports: None,
            port_range: (20000, 30000),
            name: None,
        }
    }

    /// Publishes the HTTP and the native port on these host ports (on 127.0.0.1) instead of free
    /// ports picked at random from 20000-29999, for a CI that assigns a container its ports. A
    /// port that is taken fails [`start`](Self::start) as Docker reports it.
    pub fn ports(mut self, http: u16, native: u16) -> Self {
        self.ports = Some((http, native));
        self
    }

    /// Picks both host ports at random from `[from, to)` (free when picked) instead of from
    /// 20000-29999, for a CI that assigns a range of ports. Replaces [`ports`](Self::ports).
    pub fn port_range(mut self, from: u16, to: u16) -> Self {
        self.ports = None;
        self.port_range = (from, to);
        self
    }

    /// Names the Docker container (`docker create --name`), for a CI that tells its containers by
    /// name. A name that is in use fails [`start`](Self::start) as Docker reports it.
    pub fn name(mut self, name: &str) -> Self {
        self.name = Some(name.to_string());
        self
    }

    /// The host ports and the name are valid.
    fn check_placement(&self) -> Result<()> {
        if let Some((h, n)) = self.ports {
            if h == 0 || n == 0 {
                return Err(io("ports", "port 0 is not a host port"));
            }
            if h == n {
                return Err(io("ports", format!("the HTTP and the native port must differ: {h}")));
            }
        }
        let (from, to) = self.port_range;
        if self.ports.is_none() && (from == 0 || to <= from || to - from < 2) {
            return Err(io("port_range", format!("a range of two ports at least is needed: [{from}, {to})")));
        }
        if let Some(name) = &self.name {
            let mut c = name.chars();
            let ok = c.next().is_some_and(|f| f.is_ascii_alphanumeric()) && c.all(|x| x.is_ascii_alphanumeric() || matches!(x, '_' | '.' | '-'));
            if !ok {
                return Err(io("name", format!("a container name is letters, digits, _ . - and starts with a letter or digit: {name:?}")));
            }
        }
        Ok(())
    }

    /// The arguments of `docker create` for the host ports of the container.
    fn create_args(&self) -> Vec<String> {
        let mut a: Vec<String> = ["create", "--entrypoint", "/usr/bin/tini", "--no-healthcheck"].iter().map(|s| s.to_string()).collect();
        if let Some(name) = &self.name {
            a.extend(["--name".to_string(), name.clone()]);
        }
        a.extend([
            "-p".to_string(),
            format!("127.0.0.1:{}:{HTTP_PORT}", self.http_port),
            "-p".to_string(),
            format!("127.0.0.1:{}:{NATIVE_PORT}", self.native_port),
            self.image.clone(),
            "--".to_string(),
            "sh".to_string(),
            "-c".to_string(),
            START.to_string(),
        ]);
        a
    }

    /// Runs the server in its ephemeral mode for faster tests: the store is a temporary directory
    /// inside the container, not synced to disk and thrown away when the server ends. Needs
    /// OliviaDB 0.6.0 or newer ([`start`](Self::start) fails with the server's log otherwise).
    /// Data does not survive a restart, so [`restart_with`](Self::restart_with) is refused; use a
    /// normal container for tests of a schema's evolution.
    pub fn ephemeral(mut self) -> Self {
        self.ephemeral = true;
        self
    }

    /// Attribute names the test JWT issuer forwards to the server's row predicates for
    /// [`fresh_tenant`](Self::fresh_tenant) sessions (the attributes of `add_key_with` are
    /// included). Configuration: give them before `start`.
    pub fn jwt_attr_claims(&mut self, names: &[&str]) -> Result<()> {
        if self.id.is_some() {
            return Err(io("jwt_attr_claims", "the container is started; it is configuration"));
        }
        for n in names {
            if !self.jwt_attr_claims.iter().any(|a| a == n) {
                self.jwt_attr_claims.push(n.to_string());
            }
        }
        Ok(())
    }

    /// The schema (`.olv`) the server starts with.
    pub fn schema(mut self, path: impl AsRef<Path>) -> Self {
        self.schema = Some(path.as_ref().to_path_buf());
        self
    }

    /// The tenant of the keys given afterwards (default `test`).
    pub fn tenant(mut self, tenant: &str) -> Self {
        self.tenant = tenant.to_string();
        self
    }

    /// How long [`start`](Self::start) waits for the server (default 120 s).
    pub fn startup_timeout(mut self, d: Duration) -> Self {
        self.startup_timeout = d;
        self
    }

    /// A random key (scopes `read` and `write`, no attributes) for a principal; returns it.
    pub fn add_key(&mut self, principal: &str) -> Result<String> {
        self.add_key_with(principal, &[], &["read", "write"])
    }

    /// A random key for a principal with attributes and key scopes (`read`, `write`, `admin`; the
    /// configuration member `scopes` of 0.6); returns it. Keys are part of the configuration: give
    /// them before `start`.
    pub fn add_key_with(&mut self, principal: &str, attrs: &[(&str, &str)], profiles: &[&str]) -> Result<String> {
        if self.id.is_some() {
            return Err(io("add_key", "the container is started; keys are configuration"));
        }
        if self.keys.iter().any(|k| k.tenant == self.tenant && k.principal == principal) {
            return Err(io("add_key", format!("key for {}/{principal} given twice", self.tenant)));
        }
        let secret = format!("olv-test-{}", random_hex(18));
        self.jwt_attr_claims(&attrs.iter().map(|(k, _)| *k).collect::<Vec<_>>())?;
        self.keys.push(Key {
            tenant: self.tenant.clone(),
            principal: principal.to_string(),
            attrs: attrs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            scopes: profiles.iter().map(|p| p.to_string()).collect(),
            secret: secret.clone(),
        });
        Ok(secret)
    }

    /// The key of a principal.
    pub fn key(&self, principal: &str) -> Result<&str> {
        self.keys.iter().find(|k| k.principal == principal).map(|k| k.secret.as_str()).ok_or_else(|| io("key", format!("no key for principal {principal}")))
    }

    /// The configuration file: the keys' digests, never the keys.
    pub fn config_json(&self) -> serde_json::Value {
        let mut cfg = serde_json::json!({
            "listen": format!("0.0.0.0:{HTTP_PORT}"),
            "dir": if self.ephemeral { ":memory:" } else { "store" },
            "native_listen": format!("0.0.0.0:{NATIVE_PORT}"),
            "tls": {"cert": "tls/server.pem", "key": "tls/server.key"},
            "jwt": {
                "issuer": JWT_ISSUER,
                "audience": JWT_AUDIENCE,
                "jwks_file": "jwks.json",
                "tenant_claim": JWT_TENANT_CLAIM,
                "attr_claims": self.jwt_attr_claims.iter().map(|a| (a.clone(), serde_json::json!(a))).collect::<serde_json::Map<_, _>>(),
            },
            "api_keys": self.keys.iter().map(|k| serde_json::json!({
                "sha256": sha256_hex(k.secret.as_bytes()),
                "tenant": k.tenant,
                "principal": k.principal,
                "scopes": k.scopes,
                "attrs": k.attrs.iter().cloned().collect::<std::collections::BTreeMap<_, _>>(),
            })).collect::<Vec<_>>(),
        });
        if self.ephemeral {
            cfg["ephemeral"] = serde_json::json!(true);
        }
        if self.schema.is_some() {
            cfg["schema"] = serde_json::json!("schema.olv");
        }
        cfg
    }

    fn put_files(&self) -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let id = self.id.as_deref().ok_or_else(|| io("copy", "not started"))?;
        let tmp = std::env::temp_dir().join(format!("oliviadb-test-files-{}", random_hex(6)));
        std::fs::create_dir_all(&tmp).map_err(|e| io("temporary directory", e))?;
        let r = (|| -> Result<()> {
            std::fs::write(tmp.join("config.json"), self.config_json().to_string()).map_err(|e| io("config", e))?;
            if let Some(s) = &self.schema {
                std::fs::copy(s, tmp.join("schema.olv")).map_err(|e| io(&format!("schema {}", s.display()), e))?;
            }
            for e in std::fs::read_dir(&tmp).map_err(|e| io("copy", e))?.flatten() {
                std::fs::set_permissions(e.path(), std::fs::Permissions::from_mode(0o644)).map_err(|e| io("copy", e))?;
            }
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).map_err(|e| io("copy", e))?;
            docker_ok(&["cp", &format!("{}/.", tmp.display()), &format!("{id}:/data")]).map(|_| ())
        })();
        let _ = std::fs::remove_dir_all(&tmp);
        r
    }

    /// Starts the container and waits until the server is ready.
    pub fn start(&mut self) -> Result<()> {
        if self.keys.is_empty() {
            return Err(io("start", "give at least one key with add_key"));
        }
        if self.id.is_some() {
            return Ok(());
        }
        self.check_placement()?;
        if let Some((h, n)) = self.ports {
            self.http_port = h;
            self.native_port = n;
        } else {
            let (from, to) = self.port_range;
            self.http_port = free_port(from, u32::from(to), 0, "OliviaDbContainer")?;
            self.native_port = free_port(from, u32::from(to), self.http_port, "OliviaDbContainer")?;
        }
        let args = self.create_args();
        let id = docker_ok(&args.iter().map(String::as_str).collect::<Vec<_>>())?;
        self.id = Some(id.clone());
        let r = (|| -> Result<()> {
            self.put_files()?;
            docker_ok(&["start", &id])?;
            self.wait()?;
            if self.ephemeral && !self.logs().contains("EPHEMERAL mode") {
                return Err(io("ephemeral", format!("the server did not start in its ephemeral mode (it needs OliviaDB 0.6.0 or newer):\n{}", self.logs())));
            }
            let dir = std::env::temp_dir().join(format!("oliviadb-test-{}", random_hex(6)));
            std::fs::create_dir_all(&dir).map_err(|e| io("temporary directory", e))?;
            self.dir = Some(dir.clone());
            docker_ok(&["cp", &format!("{id}:/data/tls/server.pem"), &dir.join("ca.pem").to_string_lossy()])?;
            Ok(())
        })();
        if r.is_err() {
            self.stop();
        }
        r
    }

    fn wait(&self) -> Result<()> {
        let id = self.id.as_deref().ok_or_else(|| io("wait", "not started"))?;
        let deadline = Instant::now() + self.startup_timeout;
        // The server's own probe (GET /readyz over TLS on the container's loopback; the core image holds
        // no curl). An image of an earlier release has no `--health` (the server then exits 2 on the
        // missing `--config`) and has curl: the second command asks the same endpoint.
        let probe = format!("oliviadb-server --health 127.0.0.1:{HTTP_PORT} || curl -fsk https://127.0.0.1:{HTTP_PORT}/readyz");
        while Instant::now() < deadline {
            if docker(&["exec", id, "sh", "-c", &probe]).map(|o| o.status.success()).unwrap_or(false) {
                return Ok(());
            }
            let state = docker(&["inspect", "-f", "{{.State.Running}}", id])?;
            if String::from_utf8_lossy(&state.stdout).trim() != "true" {
                return Err(io("start", format!("OliviaDB exited at start:\n{}", self.logs())));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Err(io("start", format!("OliviaDB not ready after {:?}:\n{}", self.startup_timeout, self.logs())))
    }

    /// Stops the server, replaces the schema (`path`; a different file) and starts it on the same
    /// data directory, ports and keys; returns when it is ready.
    pub fn restart_with(&mut self, schema: impl AsRef<Path>) -> Result<()> {
        if self.ephemeral {
            return Err(io(
                "restart_with",
                "an ephemeral container forgets its data at a restart; use a container without ephemeral() to test a schema's evolution",
            ));
        }
        let id = self.id.clone().ok_or_else(|| io("restart_with", "the container is not started"))?;
        self.schema = Some(schema.as_ref().to_path_buf());
        docker_ok(&["stop", "-t", "10", &id])?;
        self.put_files()?;
        docker_ok(&["start", &id])?;
        self.wait()
    }

    /// Removes the container and the temporary files. Also done when the value is dropped.
    pub fn stop(&mut self) {
        if let Some(id) = self.id.take() {
            let _ = docker(&["rm", "-f", "-v", &id]);
        }
        if let Some(d) = self.dir.take() {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// The server's certificate (PEM): the trust anchor of [`http`](Self::http) and
    /// [`connect`](Self::connect).
    pub fn ca_file(&self) -> Result<PathBuf> {
        self.dir.as_ref().map(|d| d.join("ca.pem")).ok_or_else(|| io("ca_file", "the container is not started"))
    }

    /// The network API's base URL.
    pub fn http_url(&self) -> String {
        format!("https://localhost:{}", self.http_port)
    }

    /// The native protocol's port on this host.
    pub fn native_port(&self) -> u16 {
        self.native_port
    }

    /// An HTTP client of a principal, trusting the container's certificate.
    #[cfg(feature = "http")]
    pub fn http(&self, principal: &str) -> Result<crate::Client> {
        crate::Client::builder([self.http_url()]).api_key(self.key(principal)?).ca_file(self.ca_file()?)?.build()
    }

    /// A native connection of a principal over TLS, trusting the container's certificate.
    #[cfg(feature = "tls")]
    pub fn connect(&self, principal: &str) -> Result<crate::native::Native> {
        let tls = crate::native::TlsOptions { ca_file: Some(self.ca_file()?), server_name: Some("localhost".into()) };
        crate::native::Native::connect_tls(&format!("localhost:{}", self.native_port), &tls, "token", self.key(principal)?)
    }

    /// Seeds an NDJSON fixture (a file) as `principal`; see [`load_ndjson`]. Returns the operations applied.
    #[cfg(feature = "http")]
    pub fn load_ndjson(&self, principal: &str, fixture: impl AsRef<Path>, batch_size: usize) -> Result<usize> {
        load_ndjson(&self.http(principal)?, &read_fixture(fixture.as_ref())?, batch_size)
    }

    /// A session of a brand-new tenant (`test-1`, `test-2`, ...) for one test, without a new key
    /// in the configuration or a restart: a bearer JWT signed by the container's own test key
    /// (the server trusts it through its `jwt` configuration). Attribute names beyond those of
    /// `add_key_with` must be declared with [`jwt_attr_claims`](Self::jwt_attr_claims) before `start`.
    pub fn fresh_tenant(&self, principal: &str, attrs: &[(&str, &str)], profiles: &[&str]) -> Result<TenantSession<'_>> {
        let n = self.fresh.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        self.tenant_session(&format!("test-{n}"), principal, attrs, profiles)
    }

    /// A session of a named tenant (a bearer JWT; see [`fresh_tenant`](Self::fresh_tenant)).
    pub fn tenant_session(&self, tenant: &str, principal: &str, attrs: &[(&str, &str)], profiles: &[&str]) -> Result<TenantSession<'_>> {
        let token = self.mint(tenant, principal, attrs, profiles)?;
        Ok(TenantSession { container: self, tenant: tenant.to_string(), principal: principal.to_string(), token })
    }

    fn mint(&self, tenant: &str, principal: &str, attrs: &[(&str, &str)], profiles: &[&str]) -> Result<String> {
        use std::io::Write;
        let id = self.id.as_deref().ok_or_else(|| io("fresh_tenant", "the container is not started"))?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let scope: Vec<String> = profiles.iter().map(|p| if p.starts_with("oliviadb.") { p.to_string() } else { format!("oliviadb.{p}") }).collect();
        let mut claims = serde_json::json!({
            "iss": JWT_ISSUER, "aud": JWT_AUDIENCE, "sub": principal, JWT_TENANT_CLAIM: tenant,
            "iat": now, "exp": now + 3600, "scope": scope.join(" "),
        });
        for (k, v) in attrs {
            if claims.get(*k).is_none() {
                claims[*k] = serde_json::json!(v);
            }
        }
        let header = serde_json::json!({"alg": "ES256", "typ": "JWT", "kid": JWT_KID});
        let signing = format!("{}.{}", base64url(header.to_string().as_bytes()), base64url(claims.to_string().as_bytes()));
        // The key never leaves the container: it signs there (a DER ECDSA signature).
        let mut child = Command::new("docker")
            .args(["exec", "-i", id, "openssl", "dgst", "-sha256", "-sign", "/data/jwt.pem"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| io("the docker command", e))?;
        child.stdin.take().ok_or_else(|| io("sign", "no stdin"))?.write_all(signing.as_bytes()).map_err(|e| io("sign", e))?;
        let out = child.wait_with_output().map_err(|e| io("sign", e))?;
        if !out.status.success() {
            return Err(io("sign", String::from_utf8_lossy(&out.stderr).trim()));
        }
        let raw = der_to_p1363(&out.stdout).ok_or_else(|| io("sign", "not a DER ECDSA signature"))?;
        Ok(format!("{signing}.{}", base64url(&raw)))
    }

    /// Runs `oliviadb ARGS...` in the container.
    pub fn cli(&self, args: &[&str]) -> Result<CliOutput> {
        let id = self.id.as_deref().ok_or_else(|| io("cli", "the container is not started"))?;
        let mut a = vec!["exec", id, "oliviadb"];
        a.extend_from_slice(args);
        let o = docker(&a)?;
        Ok(CliOutput {
            success: o.status.success(),
            code: o.status.code(),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        })
    }

    /// The Docker container's id once started (for `docker` commands of your own).
    pub fn container_id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    /// The last 50 lines of the server's log.
    pub fn logs(&self) -> String {
        let Some(id) = self.id.as_deref() else { return String::new() };
        docker(&["logs", "--tail", "50", id])
            .map(|o| format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
            .unwrap_or_default()
    }
}

/// A tenant of its own, authenticated by a bearer JWT of the container's test issuer.
pub struct TenantSession<'a> {
    container: &'a OliviaDbContainer,
    tenant: String,
    principal: String,
    token: String,
}

impl TenantSession<'_> {
    /// Returns the isolated tenant name for this test session.
    pub fn tenant(&self) -> &str {
        &self.tenant
    }

    /// Returns the principal name authenticated by this session's JWT.
    pub fn principal(&self) -> &str {
        &self.principal
    }

    /// The bearer JWT.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// An HTTP client of this tenant, trusting the container's certificate.
    #[cfg(feature = "http")]
    pub fn http(&self) -> Result<crate::Client> {
        crate::Client::builder([self.container.http_url()]).token(&self.token).ca_file(self.container.ca_file()?)?.build()
    }

    /// A native connection of this tenant over TLS.
    #[cfg(feature = "tls")]
    pub fn connect(&self) -> Result<crate::native::Native> {
        let tls = crate::native::TlsOptions { ca_file: Some(self.container.ca_file()?), server_name: Some("localhost".into()) };
        crate::native::Native::connect_tls(&format!("localhost:{}", self.container.native_port), &tls, "bearer", &self.token)
    }

    /// Seeds an NDJSON fixture (a file) into this tenant; see [`load_ndjson`].
    #[cfg(feature = "http")]
    pub fn load_ndjson(&self, fixture: impl AsRef<Path>, batch_size: usize) -> Result<usize> {
        load_ndjson(&self.http()?, &read_fixture(fixture.as_ref())?, batch_size)
    }
}

fn read_fixture(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).map_err(|e| io(&format!("fixture {}", path.display()), e))
}

/// Base64 without padding, URL-safe alphabet (RFC 4648 section 5), as a JWT writes its parts.
fn base64url(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..=c.len() {
            out.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

/// An ECDSA signature as DER (a SEQUENCE of two INTEGERs, what `openssl dgst -sign` writes) in
/// the fixed 64-byte r || s form a JWT carries (RFC 7518 section 3.4).
fn der_to_p1363(der: &[u8]) -> Option<Vec<u8>> {
    fn len(d: &[u8], at: usize) -> Option<(usize, usize)> {
        let n = *d.get(at)?;
        if n < 0x80 {
            return Some((n as usize, at + 1));
        }
        let k = (n & 0x7f) as usize;
        let mut v = 0usize;
        for b in d.get(at + 1..at + 1 + k)? {
            v = (v << 8) | *b as usize;
        }
        Some((v, at + 1 + k))
    }
    if *der.first()? != 0x30 {
        return None;
    }
    let (_, mut at) = len(der, 1)?;
    let mut out = Vec::with_capacity(64);
    for _ in 0..2 {
        if *der.get(at)? != 0x02 {
            return None;
        }
        let (n, start) = len(der, at + 1)?;
        let mut int = der.get(start..start + n)?;
        while int.len() > 32 && int[0] == 0 {
            int = &int[1..];
        }
        if int.len() > 32 {
            return None;
        }
        out.extend(std::iter::repeat_n(0u8, 32 - int.len()));
        out.extend_from_slice(int);
        at = start + n;
    }
    Some(out)
}

/// The operations of an NDJSON fixture with their line numbers: one JSON object per line; blank
/// lines and lines that start with `#` are skipped.
pub fn ndjson_operations(text: &str) -> Result<Vec<(usize, serde_json::Value)>> {
    let mut ops = vec![];
    for (i, raw) in text.lines().enumerate() {
        let t = raw.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let op: serde_json::Value = serde_json::from_str(t).map_err(|e| io(&format!("fixture line {}", i + 1), e))?;
        if !op.is_object() {
            return Err(io(&format!("fixture line {}", i + 1), "an operation must be a JSON object"));
        }
        ops.push((i + 1, op));
    }
    Ok(ops)
}

/// Seeds NDJSON text through `POST /v1/txn`, one atomic transaction per `batch_size` operations
/// ([`DEFAULT_BATCH_SIZE`] is the server's default `txn scope cross` bound), so the data passes
/// the schema's checks and the profile's grants as production writes do. A refused batch applies
/// none of its operations and the error names its first line. Under `txn scope aggregate` a
/// transaction may write one aggregate record only: a batch of several roots is refused (403,
/// nothing applied) and is then sent as one transaction for each run of the same root. Returns the
/// operations applied.
#[cfg(feature = "http")]
pub fn load_ndjson(client: &crate::Client, ndjson: &str, batch_size: usize) -> Result<usize> {
    if batch_size < 1 {
        return Err(io("load_ndjson", "batch_size must be at least 1"));
    }
    let ops = ndjson_operations(ndjson)?;
    // The default `txn scope aggregate` refuses a transaction that writes two aggregate records
    // (403, nothing applied): a batch of several roots is then sent as one transaction for each run
    // of the same root, and later batches are cut that way at once (OliviaDB/oliviadb#269).
    let paths: Vec<&str> = ops.iter().map(|(_, o)| o["path"].as_str().unwrap_or("")).collect();
    let by_root = std::sync::atomic::AtomicBool::new(false);
    let mut start = 0;
    while start < ops.len() {
        let end = (start + batch_size).min(ops.len());
        let mut batch = crate::dsl::RootBatch::new(&paths, start..end, &by_root, true);
        while let Some(r) = batch.next_tx() {
            let body = serde_json::json!({"ops": ops[r.clone()].iter().map(|(_, o)| o).collect::<Vec<_>>()});
            let res = crate::typed::call::<_, serde_json::Value>(client, "POST", "/v1/txn", Some(body)).map(|_| ());
            batch.done(r, res, &by_root);
        }
        for (r, res) in batch.out {
            if let Some(Err(e)) = res {
                return Err(io(&format!("fixture lines from {}", ops[r.start].0), e));
            }
        }
        start = end;
    }
    Ok(ops.len())
}

impl Drop for OliviaDbContainer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// An `oliviadb-server` process in its ephemeral mode, for tests on a machine without Docker or
/// where the Docker daemon is the slow part (OliviaDB/oliviadb#119): the store is a temporary
/// directory (nothing is synced), the server is ready in a fraction of a second, and
/// [`stop`](Self::stop) (or dropping the value) stops it and removes the directory. It has the
/// connection side of [`OliviaDbContainer`] ([`http`](Self::http), [`connect`](Self::connect),
/// [`ca_file`](Self::ca_file), [`key`](Self::key)) for one tenant (`test`) and one principal. The
/// binary is the one given to [`new`](Self::new) or the file named by `OLIVIADB_SERVER_BIN`
/// ([`from_env`](Self::from_env)); `openssl` on the path makes the test certificate.
///
/// ```no_run
/// use oliviadb::testing::OliviaDbServer;
///
/// # fn main() -> oliviadb::Result<()> {
/// let mut srv = OliviaDbServer::from_env()?.name("ledger-it-1").port_range(21100, 21200).schema("bank.olv").start()?;
/// let http = srv.http()?;
/// srv.stop();
/// # let _ = http; Ok(()) }
/// ```
pub struct OliviaDbServer {
    binary: PathBuf,
    schema: Option<PathBuf>,
    name: String,
    port_range: (u16, u16),
    principal: String,
    scopes: Vec<String>,
    ready_timeout: Duration,
    key: String,
    dir: Option<PathBuf>,
    child: Option<std::process::Child>,
    http_port: u16,
    native_port: u16,
}

impl OliviaDbServer {
    /// A server that runs `binary` (the `oliviadb-server` file) once started.
    pub fn new(binary: impl AsRef<Path>) -> Self {
        OliviaDbServer {
            binary: binary.as_ref().to_path_buf(),
            schema: None,
            name: "oliviadb-test".into(),
            port_range: (20000, 29999),
            principal: "tester".into(),
            scopes: vec!["read".into(), "write".into()],
            ready_timeout: Duration::from_secs(20),
            key: format!("olv-test-{}", random_hex(18)),
            dir: None,
            child: None,
            http_port: 0,
            native_port: 0,
        }
    }

    /// As [`new`](Self::new) with the file named by the environment variable `OLIVIADB_SERVER_BIN`.
    pub fn from_env() -> Result<Self> {
        match std::env::var("OLIVIADB_SERVER_BIN") {
            Ok(v) if !v.is_empty() => Ok(Self::new(v)),
            _ => Err(sio("binary", "give the oliviadb-server file to new() or set OLIVIADB_SERVER_BIN")),
        }
    }

    /// The schema (`.olv` file) the server loads.
    pub fn schema(mut self, path: impl AsRef<Path>) -> Self {
        self.schema = Some(path.as_ref().to_path_buf());
        self
    }

    /// Names the temporary directory, for a CI that tells its servers apart.
    pub fn name(mut self, name: &str) -> Self {
        self.name = name.to_string();
        self
    }

    /// Picks both ports at random from `from` to `to`, both included (free when picked), instead of
    /// 20000-29999: `port_range(18596, 18597)` is a range of exactly two ports.
    pub fn port_range(mut self, from: u16, to: u16) -> Self {
        self.port_range = (from, to);
        self
    }

    /// The principal of the key: for a typed schema, the service its profile is written for
    /// (default `tester`).
    pub fn principal(mut self, principal: &str) -> Self {
        self.principal = principal.to_string();
        self
    }

    /// The scopes of the key (default `read` and `write`; also `admin`).
    pub fn scopes(mut self, scopes: &[&str]) -> Self {
        self.scopes = scopes.iter().map(|s| s.to_string()).collect();
        self
    }

    /// How long [`start`](Self::start) waits for both ports (default 20 s).
    pub fn ready_timeout(mut self, d: Duration) -> Self {
        self.ready_timeout = d;
        self
    }

    /// The configuration file: the ephemeral store, one key (as a digest) of the tenant `test`.
    pub fn config_json(&self) -> serde_json::Value {
        let mut cfg = serde_json::json!({
            "listen": format!("127.0.0.1:{}", self.http_port),
            "dir": ":memory:",
            "ephemeral": true,
            "native_listen": format!("127.0.0.1:{}", self.native_port),
            "tls": {"cert": "server.pem", "key": "server.key"},
            "api_keys": [{
                "sha256": sha256_hex(self.key.as_bytes()),
                "tenant": "test",
                "principal": self.principal,
                "scopes": self.scopes,
                "attrs": {},
            }],
        });
        if self.schema.is_some() {
            cfg["schema"] = "schema.olv".into();
        }
        cfg
    }

    fn check(&self) -> Result<()> {
        let (a, b) = self.port_range;
        if a < 1 || a >= b {
            return Err(sio("port_range", format!("{a}-{b} (both bounds included): need 1 <= from < to")));
        }
        if self.name.is_empty() || !self.name.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c)) {
            return Err(sio("name", format!("{:?}: letters, digits, '_', '.' and '-' only", self.name)));
        }
        Ok(())
    }

    /// Starts the server and waits until both ports answer; a failed start leaves no directory.
    pub fn start(mut self) -> Result<Self> {
        self.check()?;
        // A port can be taken between its choice here and the server's bind: then other ports, three
        // times in all. A range of two ports leaves no other choice.
        let (from, to) = self.port_range;
        let mut attempt = 1;
        loop {
            let dir = std::env::temp_dir().join(format!("{}-{}", self.name, random_hex(6)));
            std::fs::create_dir_all(&dir).map_err(|e| sio("directory", e))?;
            self.dir = Some(dir.clone());
            let Err(e) = self.launch(&dir) else { return Ok(self) };
            self.stop();
            if !e.to_string().contains("Address already in use") {
                return Err(e);
            }
            if to - from == 1 {
                return Err(sio("port_range", format!("a port of the range {from}-{to} you gave is in use: {e}")));
            }
            if attempt == 3 {
                return Err(e);
            }
            attempt += 1;
        }
    }

    fn launch(&mut self, dir: &Path) -> Result<()> {
        // The server's range includes its upper bound (OliviaDB/oliviadb#571): `[from, to + 1)`.
        let (from, upper) = (self.port_range.0, u32::from(self.port_range.1) + 1);
        self.http_port = free_port(from, upper, 0, "OliviaDbServer")?;
        self.native_port = free_port(from, upper, self.http_port, "OliviaDbServer")?;
        let ssl = Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:P-256",
                "-nodes",
                "-days",
                "2",
                "-subj",
                "/CN=localhost",
                "-addext",
                "subjectAltName=DNS:localhost,IP:127.0.0.1",
                "-addext",
                "basicConstraints=critical,CA:FALSE",
                "-keyout",
                "server.key",
                "-out",
                "server.pem",
            ])
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| sio("openssl", e))?;
        if !ssl.success() {
            return Err(sio("openssl", "did not make the certificate"));
        }
        if let Some(s) = &self.schema {
            std::fs::copy(s, dir.join("schema.olv")).map_err(|e| sio("schema", format!("{}: {e}", s.display())))?;
        }
        std::fs::write(dir.join("config.json"), self.config_json().to_string()).map_err(|e| sio("config", e))?;
        let log = std::fs::File::create(dir.join("server.log")).map_err(|e| sio("log", e))?;
        let err = log.try_clone().map_err(|e| sio("log", e))?;
        let child = Command::new(&self.binary)
            .args(["--config", "config.json"])
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(err)
            .spawn()
            .map_err(|e| sio("the server binary", format!("{}: {e}", self.binary.display())))?;
        self.child = Some(child);
        let end = Instant::now() + self.ready_timeout;
        let log_text = || std::fs::read_to_string(dir.join("server.log")).unwrap_or_else(|_| "(no log)".into());
        loop {
            if let Some(st) = self.child.as_mut().and_then(|c| c.try_wait().ok().flatten()) {
                return Err(sio("start", format!("the server ended with {st}:\n{}", log_text())));
            }
            // The server's own line too: an open port may be another process's, ours not yet ended.
            let listening = log_text().contains(&format!("listening on 127.0.0.1:{} ", self.http_port));
            if listening && port_open(self.http_port) && port_open(self.native_port) {
                if !log_text().contains("EPHEMERAL mode") {
                    return Err(sio("start", format!("the server did not start in its ephemeral mode (it needs OliviaDB 0.6.0 or newer):\n{}", log_text())));
                }
                return Ok(());
            }
            if Instant::now() > end {
                return Err(sio("start", format!("not listening after {} s:\n{}", self.ready_timeout.as_secs_f64(), log_text())));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Stops the server and removes its directory; safe to call twice.
    pub fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            terminate(&mut c);
        }
        if let Some(d) = self.dir.take() {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// The API key of the principal.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The server's certificate (PEM): the trust anchor of [`http`](Self::http) and [`connect`](Self::connect).
    pub fn ca_file(&self) -> Result<PathBuf> {
        self.dir.as_ref().map(|d| d.join("server.pem")).ok_or_else(|| sio("ca_file", "the server is not started"))
    }

    /// The network API's base URL.
    pub fn http_url(&self) -> String {
        format!("https://localhost:{}", self.http_port)
    }

    /// The native protocol's port on this host.
    pub fn native_port(&self) -> u16 {
        self.native_port
    }

    /// An HTTP client of the principal, trusting the server's certificate.
    #[cfg(feature = "http")]
    pub fn http(&self) -> Result<crate::Client> {
        crate::Client::builder([self.http_url()]).api_key(self.key()).ca_file(self.ca_file()?)?.build()
    }

    /// A native connection of the principal over TLS, trusting the server's certificate.
    #[cfg(feature = "tls")]
    pub fn connect(&self) -> Result<crate::native::Native> {
        let tls = crate::native::TlsOptions { ca_file: Some(self.ca_file()?), server_name: Some("localhost".into()) };
        crate::native::Native::connect_tls(&format!("localhost:{}", self.native_port), &tls, "token", self.key())
    }
}

impl Drop for OliviaDbServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Ends the server the way a service manager does: SIGTERM first, so that the server removes its own
/// ephemeral directory (with its `master.key`) from the temporary directory; after 10 s, or where there
/// is no SIGTERM, a kill (OliviaDB/oliviadb#571: a kill leaves `oliviadb-ephemeral-<pid>-<hex>` behind).
fn terminate(c: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let asked = Command::new("kill").arg("-TERM").arg(c.id().to_string()).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        if asked.map(|s| s.success()).unwrap_or(false) {
            let end = Instant::now() + Duration::from_secs(10);
            while Instant::now() < end {
                if matches!(c.try_wait(), Ok(Some(_))) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
    let _ = c.kill();
    let _ = c.wait();
}

fn sio(what: &str, e: impl std::fmt::Display) -> Error {
    Error::Config(format!("OliviaDbServer: {what}: {e}"))
}

fn port_open(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(&std::net::SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(200)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    // OliviaDB/oliviadb#119: the host ports and the Docker name reach `docker create` (Docker CLI
    // reference, `docker container create`: `--name`, `-p host:container`); no Docker needed.
    #[test]
    fn the_ports_and_the_name_reach_docker_create() {
        let plain = OliviaDbContainer::new("img");
        assert!(!plain.create_args().contains(&"--name".to_string()));
        let mut db = OliviaDbContainer::new("img").ports(21100, 21101).name("ledger-it-1");
        db.check_placement().unwrap();
        (db.http_port, db.native_port) = db.ports.unwrap();
        let args = db.create_args();
        let at = args.iter().position(|a| a == "--name").unwrap();
        assert_eq!(args[at + 1], "ledger-it-1");
        assert!(args.contains(&"127.0.0.1:21100:8443".to_string()) && args.contains(&"127.0.0.1:21101:7655".to_string()), "{args:?}");
    }

    #[test]
    fn both_host_ports_come_from_the_given_range() {
        for _ in 0..20 {
            let (from, to) = (21100u16, 21200u32);
            let h = free_port(from, to, 0, "OliviaDbContainer").unwrap();
            let n = free_port(from, to, h, "OliviaDbContainer").unwrap();
            assert!((from..to as u16).contains(&h) && (from..to as u16).contains(&n) && h != n);
        }
    }

    // OliviaDB/oliviadb#571: a server that is stopped gets SIGTERM first and so can remove what it wrote
    // (the stub removes a directory in its TERM trap, as the real server does), and the upper bound of
    // the server's range is a candidate.
    #[cfg(unix)]
    #[test]
    fn stop_asks_the_server_to_end_before_it_kills_it() {
        let dir = std::env::temp_dir().join(format!("olv-stub-{}", random_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let script = format!("trap 'rm -rf {0}/leftover; exit 0' TERM; mkdir -p {0}/leftover; while :; do sleep 0.05; done", dir.display());
        let child = Command::new("sh").arg("-c").arg(script).spawn().unwrap();
        for _ in 0..200 {
            if dir.join("leftover").exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(dir.join("leftover").exists(), "the stub is running");
        let mut srv = OliviaDbServer::new("unused");
        srv.child = Some(child);
        srv.stop();
        assert!(!dir.join("leftover").exists(), "SIGTERM ran the stub's clean-up");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // The 0.6 names (core docs/identity-access.md): the key's scopes are `scopes` (read, write, admin); `profiles`
    // and `memory` are deprecated aliases that the helpers no longer write (OliviaDB/oliviadb#571).
    #[test]
    fn the_servers_key_is_written_with_scopes_and_the_ready_wait_is_an_option() {
        let cfg = OliviaDbServer::new("unused").config_json();
        assert_eq!(cfg["api_keys"][0]["scopes"], serde_json::json!(["read", "write"]));
        assert!(cfg["api_keys"][0].get("profiles").is_none());
        let cfg = OliviaDbServer::new("unused").scopes(&["read"]).config_json();
        assert_eq!(cfg["api_keys"][0]["scopes"], serde_json::json!(["read"]));
        assert_eq!(OliviaDbServer::new("unused").ready_timeout, Duration::from_secs(20));
        assert_eq!(OliviaDbServer::new("unused").ready_timeout(Duration::from_secs(90)).ready_timeout, Duration::from_secs(90));
        let mut db = OliviaDbContainer::new("img");
        db.add_key("a").unwrap();
        db.add_key_with("b", &[], &["read", "write", "admin"]).unwrap();
        let keys = db.config_json()["api_keys"].clone();
        assert_eq!(keys[0]["scopes"], serde_json::json!(["read", "write"]));
        assert_eq!(keys[1]["scopes"], serde_json::json!(["read", "write", "admin"]));
        assert!(keys[0].get("profiles").is_none());
    }

    #[test]
    fn the_upper_bound_of_the_servers_range_is_a_candidate() {
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let q = l.local_addr().unwrap().port();
        drop(l);
        // a one-port range [q, q] is `[q, q + 1)` for free_port
        assert_eq!(free_port(q, u32::from(q) + 1, 0, "OliviaDbServer").unwrap(), q);
    }

    #[test]
    fn bad_ports_ranges_and_names_are_refused_at_start() {
        for db in [
            OliviaDbContainer::new("img").ports(0, 1),
            OliviaDbContainer::new("img").ports(8000, 8000),
            OliviaDbContainer::new("img").port_range(21100, 21101),
            OliviaDbContainer::new("img").name("/bad name"),
        ] {
            assert!(db.check_placement().is_err());
        }
        let mut db = OliviaDbContainer::new("img").name("/bad name");
        db.add_key("a").unwrap();
        assert!(db.start().is_err(), "start refuses before it runs docker");
    }

    // FIPS 180-4 / NIST CSRC examples: SHA-256("abc"), SHA-256("") and the 448-bit message.
    #[test]
    fn sha256_matches_the_standard() {
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"), "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");
    }

    // RFC 4648 section 10 test vectors, with the URL-safe alphabet and no padding (section 5).
    #[test]
    fn base64url_matches_the_rfc_vectors() {
        assert_eq!(base64url(b""), "");
        assert_eq!(base64url(b"f"), "Zg");
        assert_eq!(base64url(b"fo"), "Zm8");
        assert_eq!(base64url(b"foo"), "Zm9v");
        assert_eq!(base64url(b"foob"), "Zm9vYg");
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
    }

    // RFC 7518 section 3.4: r and s are 32 octets each; DER's INTEGER has a sign byte for r >= 2^255.
    #[test]
    fn a_der_signature_becomes_the_fixed_form_of_a_jwt() {
        let mut r = vec![0u8, 0x80];
        r.extend([0u8; 31]);
        let mut der = vec![0x30, (2 + r.len() + 3) as u8, 0x02, r.len() as u8];
        der.extend(&r);
        der.extend([0x02, 0x01, 0x01]);
        let raw = der_to_p1363(&der).unwrap();
        let mut want = vec![0x80u8];
        want.extend([0u8; 62]);
        want.push(1);
        assert_eq!(raw, want);
        assert!(der_to_p1363(&[0x31, 0]).is_none());
    }

    #[test]
    fn ndjson_skips_blank_and_comment_lines_and_names_a_bad_line() {
        let t = "# seed\n\n{\"op\":\"insert\",\"path\":\"Shelf/a\"}\n  \n{\"op\":\"insert\",\"path\":\"Shelf/b\"}\n";
        assert_eq!(ndjson_operations(t).unwrap().iter().map(|o| o.0).collect::<Vec<_>>(), vec![3, 5]);
        assert!(ndjson_operations("{\"a\":1}\n{oops\n").unwrap_err().to_string().contains("line 2"));
        assert!(ndjson_operations("[1]\n").unwrap_err().to_string().contains("object"));
    }

    #[test]
    fn the_configuration_trusts_the_test_issuer_and_forwards_the_attributes() {
        let mut db = OliviaDbContainer::new("img");
        db.add_key_with("support", &[("branch", "B1")], &["read"]).unwrap();
        db.jwt_attr_claims(&["region"]).unwrap();
        let jwt = &db.config_json()["jwt"];
        assert_eq!(jwt["issuer"], "oliviadb-test");
        assert_eq!(jwt["jwks_file"], "jwks.json");
        assert_eq!(jwt["attr_claims"], serde_json::json!({"branch": "branch", "region": "region"}));
    }

    #[test]
    fn a_key_is_needed_not_given_twice_and_the_configuration_has_digests() {
        let mut db = OliviaDbContainer::new("img").schema("x.olv");
        assert!(db.start().is_err(), "no key");
        let k = db.add_key("teller").unwrap();
        assert!(db.add_key("teller").is_err());
        db.add_key_with("support", &[("branch", "B1")], &["read"]).unwrap();
        let cfg = db.config_json().to_string();
        assert!(!cfg.contains(&k), "the configuration holds digests, not keys");
        assert!(cfg.contains(&sha256_hex(k.as_bytes())) && cfg.contains("B1") && cfg.contains("schema.olv"));
        assert_eq!(db.key("support").unwrap().len(), k.len());
        assert!(db.key("nobody").is_err());
    }

    // OliviaDB/oliviadb#119: the process harness; no server needed for these.
    #[test]
    fn the_server_configuration_is_ephemeral_with_the_digest_of_the_key() {
        let mut srv = OliviaDbServer::new("bin").principal("sdk-agent").schema("x.olv");
        (srv.http_port, srv.native_port) = (21100, 21101);
        let cfg = srv.config_json();
        assert_eq!((cfg["dir"].as_str(), cfg["ephemeral"].as_bool()), (Some(":memory:"), Some(true)));
        assert!(!cfg.to_string().contains(srv.key()));
        assert_eq!(cfg["api_keys"][0]["principal"], "sdk-agent");
        assert_eq!(cfg["schema"], "schema.olv");
        assert_eq!(OliviaDbServer::new("bin").config_json()["api_keys"][0]["principal"], "tester");
    }

    #[test]
    fn bad_ranges_names_and_a_missing_binary_are_refused_and_leave_no_directory() {
        assert!(OliviaDbServer::new("bin").port_range(30, 20).start().is_err());
        assert!(OliviaDbServer::new("bin").name("/bad name").start().is_err());
        let before =
            |n: &str| std::fs::read_dir(std::env::temp_dir()).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with(n)).count();
        let n = before("olv-missing-");
        let e = OliviaDbServer::new("/nonexistent/oliviadb-server").name("olv-missing").start().err().unwrap();
        assert!(e.to_string().contains("OliviaDbServer"), "{e}");
        assert_eq!(before("olv-missing-"), n);
    }
}
