<!-- SPDX-License-Identifier: Apache-2.0 -->
<p align="center"><img src="docs/assets/logo.png" alt="OliviaDB" width="200"></p>

<h1 align="center">OliviaDB for Rust</h1>

<p align="center">
  <a href="https://github.com/OliviaDB/oliviadb-rust/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/OliviaDB/oliviadb-rust/actions/workflows/ci.yml/badge.svg"></a>
  <a href="https://github.com/OliviaDB/oliviadb-rust/releases"><img alt="Release" src="https://img.shields.io/github/v/release/OliviaDB/oliviadb-rust?include_prereleases&sort=semver"></a>
  <a href="LICENSE"><img alt="Licence: Apache-2.0" src="https://img.shields.io/badge/licence-Apache--2.0-blue"></a>
  <a href="https://api.reuse.software/info/github.com/OliviaDB/oliviadb-rust"><img alt="REUSE status" src="https://api.reuse.software/badge/github.com/OliviaDB/oliviadb-rust"></a>
  <a href="https://docs.olivia-db.com/"><img alt="Docs" src="https://img.shields.io/badge/docs-docs.olivia--db.com-informational"></a>
  <img alt="MSRV 1.88" src="https://img.shields.io/badge/MSRV-1.88-orange">
</p>

<p align="center">
  <a href="https://olivia-db.com/">Website</a> ·
  <a href="https://docs.olivia-db.com/">Docs</a> ·
  <a href="CHANGELOG.md">Changelog</a> ·
  <a href="SECURITY.md">Security</a> ·
  <a href="CONTRIBUTING.md">Contributing</a>
</p>

The Rust SDK of OliviaDB's network API, crate `oliviadb` (`oliviadb/`), and the runtime of
the typed clients `oliviadb schema client --lang rust` generates. Apache-2.0 (`LICENSE`).
The crate `oliviadb-dli` (`oliviadb-dli/`) makes DL/I calls on OliviaDB's DL/I library, which
it loads at run time (see its [README](oliviadb-dli/README.md)).

```rust
use oliviadb::{AggPath, Client, Since};
use oliviadb::memory::{Fact, Recall, Remember};

let db = Client::builder(["https://a.example:8443", "https://b.example:8443"])
    .token(&token)          // or .api_key(..); .ca_file(..) for a certificate of your own
    .build()?;
db.remember(&Remember { thread: "t1".into(), text: "Ann works at Acme.".into(), step_id: "s1".into(),
    facts: vec![Fact { entity: "Ann".into(), attr: "employer".into(), value: "Acme".into() }], ..Default::default() })?;
let pack = db.recall(&Recall { query: "Where does Ann work?".into(), budget: Some(500), ..Default::default() })?;
let node = db.agg_get(&AggPath::new("Customer").key(["C1"]), None)?;
for ev in db.change_stream(&["Customer/*/Account"], &Since::Now) {
    let record: serde_json::Value = ev?.json()?;
}
```

