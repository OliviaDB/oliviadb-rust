# Changelog

Notable changes of the `oliviadb` crate, in the format of
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[Semantic Versioning](https://semver.org/) (`oliviadb-spec` `COMPATIBILITY.md` maps them to
server releases).

## [Unreleased]

## [0.5.2] - 2026-12-15

### Changed

- `sum`, `min` and `max` fold each page's value into one accumulator as the page arrives instead
  of keeping one value per page, so memory stays constant over a long listing; results, errors
  (including a `next` that does not advance) and the UTF-8 byte order of text are unchanged.
  Refs OliviaDB/oliviadb#233

### Fixed

- The native client marks the connection closed itself when a write fails, instead of waiting for the reader
  thread to notice the shutdown, so `is_closed()` is true at once on every platform (it was not on Windows after a
  write timeout). Any write error, of any kind and after any number of bytes (none included), ends the connection;
  the error kinds callers see are unchanged. Refs OliviaDB/oliviadb-rust#4.

## [0.5.1] - 2026-12-15

### Fixed

- `sum`, `min` and `max` over a listing stop with a decode error when the server's `next` does not advance, as the
  Python client does, instead of reading the same page forever. A test pins that text `min` and `max` follow the
  server's UTF-8 byte order across pages. Refs OliviaDB/oliviadb#232.
- The native client's write timeout is a deadline for the whole write, made in pieces of 16 KiB, and a watchdog
  ends a handshake that is not done at the connect timeout, so a peer that stops reading, or a node that never
  answers the handshake, no longer holds a request on Windows, where `SO_SNDTIMEO`/`SO_RCVTIMEO` do not bound a
  large send. A partly written frame still ends the connection; the error kinds are unchanged.
  Refs OliviaDB/oliviadb-rust#4.

## [0.5.0] - 2026-12-14

### Breaking

- `Error::Connect` and `Error::Io` hold a `Cause` instead of a `String`: its `Display` and `Deref<Target = str>`
  are the same text, and `Error::source()` returns the underlying `std::io::Error` (`Cause::io_error()`).
  Migration: update pattern matches that bind the `String` to bind a `Cause` (`&*cause`, `cause.to_string()`);
  `Error::connect(..)` and `Error::io(..)` accept a string or `io::Error`. Refs OliviaDB/oliviadb#108.
- A unique `lookup` returns `Option<LookupHit<R>>` (path, record, root) instead of `Option<R>`. Migration: read
  `hit.root` (or `hit.record`) where the root was used. Refs OliviaDB/oliviadb#150.
- `agg_erase_subject(aggregate, subject, request_state)` requires a second admin principal's confirmation (the
  first call with `None` answers 202 with the `request_state` to send back), matching `erase_subject`. Migration:
  pass `None` first, then pass the returned `request_state` after another admin confirms.
- `Error`, `ErrorKind`, and `dsl::Op` are `#[non_exhaustive]`. Migration: add a wildcard arm (`_ =>`) to
  exhaustive matches. `Op::Unknown` represents an operation sent by a newer server instead of failing decode,
  `Error::source()` returns the server's `Problem` for `Error::Api` (now `Display` and `std::error::Error`),
  and poisoned native connection locks recover via `PoisonError::into_inner`. Refs OliviaDB/oliviadb#108.
- Regenerate typed code with the 0.5.0 generator (`oliviadb codegen --lang rust`).

### Added

