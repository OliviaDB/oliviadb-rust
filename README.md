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

[OliviaDB](https://olivia-db.com) is the next-generation database for the agentic enterprise, where business
applications and AI agents operate on the same transactional data. This is its Rust client, crate
`oliviadb` (`oliviadb/`): your own structs as business records, ACID transactions, queries, history and
change streams, together with memory and state for AI agents. Apache-2.0 (`LICENSE`).
The crate `oliviadb-dli` (`oliviadb-dli/`) makes DL/I calls on OliviaDB's DL/I library, which
it loads at run time (see its [README](oliviadb-dli/README.md)).

## Quick start

You write two structs and a program that saves an account, withdraws money in a transaction and is
refused when the balance would go below zero. You need a current Rust toolchain and Docker.

`Cargo.toml`:

```toml
[package]
name = "bank"
version = "0.1.0"
edition = "2021"

[dependencies]
oliviadb = { version = "0.7.1" }
```

An aggregate is a root object with its key; a child belongs to one parent and is stored with it. `funds` is a
condition the server checks on a write that asks for it. `#[olv(model)]` makes a struct the model. The
profile says what the program may do.

`src/lib.rs`:

```rust
use oliviadb::model::{Children, Decimal};
use oliviadb::schema::{Profile, Schema};

#[derive(oliviadb::Node, Debug)]
#[olv(aggregate, model, condition(funds = "after balance >= 0"))]
pub struct Account {
    #[olv(key, ty = "string(12)")]
    pub number: String,
    #[olv(field, ty = "string(80)")]
    pub owner: String,
    #[olv(field, ty = "decimal(12,2)")]
    pub balance: Decimal,
    #[olv(children)]
    pub postings: Children<Posting>,
}

#[derive(oliviadb::Node, Debug)]
#[olv(child, parent = Account, unique, model)]
pub struct Posting {
    #[olv(key, ty = "string(36)")]
    pub r#ref: String,
    #[olv(field, ty = "decimal(12,2)")]
    pub amount: Decimal,
}

pub fn schema() -> Schema {
    let mut app = Profile::new("app").service("dev");
    for line in [
        "consistency strong",
        "idempotency keep 1d",
        "get Account/{id}/**",
        "insert Account",
        "update Account/{id}",
        "insert Account/{id}/Posting",
    ] {
        app = app.line(line);
    }
    Schema::new("bank", 1).node::<Account>().node::<Posting>().profile(app)
}
```

`src/bin/schema.rs`, which writes the schema file:

```rust
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(oliviadb::schema::cli::run(&bank::schema(), &args));
}
```

`src/main.rs`:

```rust
use bank::{Account, Posting};
use oliviadb::model::{Decimal, EntityDb, RefusalKind};
use oliviadb::{Client, Error};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let url = std::env::var("OLIVIADB_URL").unwrap_or_else(|_| "https://localhost:8443".into());
    let client = Client::builder([url]).api_key(&std::env::var("OLIVIADB_API_KEY")?).ca_file("server.pem")?.build()?;
    let db = EntityDb::open(client, &bank::schema())?;

    db.insert(&Account {
        number: "A-1".into(),
        owner: "Ann".into(),
        balance: Decimal::parse("100.00")?,
        postings: Default::default(),
    })?;
    let account = db.reference::<Account>("A-1"); // an address: nothing is read yet
    let accounts = db.repository::<Account>();

    let mut loaded = accounts.get(&account)?;
    loaded.owner = "Ann Baker".into();
    db.save(&mut loaded)?; // refused if somebody else changed the account since it was read

    let withdraw = |name: &str, amount: &str| -> Result<(), Box<dyn std::error::Error>> {
        let change = Decimal::parse(&format!("-{amount}"))?;
        db.run_txn(|tx| -> oliviadb::Result<()> {
            tx.increment(&account, Account::BALANCE, change.clone())?;
            tx.require(&account, Account::FUNDS)?;
            tx.insert_under(&account, &Posting { r#ref: name.into(), amount: change.clone() })?;
            Ok(())
        })?;
        Ok(())
    };

    withdraw("p-1", "30.00")?;
    match withdraw("p-2", "500.00") {
        Err(e) => match e.downcast_ref::<Error>() {
            Some(Error::Refused(r)) if r.kind == RefusalKind::Condition => println!("refused: insufficient funds"),
            _ => return Err(e),
        },
        Ok(()) => unreachable!("the balance would be below zero"),
    }

    let ann = accounts.get_with(&account, &[Account::POSTINGS])?;
    let mut postings = Vec::new();
    for p in ann.postings.iter()? {
        let p = p?;
        postings.push(format!("{} {}", p.r#ref, p.amount));
    }
    println!("{} {} {postings:?}", ann.owner, ann.balance);
    Ok(())
}
```

Write the schema from the structs, start a server that has it (with a new key for the principal `dev`), take
the certificate it made and run the program. `docker rm -f oliviadb` removes the server with its data.

```sh
cargo run -q --bin schema -- --out schema.olv
export OLIVIADB_API_KEY=$(openssl rand -hex 24)
docker run -d --name oliviadb -p 127.0.0.1:8443:8443 \
  -e OLIVIADB_API_KEY -e OLIVIADB_PRINCIPAL=dev -e OLIVIADB_DEMO=0 \
  -e OLIVIADB_SCHEMA=/schema.olv -v "$PWD/schema.olv:/schema.olv:ro" \
  ghcr.io/oliviadb/oliviadb:0.7.1
until docker cp oliviadb:/data/tls/server.pem server.pem 2>/dev/null &&
  curl -fs --cacert server.pem -o /dev/null https://localhost:8443/readyz; do sleep 0.5; done
cargo run -q --bin bank
```

It prints:

```text
refused: insufficient funds
Ann Baker 70.00 ["p-1 -30.00"]
```

[Ten minutes to a first object](https://docs.olivia-db.com/latest/sdk2/rust/start/) explains every step and
shows the server without Docker (`oliviadb dev`).

## Memory and state for agents

The same server and client keep what an agent learns, beside the business data. It needs no schema. Save this as
`src/bin/memory.rs` in the project above and run it against the same server with `cargo run -q --bin memory`:

```rust
use oliviadb::Client;
use oliviadb::memory::{Fact, Recall, Remember};

fn main() -> oliviadb::Result<()> {
    let db = Client::builder(["https://localhost:8443"])
        .api_key(&std::env::var("OLIVIADB_API_KEY").expect("OLIVIADB_API_KEY"))
        .ca_file("server.pem")?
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

## In your process

The cargo feature `embedded` (off by default) runs the database inside your process:
`oliviadb::embedded::Embedded` loads `liboliviadb_embedded_ffi` of the release archives at run
time, from `OLIVIADB_EMBEDDED_LIB` or the system's library search path, and `EntityDb::open` takes
its client as it takes a server connection.

## What is in the crate

A record by its path and the change stream, without a model:

```rust,ignore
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
| `v2::db::Db` (typed) | yes: `Send + Sync` | one per process, over a `Client` or a `Native` | its connection's |
| `v2::db::Txn` | no: the closure of `Db::run_txn` or `Db::transaction` gets it on its own thread | one per transaction | sent when the closure returns |
| `native::Changes`, `EventStream` | `Send`; one thread reads it | one per watch | dropped: cancelled |
| `oliviadb_dli::System` | yes: `Send + Sync` | one per store or DL/I server | dropped: closed |
| `oliviadb_dli::Program` | `Send`, not `Sync`; calls take `&mut self` | one per thread or unit of work | `terminate()` commits, `abort()` or drop backs out |

The calls block; from async code run them in `tokio::task::spawn_blocking`. Do not pool
these types: the HTTP client pools its connections itself, and one native connection carries
many requests at once. `oliviadb/tests/concurrency.rs` runs transactions and reads from many
threads on one client of each kind and checks that every answer is its own request's.

## Your classes as the model

Read and write objects of your own classes, with no generated code. Guides: [ten minutes to a first object](https://docs.olivia-db.com/latest/sdk2/rust/start/), and axum and Actix Web, on [the model's pages](https://docs.olivia-db.com/latest/sdk2/).

### Cases of a `variant on` as an enum

Rust has no subclasses: the cases are an enum, and the struct holds it in one field.

```rust,ignore
#[derive(oliviadb::Variant, Debug, Clone, PartialEq)]
enum PartyKind {
    #[olv(code = "P")]
    Person { #[olv(field)] born: Date },
    #[olv(code = "C")]
    Company { #[olv(field, ty = "string(20)")] reg_no: String },
    #[olv(code = "T")]
    Trust { #[olv(field, ty = "string(20)")] reg_no: String }, // cases with the same fields share a block
    #[olv(unknown)]
    Unknown(String),                                           // a member a newer schema added
}

#[derive(oliviadb::Node)]
#[olv(aggregate, model)]
struct Party {
    #[olv(key, ty = "string(32)")]
    id: String,
    #[olv(field, ty = "string(80)")]
    name: String,
    #[olv(variant)]
    kind: PartyKind,
}
```

The member is the variant's name in snake case, or `name = "..."`; `code` is its stored value. Each node
is read as its variant. `Party::KIND` is the discriminator: `list().where_(Party::KIND.eq("person"))` lists
one case. `PartyKind::REG_NO` names an index on a case's field: `find_by(PartyKind::REG_NO, "R1")`.
Conditions on fields of a case are not offered, and a case field is not optional.

Changing the case is assigning the field and saving: one update guarded by what the value was read at,
which sends the discriminator and every field of the new case; the server removes the old case's fields
and their index entries. Without an `#[olv(unknown)]` variant, a member the enum lacks is a decode error
naming the node; with it the node can be saved in its common fields and deleted, and is not inserted or
changed in case. Declare it in a service that is released separately from the schema.

## Typed models and queries

`oliviadb codegen --lang rust --api 2` writes a crate from a schema and a profile: a read struct, a
draft, a patch, a condition and a key for each node type, used with `oliviadb::v2::db::Db` over HTTP
(`Client`) or the native protocol (`Native`). An operation the profile does not grant does not
compile.

```sh
oliviadb codegen bank.olv --lang rust --profile app --api 2 --out bank --sdk path:/path/to/oliviadb-rust/oliviadb
```

```rust
use bank_app_v2::*;
use oliviadb::v2::db::{Db, Guards};

let db = Db::new(oliviadb::Client::builder([url]).api_key(&key).build()?);
let customer = CustomerKey { id: "42".into() };
let one = AccountKey { number: "1001".into() };
let two = AccountKey { number: "1002".into() };
let tree = db.get_tree(CustomerSubtree::from_wire, &[&customer], None)?.value; // and everything under it
db.run_txn(|t| {
    let debit = AccountPatch { add_balance: Some("-10.00".parse().unwrap()), ..Default::default() };
    let credit = AccountPatch { add_balance: Some("10.00".parse().unwrap()), ..Default::default() };
    t.update(&debit, (&customer, &one), &Guards::default())?;
    t.update(&credit, (&customer, &two), &Guards::default())
})?;
let hits = db.find(&find_account_by_number("1001"), None, None)?.hits; // hits[0].root is the Customer (an `Option`)
```

A listing is a value: `db.list(&listing)` reads a page, `db.all(&listing)` every item; a page's
`cursor` goes to `.after(..)`, `.descending()` reads in reverse key order and `.from(..)` starts at a
key. `db.count`, `db.sum`, `db.group_by` and `db.group_by_sum` total a listing in one read.

A change stream (`db.changes(..).stream()`) works over HTTP and the native protocol and the pace of
the reader is its flow control: at most `.buffer(n)` records (default 256) are held, a slow loop slows
the stream and nothing is dropped. `position()` is where to open it again; it resumes by itself after a
pause, a lost connection or a busy server, and a position older than the history kept is
`Error::position_expired()`. The raw `Native::changes` and `AsyncNative::changes` use the same credit
(`changes_buffered(paths, from, capacity)` sets it) and do not resume; against a server without credit
(older than 0.6) they keep at most `DEFAULT_CHANGE_BUFFER` (65,536) frames and end with `503 change
buffer full`.

`db.run_txn(f)` runs `f` again on a 412 for a version `f` read with `t.read`, so `f` **may run several
times** (`t.attempt()` is the number of the run, from 1; `db.run_txn_with(retries, f)` sets how often,
`0` for one run): keep mail, files and metrics out of it. `db.transaction(f)` runs `f` once. `t.read`
makes the commit depend on the node; `t.peek` is a plain read.

A change stream waits for the server's acknowledgement (HELLO `change_started=1`): `Native::changes`,
`AsyncNative::changes` and `Client::change_stream_started` return after it, and the typed stream has
`start_position()` and `start_confirmed()`, so a write made after the call returns is on the stream.
Against a server older than 0.6.0 the start is unconfirmed (no position, `start_confirmed` false); the
[typed clients page](https://docs.olivia-db.com/latest/typed-clients/) has the same for the four
clients.

## Testing

With the feature `testing`, `oliviadb::testing::OliviaDbContainer` runs the server with your schema and keys in
a Docker container (the `docker` command, no other crate): `http`, `connect`, `restart_with`, `cli`,
restart-free `fresh_tenant` and NDJSON fixtures. Four ways to a server in a test (the core's
[testing page](https://docs.olivia-db.com/latest/testing/) has the details):

```rust
use oliviadb::testing::OliviaDbContainer;

// 1. A container: data survives restart_with(...), for tests of a schema's evolution.
let mut db = OliviaDbContainer::new("ghcr.io/oliviadb/oliviadb:0.7.1").schema("ledger.olv");
db.add_key("teller")?;
db.start()?;

// 2. An ephemeral container (server 0.6.0 or newer): the store is a temporary directory, no syncs,
//    thrown away when the server ends. restart_with is refused.
let mut fast = OliviaDbContainer::new("ghcr.io/oliviadb/oliviadb:0.7.1").schema("ledger.olv").ephemeral();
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
