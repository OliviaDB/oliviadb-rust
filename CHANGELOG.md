# Changelog

Notable changes of the `oliviadb` crate, in the format of
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[Semantic Versioning](https://semver.org/) (`oliviadb-spec` `COMPATIBILITY.md` maps them to
server releases).

## [Unreleased]

### Changed

- The three crates declare `documentation` (docs.rs); the READMEs of `oliviadb` and `oliviadb-dli` link this changelog and the core's release notes. Refs OliviaDB/oliviadb#366

### Fixed

- `List::iter` and `iter_async`, `List::continue_after(..).send()`, `Include`, `count`, `sum`, `min`, `max` and `Lookup::count` read the pages after the first at the first page's version only while the profile allows `as_of`: on the 403 of a profile without `as_of allowed` they read that page again without it, as the Java client does, and the following pages of an iterator or an aggregate are not pinned. `Error::refuses_as_of` tells that 403. A page read by `continue_after` is tried at its version and read again after the 403, page by page (two requests per page, documented on the method: `Page` stays a plain struct with public fields; `iter` and `pages` cost N+1 requests for N pages). Refs OliviaDB/oliviadb#252, OliviaDB/oliviadb#266
- The HTTP client waits the exact `retry-after-ms` a 429 carries (`Retry-After` is whole seconds, at least 1) and logs the first 429 at WARNING (a `tracing` event with the feature, else standard error). Refs OliviaDB/oliviadb#319
- A change stream reads the erased CHANGE frame of a server older than 0.5.4 too: a frame that ends at `parent`, with no node, is an erasure whose path and type are empty. A mixed deployment (0.5.5 client, 0.5.2 server) no longer fails at it with "a frame shorter than its fields"; reading the frame with the node's identity needs a server of 0.5.4 or later. The typed `Change` has an `erased` member (`before` and `after` are `None`; a plain delete has `erased == false`). Refs OliviaDB/oliviadb#308
- The watch refusal of a key `*` encoded as a literal names the codegen that provides `.any()` below the root (`oliviadb codegen` 0.5.4 or later), so the advice can be followed. Refs OliviaDB/oliviadb#311
- `after(text.as_str())` no longer encodes a page's `next` a second time: a text already in the cursor encoding (unreserved characters, `,` between parts, `%XX`) is passed as it is, and any other text is a key and is encoded (a key that itself contains `,` or `%XX`: `Cursor::parts`). `Page::next` is deprecated in favour of `page.cursor()` (`Cursor::as_str` gives the text to store as a checkpoint for `resume`); making it private is a 0.6.0 change. Refs OliviaDB/oliviadb#346
- A patch that sets and adds the same field is refused with `Error::Config` before anything is sent (the server answered 422). Refs OliviaDB/oliviadb#338
- `Timestamp` parsing accepts RFC 3339 offsets (`2026-12-16T10:00:00+02:00`) and normalises them to UTC. Refs OliviaDB/oliviadb#341
- Generated models list their optional fields (`Model::OPTIONAL`, from the core's codegen of 0.5.5): a node written by a layout that lacks an optional field the code added reads it as `None`, not `Some("")`. Regenerate the code; code of an older generator keeps the old reading. Refs OliviaDB/oliviadb#316
- The docs of `List::send` say that it returns one page, which can be empty and still have a `next` (an empty page is not the end). Refs OliviaDB/oliviadb#340
- The Rust `live_server` tests wait until `instance.json` of the server they spawned parses as a whole (bounded at 30 s) instead of reading it as soon as it exists, which gave a serde EOF under load. Refs OliviaDB/oliviadb#347
- A typed call refuses a path that does not name its model's type (`Path::require_type`, `Error::Config`, nothing sent): `Path::from_text(&hit.path)` of another type or level can no longer steer a get, update or delete. Refs OliviaDB/oliviadb#343
- `List::stream_async()` returns a `ListStream` with `next().await`, not an `Iterator` whose `next()` blocked or panicked on the runtime thread. Refs OliviaDB/oliviadb#347
- `Db::txn_with(retries, f)` and `txn_async_with` make the retry count a per-call setting, `Txn::attempt()` gives the number of the run, and the docs say that the closure may run again after a 412 (keep side effects out of it) and that `Txn::get` is not part of the transaction. Refs OliviaDB/oliviadb#351
- An update, delete, `update_as` or `update_checked` of a path addressed by position (`Twin::At(n)`, `@n`) is refused with `Error::Config`: it names whichever child is n-th when the write arrives, so two concurrent "delete the first note" deleted two notes. Address the child by `Twin::Ord`. Refs OliviaDB/oliviadb#352

## [0.5.4] - 2026-12-16

### Fixed

- The blocking native client over TLS (`Native::connect_tls`) no longer ends the connection with "received plaintext buffer full" when several threads read answers of more than 16 KiB: the reader gives rustls only as much of a socket read as it takes while plaintext is waiting, and keeps the rest for the next call. Refs OliviaDB/oliviadb#304
- A change stream's client-side queue is bounded (`DEFAULT_CHANGE_BUFFER`, 65,536 frames; `changes_buffered(paths, from, capacity)` of `Native` and `AsyncNative` sets another): a reader that falls further behind gets the frames kept, then the error `503 change buffer full`, and the stream is cancelled; other requests of the connection go on. Server-side flow control is not part of this. Refs OliviaDB/oliviadb#310
- Typed paths name a wildcard below the root with a pattern (`Customer::any().accounts().any().postings()`, `Customer::key(c).accounts().any()`; generated, `CanWatch` only): `Customer::any()` is a `CustomerPattern`, no longer a `CustomerPath`, so `delete`, `update` and `get` of it do not compile. `watch` refuses a path with the key `"*"` encoded as a literal (`%2A`) instead of delivering nothing. Needs code generated by the matching `oliviadb codegen`. Refs OliviaDB/oliviadb#311, OliviaDB/oliviadb#345
- Typed `Where`: two conditions on the same field (`posted_cmp(Ge, a).posted_cmp(Le, b)`) are both sent (`{"posted": {"ge": a, "le": b}}`); the second used to replace the first. The same comparison given twice keeps the later value. Refs OliviaDB/oliviadb#316
- `.after(&page.next)` no longer encodes a page's `next` a second time (it returned an empty page, or 422, and skipped rows): `after` no longer takes a `&String` (it does not compile: a `String` may be a `next` or a key); `Page::cursor()` gives the cursor of the next page, `Cursor::next(text)` takes a `next` as given and a `&str` is a key to encode (`prefix` and `to` still take keys, `&String` included). Refs OliviaDB/oliviadb#346
- `count()` of a listing or lookup over several pages continues at the version the server sent (also as a decimal string) instead of `as_of=0`, which answered 410; a page without a version is an error, not version 0, and so is a lookup answer without one. Refs OliviaDB/oliviadb#349
- `Txn::update_checked` refuses an edit an update cannot write instead of dropping it: a changed key, path, child listing or masked field (`Model::fixed`), a field the patch type does not grant (`Patch::granted`) and a value that breaks a field's limit (`Patch::field_limits`) are an `Error::Config` or the 422 of `check_limits` before anything is sent; the three have defaults (nothing checked) and are filled by generated code of a core that writes them. A `Patch` that sets and adds nothing is refused by `Db::update` and `Txn::update`/`update_as` instead of being sent as an update that changes nothing. Refs OliviaDB/oliviadb#338, OliviaDB/oliviadb#339
- A filtered listing's page can be empty and still have a `next`: `List::limit` documents `limit` as the nodes examined (a page size for `count`/`sum`/`min`/`max`), and tests cover `List::iter` and `List::pages`. (Correction in 0.5.5: this entry first said 0.5.4 made `iter` and `pages` follow such a page; they already did in 0.5.1. What 0.5.4 changed for Rust is `count` and the other aggregates over pages. `send()` returns one page, which can be empty with a `next`.) The `Page` redesign (items returned, opaque cursor) follows in 0.6.0. Refs OliviaDB/oliviadb#340
- `"2026-02-31".parse::<Date>()` is an error (it was `2026-03-03`), as are impossible timestamps (`24:61:99`); `Date::try_ymd` is the checked constructor, and `Date::ymd` panics on an impossible date instead of rolling it over (`ymd(2026, 13, 0)` was `2026-12-31`). Refs OliviaDB/oliviadb#341
- `testing::OliviaDbContainer` takes its host ports and a Docker container name: `ports(http, native)`, `port_range(from, to)` and `name(name)` (the ports were always random in 20000-29999 and the container had no name). Refs OliviaDB/oliviadb#119
- `db.lookup(...)` on an index that is not unique returns every hit: it follows the server's `next` page by page (150 hits were 100: the first page was kept and the cursor dropped); a `next` that does not advance is an error. Refs OliviaDB/oliviadb#306
- A change stream does not fail on the change of an erased data subject: the CHANGE frame has no node (the erased flag and the node's path, type and key after `parent`, `native-protocol.md` 6.2), and `Change::to_json` gives the HTTP record with `"erased": true`, no `before` or `after`; it failed with "a change without a node" at the same frame at every resubscribe. Refs OliviaDB/oliviadb#308 (Correction in 0.5.5: this needs a server of 0.5.4 or later; a 0.5.2 server sends the frame without them, which 0.5.4 clients failed on. 0.5.5 reads both.)
- A tree read that the server cut (`each`, or the 1000 nodes of a tree) leaves `is_tree` false in the typed models (`Raw::is_tree`), so an empty child list of a cut tree is no longer read as "no children"; `send_cuts` and `Raw::cuts` give the cut listings and where each goes on. Refs OliviaDB/oliviadb#266
- `load_ndjson` (also the container's and a fresh tenant's) and `insert_many` (`send` and `send_async`): a batch that the default `txn scope aggregate` refuses because it writes several aggregate records (403, nothing applied) is sent again as one transaction for each run of the same root, so a fixture or a bulk insert of several roots loads instead of failing whole. Refs OliviaDB/oliviadb#269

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