- Async native protocol and thread-free typed futures (feature `async`; TLS via `async-tls` with `tokio-rustls`;
  Refs OliviaDB/oliviadb#105): `native::AsyncNative` (`async fn` requests returning `Rows`, `AsyncChanges`
  `futures_core::Stream`, `CANCEL` on future/stream drop, reconnecting with `tokio::time::sleep` back-off,
  `AsyncNative::layout_fields`), `AsyncDb::native(AsyncNative)` / `dsl::AsyncConn`, and `send_async()` on every
  `Db` request builder plus `Db::update_async`, `Db::txn_async` (with `t.get_async(..)`), `Watch::stream_async` /
  `ChangeStream::next_async`, and `List::stream_async` running directly on the tokio runtime without holding a
  blocking-pool thread (`AsyncDb::run` remains available for HTTP on tokio's blocking pool; Refs
  OliviaDB/oliviadb#104, #105).
- Observability, lifecycle hooks, OpenTelemetry, and `tracing` (module `trace`; Refs OliviaDB/oliviadb#111):
  - `Builder::traceparent_with` (per-request W3C `traceparent` callback), `new_traceparent(sampled)`,
    `Builder::on_request` (chaining multiple listeners via `trace::chain`), `Native::observe` / `add_listener`,
    `AsyncNative::observe` / `add_listener`, `RequestEvent::path_template()` / `trace::path_template(path)`, and
    `RequestEvent::outcome_unknown()`.
  - `Builder::on_retry` (`RetryEvent`) and `Native::on_reconnect` / `AsyncNative::on_reconnect`
    (`ReconnectEvent`).
  - Feature `opentelemetry`: `trace::otel_traceparent()` reading the active OpenTelemetry span context.
  - Feature `tracing`: `trace::tracing_hook()`, `tracing_retry_hook()`, and `tracing_reconnect_hook()` emitting
    `tracing` events on target `oliviadb` with key-free path templates.
- `oliviadb::testing::OliviaDbContainer` (feature `testing`): Docker-backed test server with per-principal keys,
  TLS certificates, `restart_with(schema)` preserving ports/keys/data, `cli(...)`, and automatic cleanup on drop
  (skips when no image is available unless `OLIVIADB_REQUIRE_IMAGE=1`). Refs OliviaDB/oliviadb#119.
- Client-side constraint validation on writes: generated `New*` and `*Patch` types carry schema field limits
  (`string(n)` UTF-8 bytes, `decimal(p,s)`, integer ranges, `bytes(n)`), checked by `NewNode::validate()` before
  sending and returning `ErrorKind::InvalidRequest` with `Error::field()`. Refs OliviaDB/oliviadb#120.
- Optional fields: native protocol descriptor `presence` section (absent fields decode as `null`), generated
  `Option<T>` models and `New` types, and `clear_x()` on patches. Refs OliviaDB/oliviadb#148.
- Code-first schemas: `#[derive(oliviadb::Node)]` (new crate `oliviadb-derive`, feature `derive`) and
  `oliviadb::schema` emit `.olv` text; `schema::cli::run` and `schema::build::emit` write and plan it with
  `oliviadb schema plan`; `Schema::deploy_dev` provides opt-in (`OLIVIADB_DEV_AUTO_DEPLOY=1`) dev-only deploy
  refusing incompatible changes.
- Typed queries beyond keys (`native-protocol.md` 4.5, 4.6): `List::where_` and `List::count` with generated
  `…Where` (`CanFilter`), and `Lookup::from/to/prefix/after/limit/page/count` on non-unique indexes
  (`Index::name_range(..)`, `LookupPage`). Refs OliviaDB/oliviadb#114.
- `Db::get_many(paths).send()` (`POST /v1/aggregates:batchGet`, native `BATCH_GET`, returning `Batch` /
  `BatchItem` in one snapshot with per-path errors) and `db.list(coll).include(|a| &a.customer, Customer::of).send()`
  (`Included { page, targets, failed }`, `included.get(&ref)`, compile-time `CanGet` check via generated
  `of(&ref)`). Refs OliviaDB/oliviadb#116.
- `db.insert_many(coll, items).chunk(n).concurrency(n).send()`: chunked inserts (one transaction per chunk) with
  per-node outcomes (`InsertedMany`, `ItemOutcome`). Refs OliviaDB/oliviadb#117.
- `Db::put(coll, new).send()` and `Txn::put`: upsert in one transaction gated by `CanPut`, with `Written::op()`
  and `Written::ops` reporting `insert` or `update`. Refs OliviaDB/oliviadb#115.
- Paging and resumable backfills: `db.list(coll).iter()` and `List::continue_after(&page)` at one snapshot (Refs
  OliviaDB/oliviadb#104); `List::pages()`, `List::resume(token)`, and `AsyncDb::pages(c, limit, resume)` for
  unpinned resumable backfills (Refs OliviaDB/oliviadb#118).
- `Written::results_omitted` for committed writes whose native reply exceeded `max_frame` (`ops` and `values`
  empty; must not be retried). Refs OliviaDB/oliviadb#171.
- Typed tree reads: `Get::send_cuts()` returning cut listings (`Cut`), `Raw::cuts()`, `Raw::children_page::<M>`,
  and `Cursor::next("")` sending no `after`. Refs OliviaDB/oliviadb#15.
- Typed DSL parity and conformance: model `path` and `node()`, profile `CanList::LIMIT` checked before sending
  (`Error::Config`), `Txn::check`, `Txn::update_as` / `Txn::insert_bound` (`$name` keys), `Written::value`, and
  the specification's cross-language conformance cases (`conformance/value-text.json`). Refs
  OliviaDB/oliviadb#150.
- `Native::reconnecting_tls` / `reconnecting_tls_timeout`, exponential reconnect back-off (50 ms doubling to
  2 s) without holding the connection lock, and write timeouts inherited from `connect_tcp_timeout` /
  `connect_tls_timeout` (closing the socket on timeout to avoid partial frames). Refs OliviaDB/oliviadb#106.
- `Error::Closed`: requests after `Native::close()` return `Error::Closed` (kind `Unavailable`, not
  `outcome_unknown()`) instead of `Error::Io`. Refs OliviaDB/oliviadb#108, #153.
- `List::sum`, `min` and `max` of a field over a listing (`db.list(Note::all()).sum(NoteFields::amount())`) with
  `sum_async`, `min_async` and `max_async`: `Field` handles generated for each field the profile shows as stored,
  `Summable` for integers (`i128`) and `Decimal`, `None` for no value, pages combined exactly at one `as_of`
  version, an overflow is an error. Needs code generated by the 0.5.0 generator. Refs OliviaDB/oliviadb#114.
- `testing::OliviaDbContainer::fresh_tenant` (a tenant of its own per test with no restart or new key;
  `TenantSession::{http, connect, load_ndjson}`), `jwt_attr_claims`, and an NDJSON fixture loader
  (`testing::load_ndjson`, `OliviaDbContainer::load_ndjson`). Refs OliviaDB/oliviadb#119.

### Changed

- `#[must_use]` on every request builder (`Get`, `List`, `Lookup`, `Search`, `Insert`, `Delete`, `Watch`,
  `UntypedGet`, `UntypedList`) so unsent requests produce a compiler warning. Refs OliviaDB/oliviadb#107.
- `SchemaMismatch` on a node read with older generated code names the node (`node Customer/C1/Account/A2: ...`),
  not only the type. Refs OliviaDB/oliviadb#85.
- Minimum supported Rust version raised from 1.85 to 1.88 (required by `libloading` 0.9). Dependencies: `rustls`
  0.23.47 (retaining the TLS 1.3 `EndOfEarlyData` security fix).

### Fixed

- Oversized HTTP requests (bodies over 64 KiB sent with `Expect: 100-continue`) return HTTP 413 instead of
  `Error::Io` "outcome unknown". Refs OliviaDB/oliviadb#175.
- Native tree reads cut by `each` or tree limit no longer fail with protocol error P13 (`Rows::cuts` reads flag
  bit 5 and populates tree JSON `next`). Refs OliviaDB/oliviadb#15, #84.
- Code generated before an enum was widened reads nodes with known members and fails with `SchemaMismatch`
  (naming node, field, member, and layout) only on nodes holding a new member. Refs OliviaDB/oliviadb#85.
- `Native` reads `max_frame` and `max_streams` from `READY`: oversize requests fail locally with 413 without
  closing the shared connection, and concurrent requests queue up to `max_streams` instead of receiving 429.
  Refs OliviaDB/oliviadb#175, #176.
- `Native::connect_tcp` and `connect_tls` time out silent handshakes after `CONNECT_TIMEOUT` (30 s), with
  `*_timeout` variants allowing failover to the next node. Refs OliviaDB/oliviadb#106, #159.
- `Client` retries unfinished requests for `retry_for` (default 15 s, `Builder::retry_for`) as well as `retries`
  rounds, whichever ends later, to cover failovers. Refs OliviaDB/oliviadb#158.

## [0.4.0] - 2026-12-10

### Breaking

- A JSON frame of the native protocol with an error status is `Error::Api`, as an ERROR frame is: `Native::write`, `txn` and the admin calls no longer return `Ok((409, ..))`.
- A native request on a connection that had ended fails as `Error::Connect` (not sent: nothing was applied) instead of `Error::Io`.
- A write that was sent and got no answer is not sent again (see Changed): match on `ErrorKind::OutcomeUnknown`.

### Changed

- A JSON frame of the native protocol with an error status is `Error::Api`, as an ERROR frame is: `Native::write`, `txn` and the admin calls no longer return `Ok((409, ..))`. A request on a connection that had ended fails as `Error::Connect` (not sent) instead of `Error::Io`.
- `Client::remember` with a step id is sent again after a lost connection (its `Idempotency-Key` makes the server replay); every other write that was sent and got no answer is `Error::Io`, outcome unknown (OliviaDB/oliviadb#39).

### Added

- `Error::kind()` (`ErrorKind`: not found, conflict, precondition failed, forbidden, invalid request, unavailable, outcome unknown), `is_not_found`, `is_conflict`, `is_precondition_failed`, and the problem's members `index`, `existing`, `grant`, `limit`, `field`, `target` as accessors of `Error` and fields of `Problem`.
- `Native::set_timeout` (default 30 s): a request that gets no answer fails instead of waiting for ever.
- `Native::reconnecting` and `reconnecting_tcp`: a native connection that connects again after a restart or failover (OliviaDB/oliviadb#51).
- Proposals (core `docs/proposals.md`): submit, list, inspect, approve, reject and withdraw an agent's proposed change set (`proposal_submit`, `proposals`, `proposal`... in the native protocol client, route `0x08`).

## [0.3.0] - 2026-12-09

### Changed

- The native `liboliviadb_dli` library is now licensed under Apache-2.0, like the Rust SDK.

## [0.2.3] - 2026-12-07

Version alignment with OliviaDB 0.2.3. No client API changes.

## [0.2.2] - 2026-12-06

Version alignment with OliviaDB 0.2.2. No client API changes.

## [0.2.1] - 2026-12-06

Version alignment with OliviaDB 0.2.1. No client API changes.

## [0.2.0] - 2026-12-06

### Added
- Agent state pages with the server's cursors (spec `server-limits.md` 9):
  `Client::state_list_page`, `state_namespaces_page`, `state_search_page` return a
  `memory::StatePage` whose `next` is passed back as `after`, to read a namespace, a prefix or a
  search of any size. An answer without `next` for a full page is refused as a server without
  cursors.
- `oliviadb-dli`: `Program::call_layout(pcb, layout, variant)`, a call site's layout with its
  source text (C ABI 16, `oliviadb_call_layout`), in process and through a DL/I server; a
  library older than ABI 16 gives `Error::Load` naming it.
- `oliviadb-dli`: `System::register_olvhash1`, OliviaDB's own randomizing module for HDAM and
  PHDAM databases whose `RMNAME=` module is not registered (the library refuses them otherwise,
  from C ABI 15).
- `native::Native::close`, `is_closed` and `set_keepalive`: an idle connection sends PING
  every 60 s (`native::KEEPALIVE`), as spec `native-protocol.md` section 3 asks of clients,
  so that the server's `idle_timeout` (300 s by default) does not close a shared connection.
- Threads and lifecycle of every type (`Client`, `Native`, `Db`, `Txn`, `Changes`,
  `EventStream`, `oliviadb_dli::System` and `Program`), in the crate documentation, the README
  and rustdoc; the shared types are `Send + Sync`, and tests run transactions and reads from
  many threads on one `Client`, one `Native` and one `System`.

### Changed
- This release works with OliviaDB server and native library 0.2.0 (C ABI 16); the DL/I crate
  still loads a library of C ABI 13 or later and names the ABI a call needs when the library
  is older.

### Fixed
- A request on a native connection the server had closed (restart, failover, idle timeout)
  waited for ever: it now fails at once with `Error::Io` naming why.
- Dropping every handle of a native connection left the socket and its reader thread open
  until the server closed it: the last handle now shuts the connection down.

### Security
- The decoders of DESCRIBE and ROWS bodies and of the change feed's event stream are fuzzed
  with cargo-fuzz (a nightly workflow; the seeds and regression inputs also run on stable).
  Found and fixed: `Rows::to_json` indexed past its paths for a node deeper than its parent
  allows (now protocol error P01); a tail value's length near 2^64 overflowed (the list now
  ends at the end of the data); overlapping fixed strings in a descriptor underflowed (now
  P13). A server's malformed frame no longer panics the client.
- `SECURITY.md` names the private reporting link, response times and supported versions.

## [0.1.3] - 2026-12-04

No changes; released in lockstep with the Java client fix.

## [0.1.2] - 2026-12-04

### Added
- `oliviadb::dsl` reads a node written with an older layout of its type by field number
  (`Raw::adapt`, the model's `Model::FIELDS`): the writer layout's fields from the native
  descriptor (`Native::layout_fields`) or `GET /v1/layouts/{id}`; `SchemaMismatch` only for a
  field whose type conflicts, naming it and both types.
- `oliviadb::dsl`: the runtime of typed models and queries (`oliviadb codegen --lang rust`, the
  specification's `sdk-dsl.md`): `Db` over `Client` or `Native`, `get`, `list`, `lookup`,
  `search`, `insert`, `update`, `delete`, `txn` with `update_checked`, `get_untyped` and
  `list_untyped`; `Decimal`, `Date`, `Timestamp`, `Ref`, `Path`; `Error::SchemaMismatch` for a
  node written with a layout the generated code does not know.
- `oliviadb::dsl` watch: `db.watch(path).from(..).limit(..)`, a batch over HTTP (`send`) or the
  native protocol's stream (`stream`), each change's sides decoded into the models of the
  watched type and the types under it; `Written::path`.

## [0.1.1] - 2026-12-04

### Added
- `oliviadb-dli` client mode (C ABI 14, OliviaDB 0.1.1): `Library::connect` with
  `ConnectOptions`, `System::is_remote`, `System::outcome`, `Error::Lost`: a program's calls run
  in an `oliviadb-server` that holds the store, beside other programs. Libraries of C ABI 13
  still load.
- A README of its own for the `oliviadb` crate on crates.io.

## [0.1.0] - 2026-12-03

### Added
- Crate `oliviadb-dli`: DL/I calls from Rust on OliviaDB's DL/I library (`liboliviadb_dli`, C ABI
  13 or later, loaded at run time from `OLIVIADB_DLI_LIB` or the system search path): open a
  store, import DBD and PSB source, schedule a program, calls with I/O areas and SSAs
  (`Ssa` builder), PCB masks (`Pcb`: status, level, segment name, key feedback), sync point,
  backout, terminate. The library is not part of the crate (AGPL-3.0-only or commercial).
- `native`: a client of the native protocol (oliviadb-spec `native-protocol.md`, version 1) over
  TCP or a Unix socket: one connection, many requests at once from several threads; reads
  (`get`, `lookup`, `search`) as rows whose nodes borrow their bytes from the received frames,
  fields read through descriptors without JSON (`Node::str`, `int`, `decimal`, `timestamp`,
  `date`, `json`), key parts decoded from path-keys format 2; `changes` as a stream of change
  records; `Rows::to_json` gives the HTTP answer. `Native::connect_tls` (feature `tls`,
  on by default): rustls, the platform's roots or a CA file, the server name checked, ALPN
  `oliviadb/1` required.
- The SDK of OliviaDB's network API: failover client with the retry contract, agent memory,
  state, native aggregates and transactions, the change stream with SSE resume, and the
  runtime of the typed clients `oliviadb schema client --lang rust` generates.
