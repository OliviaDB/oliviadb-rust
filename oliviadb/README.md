<!-- SPDX-License-Identifier: Apache-2.0 -->
# oliviadb

The Rust client of [OliviaDB](https://olivia-db.com/), the next-generation database for the agentic
enterprise, where business applications and AI agents operate on the same transactional data. Your own
structs are business records, saved and read as a whole, changed in ACID transactions, queried, with history
and change streams; the same server keeps memory and state for AI agents. It is also the runtime of the typed
clients `oliviadb schema client --lang rust` generates, and speaks the native protocol
(`oliviadb::native`). Failover across the nodes of a high-availability pair. Blocking, on `ureq` with rustls;
async with a feature.

## Install

```sh
cargo add oliviadb
```

## Example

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

## Failures, retries and certificates

Requests are sent again only when that cannot apply them twice (the server marks a refusal `retryable`);
`Error::outcome_unknown()` says a write may or may not be in. Give `.ca_file(..)` the certificate of a server
that signed its own.

## A token that expires

Give the function that gets the token from your identity provider instead of the token. The client
keeps the token, asks again shortly before its `exp` and after a 401, and sends the refused request
once more.

```rust,no_run
# fn from_my_provider() -> std::io::Result<String> { Ok(String::new()) }
let tokens = oliviadb::TokenSource::new(from_my_provider);
let client = oliviadb::Client::builder(["https://db.example:8443"]).token_source(tokens.clone()).build()?;
let native = oliviadb::native::Native::reconnecting_tcp_token(&["db.example:8444"], &tokens)?;
# Ok::<(), oliviadb::Error>(())
```

A reconnecting native connection moves to a new one before the token ends and leaves the old one to
what runs on it. A single connection (`connect_tcp_token`) asks once: the server closes it when the
token ends. The async client runs the function on tokio's blocking pool.

## `rust_decimal`, `chrono`, `time`

With the feature of the same name, `rust_decimal::Decimal`, `chrono::NaiveDate` and `DateTime<Utc>`,
or `time::Date` and `OffsetDateTime` are field types of a model, and convert with `Decimal`, `Date`
and `Timestamp`. A value that does not fit is an error, never rounded; instants keep microseconds.

## Async code

Everything above blocks the calling thread. In a tokio application use the feature `async`
(`cargo add oliviadb --features async`): `oliviadb::v2::AsyncDb` is the same surface, runs each
request on the blocking pool, and reads a listing (`all`) or the change stream as a
`futures_core::Stream`.

Retry safety does not change: a write that was sent and got no answer is `OutcomeUnknown`.
Dropping the future of a request (a `timeout`, a `select!`) stops the wait, not the request: it
still runs, so read before you write again. See `oliviadb::aio`.

### Native async: `AsyncNative` (feature `async`, `async-tls` for TLS)

`AsyncDb` above runs blocking requests. `oliviadb::native::AsyncNative` is the native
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

## Your structs as the model

[Ten minutes to a first object](https://docs.olivia-db.com/latest/sdk2/rust/start/) is the guide.

`#[olv(model)]` makes a struct of a code-first schema what the SDK reads, writes and returns
(`oliviadb::model`): no generated types, no paths, no field numbers.

```rust,no_run
use oliviadb::model::{Children, Decimal, EntityDb};
use oliviadb::schema::Schema;

#[derive(oliviadb::Node)]
#[olv(aggregate, model, condition(funds = "after balance >= 0"))]
struct Account {
    #[olv(key, ty = "string(12)")]
    number: String,
    #[olv(field, ty = "decimal(12,2)")]
    balance: Decimal,
    #[olv(field, ty = "string(20)")]
    note: Option<String>,
    #[olv(children)]
    postings: Children<Posting>,
}

#[derive(oliviadb::Node)]
#[olv(child, parent = Account, unique, model)]
struct Posting {
    #[olv(key, ty = "string(36)")]
    name: String,
    #[olv(field, ty = "decimal(12,2)")]
    amount: Decimal,
}

fn main() -> oliviadb::Result<()> {
    let client = oliviadb::Client::builder(["https://db.example:8443"]).token("...").build()?;
    let schema = Schema::new("bank", 1).node::<Account>().node::<Posting>();
    let db = EntityDb::open(client, &schema)?;
    let at = db.reference::<Account>("A-1");

    let mut account = db.repository::<Account>().get(&at)?;
    account.note = Some("salary".into());
    db.save(&mut account)?; // refused when another writer changed the node

    db.run_txn(|tx| -> oliviadb::Result<()> {
        tx.increment(&at, Account::BALANCE, Decimal::from_i64(-5))?;
        tx.require(&at, Account::FUNDS)?;
        tx.insert_under(&at, &Posting { name: "p-17".into(), amount: Decimal::from_i64(-5) })?;
        Ok(())
    })?;

    let with = db.repository::<Account>().get_with(&at, &[Account::POSTINGS])?;
    for posting in with.postings.iter()? {
        println!("{}", posting?.amount);
    }
    Ok(())
}
```

* A transaction reads first, then writes. When a node it read changed, the work runs again; it may
  run more than once, so mail and payments that happen once go after the commit.
* A refusal is `Error::Refused`: not found, already exists, a unique index, a condition or a check.
* `TxnOptions::new().key(..)` makes a durable idempotency key: a second run gives
  `Error::AlreadyCommitted` with the stored result, which is the success path of a restart.
* On tokio (feature `async`, a native connection) the names end in `_async`, and
  `run_txn_async(options, |mut tx| async move { .. })` gives the work its handle by value.
* `#[olv(projection = Account)]` declares some fields of a node, to read only;
  `#[derive(oliviadb::Value)]` makes a field of a newtype or of an enum of unit variants.

### What the key may read and write

`EntityDb::open` reads what the server's data catalog says of the key's profile (a server with the
capability `catalog.fields`, 0.7.1), and checks each struct when the handle first uses it:

* A field that the profile neither reads nor writes, or a masked field whose type is not a string,
  is `Error::SchemaMismatch` that names it. A field the profile does not show is never read as
  `None`: a read whose answer does not give it fails.
* A key that may only read part of a node uses a projection (`#[olv(projection = Account)]`), a
  struct with the fields it reads.
* Where row rules apply, a `NotFound` refusal says that the node may be hidden.
* Idempotency keys are made only where the profile declares `idempotency keep`.

Against an older server, or with a key without the read scope, the fields are not checked and `open`
says so in one warning (a `tracing` event with the feature `tracing`, else a line on standard
error). `Native::catalog` reads the catalog over the native protocol (capability `catalog.native`).

## Testing

With the feature `testing`, `oliviadb::testing::OliviaDbContainer` runs the server with your schema and keys in
a Docker container (the `docker` command, no other crate): `http`, `connect`, `restart_with`, `cli`,
restart-free `fresh_tenant` and NDJSON fixtures. Three ways to a server in a test (the core's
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

`t.idempotency_key("pay-42")?` inside a transaction sends it under a key of 1 to 255
characters; the profile must say `idempotency keep <duration>`. A repeat of the same request within that time
answers the stored result with `Written::replayed` `Some(true)` and writes nothing; the same key with another
request is 409 `idempotency-conflict`. A request that got no answer (a lost connection, a timeout) is sent
again under the key, on HTTP and on the native protocol; without a key a write is never sent again.
A custom [`Transport`] gets the request through `send_idempotent` (default: `send`, never sent again).

```rust
let w = db.run_txn(|t| {
    t.idempotency_key("pay-42")?;
    t.update(&debit, (&customer, &one), &Guards::default())
})?;
assert_eq!(w.replayed, Some(false));
```

## Newest first, ranges and totals per group

`db.list(&listing.descending().limit(20))` lists in reverse key order (the page's `cursor` goes on in that
direction) and `.from(bound)` starts at these first key parts (inclusive; the lower end of a descending
listing). `db.group_by(&listing, keys)` gives the counts per value of one to four fields in one read, and
`db.group_by_sum` the exact sums too; the pages of a big listing are merged, so a group is never cut. A
server lists `list.desc` and `list.from` in `GET /v1/capabilities`; an older one refuses the
parameter. Several comparisons on one field are one condition of `where_`.

## Loading many rows with the typed layer

`v2::db::Db::insert_many(&rows, &InsertOptions::default())` takes rows of a draft and the keys of
its node, and `insert_many_auto(&drafts, &EntryKey::TYPE, parents, &options)` nodes whose last key
part the server assigns. **It is not one transaction**: the rows are cut into transactions of at
most `chunk` (default 100), each all or none, and the first that fails stops the rest. For all or
nothing use `Db::transaction`.

```rust,ignore
let options = InsertOptions { idempotency_key: Some("load-2026-12-25".into()), ..Default::default() };
let answer = db.insert_many(&rows, &options)?;
for part in &answer.transactions {
    println!("{}..={} {:?}", part.first, part.last, part.state); // committed, replayed, ...
}
```

With an idempotency key the call can be run again after a lost connection: with the same key, rows
and `chunk`, what committed is replayed and the rest runs, so no row is stored twice, also not with
assigned keys. Other rows or another `chunk` under the key are refused (409
`idempotency-conflict`). The rows are then also cut where the root changes. If the server still
refuses a transaction as too large, the call stops and `answer.advice` says how to go on. The
profile must say `idempotency keep`, and a repeat is safe only within that time. Without a key a
repeat after a failure inserts again.

## The typed layer in async code

With the feature `async`, `oliviadb::v2::AsyncDb` has the methods of `v2::db::Db` under the same
names and arguments, `async`, over an HTTP, a native or an asyncio native connection.

```rust,ignore
let db = AsyncDb::new(client);
let account = db.get(Account::from_wire, &[&customer, &key]).await?;
let mut all = db.all(&listing);
while let Some(item) = all.next().await { /* .. */ }
db.run_txn(move |t| {
    let v = t.read(Account::from_wire, &[&customer, &key])?;
    t.update(&patch(&v.model), (&customer, &key), &Guards::default())
})
.await?;
let mut stream = db.changes(watch).from(&position).stream().await?; // returns when the start is fixed
while let Some(change) = stream.next().await { /* .. */ }
```

A request runs on tokio's blocking pool; the closures of `transaction` and `run_txn` run there, so
they own what they use (`move`). **Dropping a future** (a timeout, a `select!`) sends no further
request: `insert_many` stops after the transaction in flight and `run_txn` does not run again. A
write already sent has an **unknown outcome**: it may be committed. Under an idempotency key
`txn_result(key)` says whether it is, and the same call again cannot write it twice.

A result of a version 2 write and a change record say what happened in one set of words
(`model::Outcome`): `result.outcome()`, `change.outcome()`.

A result and a change record give the node's key as the generated key type, so no code takes a
path apart: `let step = t.last_step()?` after a step of the transaction, then
`written.results[step].node_key(NoteKey::TYPE, NoteKey::from_wire)?`, also for a key the server
assigned and for a twin's identity; `change.node_key(..)` takes the same arguments.

## Refusals

`Error::refusal()` says why a write was refused, as an enum with typed members, in a transaction and outside one:

```rust
use oliviadb::Refusal;

match db.run_txn(|t| post(t)) {
    Ok(written) => println!("posted at {}", written.version),
    Err(e) => match e.refusal() {
        Some(Refusal::Condition { name: Some("funds"), .. }) => println!("insufficient funds"),
        Some(Refusal::Unique { index: Some("posting_by_ref"), .. }) => println!("posted already"),
        _ => return Err(e),
    },
}
```

`op_index` is the place of the operation in the transaction. `Refusal` is `#[non_exhaustive]`: add a `_` arm.
`Db::run_txn` does not run its closure again after a `condition-failed` (the condition would fail again).

## Conditions stated in the write

An update or delete can say what must hold, in the same transaction, with no read before it: `Guards` holds
`where_` (the node as it is), `after` (the node as the update leaves it), `if_version` (refuses a lost update;
`aggregate` also a change below the node) and `returning` (the values after the update, in `Written::values`).
A condition is made from a generated `...Cond`, with a name. A refusal is a 412 that names the operation and
the condition.

```rust
use oliviadb::v2::db::{Cmp, Condition, Guards};

let open = AccountCond { status: Some(Cmp::eq(AccountStatus::Open)), ..Default::default() };
let funds = AccountCond { balance: Some(Cmp::ge("0.00".parse().unwrap())), ..Default::default() };
let guards = Guards {
    where_: vec![Condition::of(Some("open"), &open)?],
    after: vec![Condition::of(Some("funds"), &funds)?],
    returning: true,
    ..Default::default()
};
let written = db.update(&debit, (&customer, &one), &guards)?;
// in a transaction: t.update(&debit, (&customer, &one), &guards)?   a delete: db.delete((&customer, &one), &guards)?
```

## Change streams: where the stream starts

`Db::changes(..).stream()` / `stream_async()` return after the server has fixed the start of the stream, so a write
made after the call returns is on the stream. `start_position()` is that position (`None` against a server
older than 0.6) and `start_confirmed()` says whether the server acknowledged it. The same holds one level
down: `Native::changes` and `AsyncNative::changes` return after `STARTED`, and `Client::change_stream_started`
(HTTP, `change_stream_started_within` for a wait of your own) returns after the event stream's `started` event,
waiting `STARTED_WAIT` (3 s) for a server that sends none and then going on unconfirmed.

```rust
let mut stream = db.changes(watch_customer_accounts(None, None)).stream()?;   // HTTP or native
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

## Links

* Moving to 0.6 (what to change, the typed API): <https://docs.olivia-db.com/latest/upgrade-0.6/#client-libraries>, <https://docs.olivia-db.com/latest/migration-0.6/>
* Documentation: <https://docs.olivia-db.com/>
* Repository: <https://github.com/OliviaDB/oliviadb-rust>
* API documentation: <https://docs.rs/oliviadb>
* Changelog of this crate: <https://github.com/OliviaDB/oliviadb-rust/blob/main/CHANGELOG.md>
* Release notes of the server: <https://github.com/OliviaDB/oliviadb/releases>

Licence: Apache-2.0.
