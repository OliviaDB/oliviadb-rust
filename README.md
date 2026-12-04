<!-- SPDX-License-Identifier: Apache-2.0 -->
<p align="center"><img src="docs/assets/logo.png" alt="OliviaDB" width="200"></p>

<h1 align="center">OliviaDB for Rust</h1>

<p align="center">
  <a href="https://github.com/OliviaDB/oliviadb-rust/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/OliviaDB/oliviadb-rust/actions/workflows/ci.yml/badge.svg"></a>
  <a href="https://github.com/OliviaDB/oliviadb-rust/releases"><img alt="Release" src="https://img.shields.io/github/v/release/OliviaDB/oliviadb-rust?include_prereleases&sort=semver"></a>
  <a href="LICENSE"><img alt="Licence: Apache-2.0" src="https://img.shields.io/badge/licence-Apache--2.0-blue"></a>
  <a href="https://docs.olivia-db.com/"><img alt="Docs" src="https://img.shields.io/badge/docs-docs.olivia--db.com-informational"></a>
  <img alt="MSRV 1.85" src="https://img.shields.io/badge/MSRV-1.85-orange">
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
* a request that could not be sent (no connection) goes to the next node; a connection lost
  after sending is retried for reads only (`Error::Io` for a write: outcome unknown).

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

## Generated clients

```sh
oliviadb schema client bank.olv --lang rust --profile teller --out bank-teller-client \
  --sdk path:/path/to/oliviadb-rust/oliviadb     # or version:0.1 (default), git:URL#REV
```

The crate depends on `oliviadb` (this SDK) with `serde`/`serde_json`; `Client::connect(url,
token)`, or `Client::new(oliviadb_client)` for several nodes and other settings. Any
`Transport` of your own works too (`default-features = false` drops `ureq`).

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
