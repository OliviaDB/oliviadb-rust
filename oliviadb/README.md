<!-- SPDX-License-Identifier: Apache-2.0 -->
# oliviadb

The Rust client of [OliviaDB](https://olivia-db.com/)'s network API: agent memory
(remember, recall), agent state, native aggregates (reads, listings, transactions, lookups),
change streams, with failover across the nodes of a high-availability pair; and the runtime of
the typed clients `oliviadb schema client --lang rust` generates. Blocking, on `ureq` with
rustls.

## Install

```sh
cargo add oliviadb
```

## Example

A server from the core image (`docker run -d -p 8443:8443 -v oliviadb-data:/data
ghcr.io/oliviadb/oliviadb`), its API key in `OLIVIADB_API_KEY` and its certificate in
`oliviadb-ca.pem` (`docker cp <container>:/data/tls/server.pem oliviadb-ca.pem`):

```rust
use oliviadb::Client;
use oliviadb::memory::{Fact, Recall, Remember};

fn main() -> oliviadb::Result<()> {
    let db = Client::builder(["https://localhost:8443"])
        .api_key(&std::env::var("OLIVIADB_API_KEY").expect("OLIVIADB_API_KEY"))
        .ca_file("oliviadb-ca.pem")?
        .build()?;
    db.remember(&Remember {
        thread: "t1".into(),
        step_id: "ann-1".into(),
        text: "Ann works at Acme.".into(),
        facts: vec![Fact { entity: "Ann".into(), attr: "employer".into(), value: "Acme".into() }],
        ..Default::default()
    })?;
    let pack = db.recall(&Recall { query: "Where does Ann work?".into(), budget: Some(300), ..Default::default() })?;
    println!("{}", pack["text"].as_str().unwrap_or_default());
    Ok(())
}
```

Requests are sent again only when that cannot apply them twice (the network API's
`retryable`); `Error::outcome_unknown()` says a write may or may not be in.

## Async code

Everything above blocks the calling thread. In a tokio application use the feature `async`
(`cargo add oliviadb --features async`): `AsyncDb` wraps the typed `Db`, runs each request on
the blocking pool, and reads a listing or the change stream as a `futures_core::Stream`:

```rust
use oliviadb::aio::AsyncDb;
// db: the typed oliviadb::dsl::Db over a native connection or a Client
let adb = AsyncDb::new(db);
let account = adb.run(move |db| db.get(path).send()).await?;
let mut accounts = adb.list(Accounts);          // every page, one snapshot
while let Some(a) = accounts.next().await { let a = a?; }
```

Retry safety does not change: a write that was sent and got no answer is `OutcomeUnknown`.
Dropping the future of a request (a `timeout`, a `select!`) stops the wait, not the request: it
still runs, so read before you write again. See `oliviadb::aio`.

### Native async: `AsyncNative` (feature `async`, `async-tls` for TLS)

`AsyncDb` above keeps the typed DSL blocking. `oliviadb::native::AsyncNative` is the native
protocol itself on tokio's sockets: one connection, one reader task and one writer task, any
number of requests in flight, no thread per request.

```rust
use oliviadb::native::AsyncNative;
let n = AsyncNative::connect_tcp("localhost:7655", "token", "my-api-key").await?;
let rows = n.get("Customer/C1", &[("tree", "true")]).await?;      // the same Rows as Native
let mut changes = n.changes(&["Customer/**"], "now").await?;      // a futures_core::Stream
```

* **Cancellation.** Dropping the future of a request that waits (`tokio::time::timeout`,
  `select!`) sends CANCEL for its stream, so the server stops the work; dropping the change stream
  does the same. A write that was dropped may already have been applied: read before you write again.
* **Retries and reconnecting** are those of `Native::reconnecting` (`AsyncNative::reconnecting_tcp`):
  a request that was not sent and a read are sent again on a new connection, a write that got no
  answer is not (`Error::Io`, outcome unknown); the wait between failed connects is
  `tokio::time::sleep` (50 ms doubling to 2 s).
* **Limits.** The connect limit also bounds each write; a peer that stops reading ends the connection.
* **The typed `Db`.** `AsyncDb::native(n)` takes the typed requests over this connection: the
  transport work is on the runtime, and dropping the future of `AsyncDb::run` sends CANCEL for the
  request in flight. (The typed builders are blocking code, so each call still occupies a thread of the
  blocking pool while it waits; do not call a builder's `send()` from a runtime worker thread.)

> **Ask your agent:** "Show me my async code that calls `db.run` in a hot loop and move its reads to `AsyncNative::get`."

## Testing

With the feature `testing`, `oliviadb::testing::OliviaDbContainer` runs the server with your schema and keys in
a Docker container (the `docker` command, no other crate): `http`, `connect`, `restart_with`, `cli`,
restart-free `fresh_tenant` and NDJSON fixtures. Three ways to a server in a test (the core's
[testing page](https://olivia-db.com/testing/) has the details):

```rust
use oliviadb::testing::OliviaDbContainer;

// 1. A container: data survives restart_with(...), for tests of a schema's evolution.
let mut db = OliviaDbContainer::new("ghcr.io/oliviadb/oliviadb:0.5.5").schema("ledger.olv");
db.add_key("teller")?;
db.start()?;

// 2. An ephemeral container (server 0.5.0 or newer): the store is a temporary directory, no syncs,
//    thrown away when the server ends. restart_with is refused.
let mut fast = OliviaDbContainer::new("ghcr.io/oliviadb/oliviadb:0.5.5").schema("ledger.olv").ephemeral();
fast.add_key("teller")?;
fast.start()?;
```

Host ports are random (20000-29999) and the Docker container has no name unless you give them:
`.ports(21100, 21101)` (HTTP, native; on 127.0.0.1) or `.port_range(21100, 21200)`, and `.name("ledger-it-1")`
(`docker create --name`), before `start()`.

3. **In process:** the crate `oliviadb-embedded` runs the server's handlers for a schema in the test's own
   process (no Docker, no socket; its own tenant per test, NDJSON fixtures):

   ```toml
   [dev-dependencies]
   oliviadb-embedded = "0.5"
   ```

   ```rust
   let e = oliviadb_embedded::Embedded::open(include_str!("ledger.olv"))?;
   let s = e.fresh_tenant("svc");
   s.load_ndjson(include_str!("fixtures/accounts.ndjson"))?;
   let a = s.get("/v1/aggregates/Account/A1")?;
   ```

## Links

* Documentation: <https://docs.olivia-db.com/>
* Repository: <https://github.com/OliviaDB/oliviadb-rust>
* API documentation: <https://docs.rs/oliviadb>
* Changelog of this crate: <https://github.com/OliviaDB/oliviadb-rust/blob/main/CHANGELOG.md>
* Release notes of the server: <https://github.com/OliviaDB/oliviadb/releases>

Licence: Apache-2.0.