| | |
|---|---|
| `Client` | a list of node URLs (one server, or every node of an HA pair); blocking, on `ureq` with rustls |
| `memory` | remember, recall, expand, feedback, facts, consolidate, subject export and erasure, the path language, layer-1 catalog and search |
| agent state | `state_put`, `state_update` (atomic operations, an optimistic transaction on the server), `state_append`, `state_get`, `state_delete`, `state_list`, `state_namespaces`, `state_search` |
| native aggregates | `AggPath`, `agg_get`, `agg_tree`, `agg_list` (pages, `as_of`), `agg_insert` (twins' positions), `agg_update`, `agg_delete`, `txn` (insert, update, put, delete if exists, unchanged-since), `lookup`, `search` |
| change streams | `changes` (a batch), `change_stream` and `watch_events` (server-sent events, resumed with `Last-Event-ID` after a disconnect, on whichever node serves) |
| `typed` | what generated clients use: `Transport`, `Node`, `Page`, `Change`, `Twin`, `Position`, path encoding |

## The retry contract

The client sends a request again only when that cannot apply it twice, as the network API
defines (`retryable` in its problem documents):

* `retryable: true` (429, 503; REMEMBER's 504, idempotent per step) means the request was
  not done: it goes at once to the primary a 503 names (`oliviadb-primary`), else to the
  next node, and to the same node after `Retry-After`; at most `retries` (3) rounds of all
  nodes;
* a 504 `outcome-unknown` and every other answer are returned: `Error::outcome_unknown()`
  says a write may or may not be in, and `Problem::version` the version to read it at;
* a request that could not be sent (no connection) goes to the next node; a connection lost after sending is retried for reads and for writes under an idempotency key only
  (`Error::Io` for any other write: outcome unknown).

## Threads and lifecycle

| Type | Share across threads? | How many | Closing, reconnecting |
|---|---|---|---|
| `Client` (HTTP) | yes: `Send + Sync`, clones share it | one per process | nothing to close; the next request after a server restart connects again; with several nodes it fails over |
| `native::Native` | yes: `Send + Sync`, clones are the same connection; requests run at once, each on its own stream | one per process; a few when many threads issue small reads in a tight loop (the server serves one connection's small reads in turn) | `close()` or the last handle dropped; idle connections send PING every 60 s (`set_keepalive`); one that ended is not reconnected by `connect_*` (a request fails as not sent, `is_closed()` says so); `Native::reconnecting(..)` / `reconnecting_tcp(nodes, ..)` connects again by itself, sends a read again and never a write that was sent without an idempotency key (`Error::Io`, outcome unknown); a request waits 30 s (`set_timeout`) |
| `dsl::Db` (typed) | yes: `Send + Sync` | one per process, over a `Client` or a `Native` | its connection's |
| `dsl::Txn` | no: the closure of `Db::txn` gets it on its own thread | one per transaction | sent when the closure returns |
| `native::Changes`, `EventStream` | `Send`; one thread reads it | one per watch | dropped: cancelled |
| `oliviadb_dli::System` | yes: `Send + Sync` | one per store or DL/I server | dropped: closed |
| `oliviadb_dli::Program` | `Send`, not `Sync`; calls take `&mut self` | one per thread or unit of work | `terminate()` commits, `abort()` or drop backs out |

The calls block; from async code run them in `tokio::task::spawn_blocking`. Do not pool
these types: the HTTP client pools its connections itself, and one native connection carries
many requests at once. `oliviadb/tests/concurrency.rs` runs transactions and reads from many
threads on one client of each kind and checks that every answer is its own request's.

## Typed models and queries

`oliviadb::dsl` is the runtime of the crate `oliviadb codegen --lang rust` generates from a
schema (the specification's `sdk-dsl.md`): the schema's types as structs, paths built from
keys, and requests that take them, over HTTP (`Client`) or the native protocol (`Native`). An
operation the profile does not grant does not compile.

```sh
oliviadb codegen bank.olv --lang rust --out bank --sdk path:/path/to/oliviadb-rust/oliviadb
```

```rust
use bank::{Customer, AccountPatch, Db, Decimal, Index};
let db = Db::new(oliviadb::Client::builder([url]).api_key(&key).build()?);
let c: Customer = db.get(Customer::key("42")).tree().send()?;
db.txn(|t| {
    t.update(Customer::key("42").account("1001"), AccountPatch::new().add_balance("-10.00".parse()?))?;
    t.update(Customer::key("42").account("1002"), AccountPatch::new().add_balance("10.00".parse()?))
})?;
let owner: Option<Customer> = db.lookup(Index::card_by_pan("5500000000000004")).send()?;
```

Where a listing continues: `page.cursor()` is the cursor of the next page, as the server gave it
(`list(..).after(page.cursor().unwrap())`, or `continue_after(&page)`); `after("key")` takes a key
to encode. Two conditions on one field of a `Where` are both sent (`posted_cmp(Ge, a).posted_cmp(Le, b)`).

A change stream (`db.watch(..).stream()`, `db.changes(..)` of the version 2 handle) works over HTTP and
the native protocol and the pace of the reader is its flow control: at most `.buffer(n)` records (default
256) are held, a slow loop slows the stream and nothing is dropped. `position()` is where to open it again;
it resumes by itself after a pause, a lost connection or a busy server, and a position older than the
history kept is `Error::position_expired()`. The raw `Native::changes` and `AsyncNative::changes` use the
same credit (`changes_buffered(paths, from, capacity)` sets it) and do not resume; against a server without
credit (older than 0.6) they keep at most `DEFAULT_CHANGE_BUFFER` (65,536) frames and end with `503 change
buffer full`.

`db.txn(f)` runs `f` again after a 412, so `f` **may run several times** (`t.attempt()` is the
number of the run, from 1; `db.txn_with(retries, f)` and `txn_async_with` set how often, `0` for one
run, default `TXN_RETRIES`): keep mail, files and metrics out of it. Before the k-th further run
the call waits a random time of 1 ms to min(20 * 2^(k-1), 200) ms. `t.get` is a plain read of the
newest version, not part of the transaction; `t.unchanged_since` or `t.update_checked` make the
commit depend on it. A typed path must name its type (`Path::require_type`; a call with a path of
another type or level is `Error::Config`, nothing sent), and a write cannot address an ordered
child by position (`Twin::At(n)`): read the child and use `Twin::Ord`. `List::stream_async()` is
a stream for async code (`next().await`), not an `Iterator`.

Bulk loads: `db.insert_all(Customer::all(), customers).send()?` writes transactions of at most 16 nodes
(`TXN_DEFAULT_RECORDS`, the bound of a profile that names no `max`) and says per node what happened
(`failed()`, `all_inserted()`); `insert_many(..).chunk(n)` sets the size for a profile with a larger bound.

`Written::outcome()` says what a one-operation write did (`Some(Outcome::Inserted)` after a `put` that created the node),
`outcomes()` one entry per operation; the words stay in `ops`. A plain `insert`, `update` or `delete` (the routes of a single write) answer no operation: `ops` then holds the one the client sent.

A wildcard below the root is a pattern of the generated code (`Customer::any().accounts().any()`),
which only `watch` takes.

A change stream waits for the server's acknowledgement (HELLO `change_started=1`): `Native::changes`, `AsyncNative::changes` and `Client::change_stream_started` return after it, and the typed `Db::watch(..).stream()` has `start_position()` and `start_confirmed()`, so a write made after the call returns is on the stream. Against a server older than 0.6.0 the start is unconfirmed (no position, `start_confirmed` false) and the stream behaves as before; the [typed clients page](https://docs.olivia-db.com/latest/typed-clients/) has the same for the four clients.

`List::desc()` reads in reverse key order, `List::from_key(..)` starts at a key, `List::group_by(&[fields])` and `group_sum(&[fields], field)` count (and sum exactly) per value of one to four fields in one read.

## Generated clients

```sh
oliviadb schema client bank.olv --lang rust --profile teller --out bank-teller-client \
  --sdk path:/path/to/oliviadb-rust/oliviadb     # or version:0.1 (default), git:URL#REV
```

The crate depends on `oliviadb` (this SDK) with `serde`/`serde_json`; `Client::connect(url,
token)`, or `Client::new(oliviadb_client)` for several nodes and other settings. Any
`Transport` of your own works too (`default-features = false` drops `ureq`).

## Testing

With the feature `testing`, `oliviadb::testing::OliviaDbContainer` runs the server with your schema and keys in
a Docker container (the `docker` command, no other crate): `http`, `connect`, `restart_with`, `cli`,
restart-free `fresh_tenant` and NDJSON fixtures. Four ways to a server in a test (the core's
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

3. **A process, no Docker:** `OliviaDbServer` runs the release's `oliviadb-server` binary in its ephemeral mode (the
   file is `OliviaDbServer::new(path)` or `from_env()` with `OLIVIADB_SERVER_BIN`; `openssl` makes the test
   certificate). It is ready in a fraction of a second, has the connection side of the container (`http()`,
   `connect()`, `ca_file()`, `key()`), a port range and a name; `stop()` or a drop stops it and removes its directory:

   ```rust
   use oliviadb::testing::OliviaDbServer;

   let srv = OliviaDbServer::from_env()?.name("ledger-it-1").port_range(21100, 21200).schema("ledger.olv").principal("teller").start()?;
   let http = srv.http()?;
   ```

4. **In process:** the crate `oliviadb-embedded` runs the server's handlers for a schema in the test's own
   process (no Docker, no socket; its own tenant per test, NDJSON fixtures). It is the engine itself, so it
   needs Rust 1.99 or later, the core's `rust-version`:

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

## Checks

`./check.sh` builds, runs the unit tests and the retry/failover tests (stub nodes), the
contract tests and a generated client against a live server (`tools/test-server.sh`, with
the test schema `tests/fixtures/sdk.olv`), clippy, rustfmt and the licence check:

* `OLIVIADB_SERVER_URL` with `OLIVIADB_API_KEY` (and `OLIVIADB_ADMIN_KEY`, `OLIVIADB_CA_FILE`,
  `OLIVIADB_GENERATOR`): a server you run with that schema;
* `OLIVIADB_IMAGE=<image>`: a Docker image of OliviaDB, started with a configuration and a
  certificate made by the script;
* otherwise `OLIVIADB_CORE` (default `../oliviadb`, a clone beside this repository): `oliviadb-server` and the
  `oliviadb` command line are built from the core repository.

The contract is the network API of the specification repository (`oliviadb-spec`,
`oliviadb-api.openapi.json`); its `COMPATIBILITY.md` lists which server versions each release
works with.

## Licence

Apache-2.0 (`LICENSE`, `NOTICE`). The OliviaDB core is Apache-2.0 too; OliviaDB Enterprise is a
separate commercial product. The Apache License does not give rights to the name or the logo
"OliviaDB" (its section 6): see `TRADEMARKS.md` of the core repository.
