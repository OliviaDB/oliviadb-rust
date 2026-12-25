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
  a request that was not sent and a read are sent again on a new connection, a write without an idempotency key that got no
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
[testing page](https://docs.olivia-db.com/latest/testing/) has the details):

```rust
use oliviadb::testing::OliviaDbContainer;

// 1. A container: data survives restart_with(...), for tests of a schema's evolution.
let mut db = OliviaDbContainer::new("ghcr.io/oliviadb/oliviadb:0.7.0").schema("ledger.olv");
db.add_key("teller")?;
db.start()?;

// 2. An ephemeral container (server 0.5.0 or newer): the store is a temporary directory, no syncs,
//    thrown away when the server ends. restart_with is refused.
let mut fast = OliviaDbContainer::new("ghcr.io/oliviadb/oliviadb:0.7.0").schema("ledger.olv").ephemeral();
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
   oliviadb-embedded = "0.7"
   ```

   ```rust
   let e = oliviadb_embedded::Embedded::open(include_str!("ledger.olv"))?;
   let s = e.fresh_tenant("svc");
   s.load_ndjson(include_str!("fixtures/accounts.ndjson"))?;
   let a = s.get("/v1/aggregates/Account/A1")?;
   ```

## Reading as of a time

<!-- The examples of this and the next sections (as of a time, idempotency keys, desc and group_by, refusals,
     conditions in the write, the start of a change stream, busy retry) run on a live server in
     tests/generated/readme_examples.rs (cargo test --test generated, with tools/test-server.sh). -->

`get`, `get_many` and `list` read at a version (`.as_of(version)`, the `version` of an earlier answer) or
at a time: `.as_of_time(SystemTime)` sends the instant as RFC 3339 in UTC to the millisecond, and the server
answers with the newest state at that time (also for a time after the last commit; the profile must say
`as_of allowed`).

```rust
use std::time::{Duration, SystemTime, UNIX_EPOCH};
let then: SystemTime = UNIX_EPOCH + Duration::from_secs(1_796_000_000);
let page = db.list(Customers).as_of_time(then).limit(50).send()?;
```

## Idempotency keys

`db.txn_keyed("pay-42", |t| ...)` (and `txn_async_keyed`) sends the transaction under a key of 1 to 255
characters; the profile must say `idempotency keep <duration>`. A repeat of the same request within that time
answers the stored result with `Written::replayed` `Some(true)` and writes nothing; the same key with another
request is 409 `idempotency-conflict`. A request that got no answer (a lost connection, a timeout) is sent
again under the key, on HTTP and on the native protocol; without a key a write is never sent again.
A custom [`Transport`] gets the request through `send_idempotent` (default: `send`, never sent again).

```rust
let w = db.txn_keyed("pay-42", |t| t.update(account, patch))?;
assert_eq!(w.replayed, Some(false));
```

## Newest first, ranges and totals per group

`db.list(c).desc().limit(20)` lists in reverse key order (`after` and `next` continue in that direction),
`.from_key(parts)` starts at these first key parts (inclusive; the lower end of a descending listing).
`db.list(c).group_by(&["kind"])` gives the counts per value of one to four fields in one read, and
`group_sum(&["kind"], Posting::AMOUNT)` the exact sums too; the pages of a big listing are merged, so a group is
never cut. A server lists `list.desc` and `list.from` in `GET /v1/capabilities`; an older one refuses the
parameter. Several comparisons on one field are one condition of `where_`.

## Refusals

`Error::refusal()` says why a write was refused, as an enum with typed members, in a transaction and outside one:

```rust
use oliviadb::Refusal;

match db.txn(|t| post(t)) {
    Ok(written) => println!("posted at {}", written.version),
    Err(e) => match e.refusal() {
        Some(Refusal::Condition { name: Some("funds"), .. }) => println!("insufficient funds"),
        Some(Refusal::Unique { index: Some("posting_by_ref"), .. }) => println!("posted already"),
        _ => return Err(e),
    },
}
```

`op_index` is the place of the operation in the transaction. `Refusal` is `#[non_exhaustive]`: add a `_` arm.
`Db::txn` does not run its closure again after a `condition-failed` (the condition would fail again).

## Conditions stated in the write

An update or delete can say what must hold, in the same transaction, with no read before it: `Guards` holds
`where` (the node as it is), `after` (the node as the update leaves it), `if_version` (refuses a lost update;
`aggregate()` also a change below the node) and `returning` (the values after the update, in `Written::values`).
`Operand` compares a field with another field of the node (`field`, `negated`, `minus`, `plus`, `coalesce`). A
refusal is a 412 that names the operation and the condition (`Refusal::Condition`, `Refusal::Stale`).

```rust
use oliviadb::dsl::{Cmp, Guards, Operand, Where};

let floor = Operand::coalesce([Operand::field("overdraft"), Operand::lit(&"0.00".to_string())])?.negated();
let g = Guards::new()
    .where_named("open", Where::default().with("status", Cmp::Eq, &"open".to_string()))
    .after_named("funds", Where::default().with("balance", Cmp::Ge, &floor))
    .returning(["balance"]);
let w = db.update_guarded(account, debit, g)?;
// a transaction: t.update_guarded(account, debit, g)?   a delete: db.delete(account).guards(g).send()?
```

## Change streams: where the stream starts

`Db::watch(..).stream()` / `stream_async()` return after the server has fixed the start of the stream, so a write
made after the call returns is on the stream. `start_position()` is that position (`None` against a server
older than 0.6) and `start_confirmed()` says whether the server acknowledged it. The same holds one level
down: `Native::changes` and `AsyncNative::changes` return after `STARTED`, and `Client::change_stream_started`
(HTTP, `change_stream_started_within` for a wait of your own) returns after the event stream's `started` event,
waiting `STARTED_WAIT` (3 s) for a server that sends none and then going on unconfirmed.

```rust
let mut stream = db.watch(Customer::any().accounts()).stream()?;   // HTTP or native
// a write made now is on the stream
while let Some(change) = stream.next() {
    publish(change?);                       // a slow loop slows the stream; nothing is dropped
    store(stream.position());
}
```

`.buffer(n)` (default 256) is the most records held for the loop (the credit over the native protocol, the
batch size over HTTP, where `.poll(..)`, 500 ms, is the wait after an empty batch). `position()` is where to
open the stream again with `.from(..)`. The stream resumes by itself after the server's `stream-paused`, a
lost connection and a busy or stopping server; `Error::position_expired()` says the changes after the
position are gone. Drop ends it and frees its slot on the server. `Db::changes(..)` of the version 2 handle
is the same call.

## Busy servers

`Native` sends a request again while the server answers 503 `busy` (no worker was free, so the request was not
run and a write is safe to send again), for 10 s by default (`BUSY_RETRY`), pausing 50 ms growing to 1 s.
`Native::busy_retry(Duration)` changes the wait; `Duration::ZERO` turns it off and the refusal is returned.

## Reading the cause of a refusal

`Error::op_index()` and `Error::reason()` (also on `Problem`) give the place of the refused operation in the
transaction (`Option<usize>`; a single write is operation 0) and the server's stable word for why (`exists`,
`unique-index`, `referenced`, `changed`, ...). Branch on them, not on `detail`; `Refusal` (above) is the typed form.

## Links

* Moving to 0.6 (what to change, the typed API): <https://docs.olivia-db.com/latest/upgrade-0.6/#client-libraries>, <https://docs.olivia-db.com/latest/migration-0.6/>
* Documentation: <https://docs.olivia-db.com/>
* Repository: <https://github.com/OliviaDB/oliviadb-rust>
* API documentation: <https://docs.rs/oliviadb>
* Changelog of this crate: <https://github.com/OliviaDB/oliviadb-rust/blob/main/CHANGELOG.md>
* Release notes of the server: <https://github.com/OliviaDB/oliviadb/releases>

Licence: Apache-2.0.
