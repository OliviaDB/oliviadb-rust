# Changelog

Notable changes of the `oliviadb` crate, in the format of
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[Semantic Versioning](https://semver.org/) (`oliviadb-spec` `COMPATIBILITY.md` maps them to
server releases).

## [Unreleased]

## [0.6.13] - 2026-12-25
Released with the server 0.6.13. The DL/I library that `oliviadb-dli` loads and the engine behind
`oliviadb-embedded` are the 0.6.13 core: see the
[release notes](https://docs.olivia-db.com/latest/release-notes/). The client code does not change.

### Security

The server and the embedded engine of 0.6.13 fix security problems; the advisories are on the
[advisories page](https://github.com/OliviaDB/oliviadb/security/advisories). The client code has no security fix.
Some requests that 0.6.12 answered are refused now; read
[Upgrading to 0.6](https://docs.olivia-db.com/latest/upgrade-0.6/) before you upgrade the server.

## [0.6.12] - 2026-12-24
Released with the server 0.6.12. The DL/I library that `oliviadb-dli` loads and the engine behind
`oliviadb-embedded` are the 0.6.12 core: see the [release notes](https://docs.olivia-db.com/latest/release-notes/).
The client code does not change.

### Security

The server and the embedded engine of 0.6.12 fix security problems; the advisories are on the
[advisories page](https://github.com/OliviaDB/oliviadb/security/advisories). The client code has no security fix.

## [0.6.11] - 2026-12-24
Released with the server 0.6.11. The DL/I library that `oliviadb-dli` loads and the engine behind
`oliviadb-embedded` are the 0.6.11 core: see the [release notes](https://docs.olivia-db.com/latest/release-notes/).
The client code does not change.

### Security

The server and the embedded engine of 0.6.11 fix security problems; the advisories are on the
[advisories page](https://github.com/OliviaDB/oliviadb/security/advisories). The client code has no security fix.

## [0.6.10] - 2026-12-24
Released with the server 0.6.10. The DL/I library that `oliviadb-dli` loads and the engine behind
`oliviadb-embedded` are the 0.6.10 core: see the [release notes](https://docs.olivia-db.com/latest/release-notes/).
The client code does not change.

### Security

The server and the embedded engine of 0.6.10 fix security problems; the advisories are on the
[advisories page](https://github.com/OliviaDB/oliviadb/security/advisories). The client code has no security fix.

## [0.6.9] - 2026-12-23

Released with the server 0.6.9. The DL/I library that `oliviadb-dli` loads and the engine behind
`oliviadb-embedded` are the 0.6.9 core: what it refuses and
does differently is in the [release notes](https://docs.olivia-db.com/latest/release-notes/) and
[upgrade notes](https://docs.olivia-db.com/latest/upgrade-0.6/). The client code changes only in the
dependency below.

### Fixed (fresh installs)

- `ureq` is taken below 3.6. Since ureq 3.6.0 a fresh install of 0.6.8 also built `aws-lc-rs` (C
  code), and rustls then had two crypto providers: a program's own `rustls::ClientConfig::builder()`
  with `ring` alone panicked, unless the program installed a default provider.

### Security

The server and the embedded engine of 0.6.9 fix security problems; the advisories are on the
[advisories page](https://github.com/OliviaDB/oliviadb/security/advisories). The client code has no security fix.

## [0.6.8] - 2026-12-23

### Fixed (high availability behind one address)

- A request that a standby, or a node that is shutting down, refused (503) is sent again on a new
  connection. Behind one address for both nodes of a pair (a Kubernetes Service, a TCP load
  balancer) it was sent on the kept connection, which stays with the node that refused, until the
  retries ran out.

### Fixed (a model with a changed key)

- A model whose key was changed after it was read, so that its `path` names another key, is not
  written to that record: `node()` gives a handle whose requests return `Error::Config` naming both,
  before anything is sent. Regenerate the code with `oliviadb codegen` 0.6.8 and update the client
  together. A `path` set to another record's with the same key is still taken as it is (0.7.0 refuses
  it). Refs OliviaDB/oliviadb#557

### Fixed (licence files)

- Every crate carries `LICENSE` and `NOTICE`. Refs OliviaDB/oliviadb#953

### Fixed

- A read sent as `POST` through the generic transport (aggregate search and batch get of the typed queries, generated
  clients) that got no answer was an unknown outcome. It is sent again like a `GET`, to another node when there is
  one. Any read that got no answer from every try is a retryable `unavailable` (503) instead of `Error::Io`, which
  said the outcome was unknown. Refs OliviaDB/oliviadb#969
- Native client: a certificate that is not trusted is no longer a retryable error (`Error::retryable` is false). Refs OliviaDB/oliviadb#944
- A reference text with a bad percent escape or escaped bytes that are not UTF-8 is refused when it is read; `Ref::key_parts` and `v2::Ref::key` of such a hand-made text have no parts. Before, it read as another key. Refs OliviaDB/oliviadb#572
- `EventStream` no longer hands out the server's `error` event (a drain at SIGTERM, a lost credential): a retryable one is resumed after the last event like a dropped connection, another is returned as an error. A stream that resumes before its first event resumes after the start the server fixed. Refs OliviaDB/oliviadb#939

## [0.6.7] - 2026-12-22

### Fixed

- Native protocol frame decoding rejects malformed descriptors and field/key encodings (including out-of-range presence bit positions, overflowing field or fixed-string offsets, over-wide packed decimals and format-2 integer keys, and out-of-range decimal scales) as `Error::Decode` or `None` instead of arithmetic or shift overflow.

## [0.6.6] - 2026-12-22

No functional change. Released with the 0.6.6 server, whose `oliviadb codegen` and documentation name client version
0.6.6.

## [0.6.5] - 2026-12-22

No functional change since 0.6.4. Released so that code generated by the 0.6.5 server (`oliviadb codegen`) and the
0.6.5 documentation, which name client version 0.6.5, resolve from the registry. Refs OliviaDB/oliviadb#860

## [0.6.4] - 2026-12-21

0.6.4 is the release of 0.6.2, 0.6.3 and 0.6.4 together: their changes are listed below.

### Fixed

- The `Error::Io` of a keyed transaction whose resend failed names each cause once (it repeated `connection failed after sending:` and `not sent:`). Test: `oliviadb/tests/native_lost_answer.rs`. Refs OliviaDB/oliviadb#659

### Added

- `Client::state_clear(namespace)` (OliviaDB/oliviadb#538): deletes exactly one namespace (not the ones below it) in one request and all or nothing on a 0.6.2 server (`state_delete` with `all`), as `state_clear` of the Python client; a server that answers 422 `unknown argument` gets the per-document delete. Test: `oliviadb/tests/state_clear.rs`.
## [0.6.1] - 2026-12-20

### Changed

- The repository is REUSE 3.3 compliant (`REUSE.toml`, `LICENSES/`, a `reuse lint` step in `check.sh` and CI) and has a REUSE badge.

### Fixed

- `testing`: the keys of `OliviaDbServer` and `OliviaDbContainer::add_key`/`add_key_with` are written with the 0.6 member `scopes` and default to `read`, `write` (they were `profiles: ["read", "memory"]`, the deprecated names). New `OliviaDbServer::scopes(&[..])` and `ready_timeout(Duration)` (default 20 s, was fixed; the message names it). The ephemeral server and container now say they need OliviaDB 0.6.0. Refs OliviaDB/oliviadb#571
- `Native::reconnecting*`: a transaction under an `idempotency_key` whose answer was lost (the connection ended after the request) and that could not be sent again (the new connection failed) was `Error::Connect` ("nothing was sent") though the first copy may have committed. It is `Error::Io` now (`outcome_unknown()`), with both causes in the message. A request that never left stays `Error::Connect`. Refs OliviaDB/oliviadb#659

### Fixed

- The test server helper `tools/spawn-server.py` wrote `instance.json` in place, so a test that read it under load could see half of it; it is now written to a temporary file and renamed (a test in `tools/test_spawn_server.py` stops the writer half way and looks at the file).
- `Written::outcome()` / `outcomes()` / `op()` and `ops` were empty for the plain `db.insert(..).send()`, `db.update(..).send()` and `db.delete(..).send()`: those routes answer `{"path", "version"}` or `{"deleted", ...}` with no `results[].op`. `ops` now holds the operation the client sent (`insert`, `update`, `delete`) when the answer names none; an answer that names its results (a transaction, a guarded write) is read as before. Refs OliviaDB/oliviadb#569
- `testing::OliviaDbServer`: `port_range(from, to)` includes `to`, as the error message read (`port_range(18596, 18597)`, two ports, starts a server; the pick was from `[from, to)` and failed with `no free port in 18596-18596`), `to` may be 65535; the error of a range without free ports names `OliviaDbServer`, not `OliviaDbContainer`. `stop()` and drop end the server with SIGTERM (and a kill after 10 s) instead of a kill, so the server removes its own ephemeral directory with its `master.key` from `$TMPDIR` (a kill left `oliviadb-ephemeral-<pid>-<hex>` behind after every run). `OliviaDbContainer::port_range` stays `[from, to)`, as its documentation says. Refs OliviaDB/oliviadb#571

## [0.6.0] - 2026-12-18

### Added

- `dsl::Ref::key()` gives the typed key of the target (`Keyed`, generated `<Type>Key`; `Result`), the decoded parts are `Ref::key_parts()`, and `dsl::Ref` no longer implements `Default`. Upgrade: rename `r.key()` to `r.key_parts()`; hold `Option<Ref<T>>` where a default is needed. Refs OliviaDB/oliviadb#344
- `Ref::key()` (also on `v2::Ref`): the target's key parts decoded, in order across the levels, to compare with the target's own key without decoding by hand. `Ref::is_none` is deprecated: no reference is `None` of an optional field (the server writes null) and a required reference is never `""` (the server refuses it); an empty text is still read. Upgrade: replace `r.is_none()` by matching the `Option<Ref<T>>`. Refs OliviaDB/oliviadb#344
- `Ref::to(&path)`: a reference built from a typed node path, whose key parts are percent-encoded, so it equals the reference read back and a key with a space, `,` or `/` needs no encoding by the caller (before, only `Ref::new(raw text)`, which over HTTP failed with `invalid uri character` for a raw `S 1`). `Ref<T>` no longer requires `T: Debug + Clone + PartialEq + Default` for its own `Debug`, `Clone`, `PartialEq` and `Default`. Refs OliviaDB/oliviadb#344
- `StatePut::expected_revision` (the state document's counter is its revision); `expected_version` stays as the deprecated name and is sent as `expected_revision`; setting both is an error. Refs OliviaDB/oliviadb#257
- `v2::Find`, `FindAnswer`, `FindHit`: the runtime of the typed `find` that generated v2 code (`oliviadb codegen --api 2`) builds for each index a profile may use; reads the answer of `GET /v1/find/{type}` into the generated model. Refs OliviaDB/oliviadb#114.
- `Native::find(type, by, key, params)`: ask a node type by the value of its fields (native route `FIND`, `GET /v1/find/{type}`); the server chooses the index. Refs OliviaDB/oliviadb#114.
- `Client::find` (HTTP, `GET /v1/find/{type}`) and `native::AsyncNative::find`: the same question on the HTTP client and the tokio native client; FIND is a read, so a request is sent again as any read is. Refs OliviaDB/oliviadb#114.
- `dsl::Outcome` (`Inserted`, `Updated`, `Deleted`, `Unchanged`, `Checked`; non-exhaustive) with `Written::outcome()` and `Written::outcomes()`: what the operations of a write did, instead of comparing `w.op()` with a string; a word this client does not know is `None` (`ops` still holds it). Refs OliviaDB/oliviadb#356
- `Db::insert_all(c, items)`: `insert_many` with chunks of `TXN_DEFAULT_RECORDS` (16, the records a transaction may write when the profile names no `max`), so a load into a default profile is not refused with 413 and sent again in halves; a profile with a larger `max` takes `.chunk(n)`. Reading the bound from the server's capabilities is not done yet. Refs OliviaDB/oliviadb#360
- **Breaking:** `Db::update` returns an `Update` builder that sends at `.send()` / `.send_async()` (`update_async` is gone), with `.guards(Guards)`; the generated-code tests of the core call `db.update(..).send()`. Upgrade: add `.send()` to every `db.update(..)` call; the compiler flags the ones missed. Refs OliviaDB/oliviadb#360
- `List::desc()` (reverse key order, kept by `next`), `List::from_key(..)`, and `List::group_by(&[fields])` / `group_sum(&[fields], field)` / `group_by_async`: the counts (and exact sums) per value of one to four fields in one read, pages merged, as `Group { key, count, sum }`. Refs OliviaDB/oliviadb#324
- `Problem::op_index()` and `reason()` (also on `Error`): the place of the refused operation in a transaction and the server's stable word for why (`exists`, `unique-index`, `referenced`, `changed`, ...). `Members` has the two new public fields (`op_index`, `reason`): code that builds a `Members` with a struct literal adds `..Default::default()`. Refs OliviaDB/oliviadb#326, Refs OliviaDB/oliviadb#330
- `as_of_time(SystemTime)` on `Db::get`, `get_many`, `list` (so on `count`, `sum`, `min`, `max`) and the untyped get: the instant is sent as RFC 3339 in UTC to the millisecond (`dsl::rfc3339_utc`), the server answers with the newest state at that time. Refs OliviaDB/oliviadb#325
- `Db::txn_keyed(key, f)` and `txn_async_keyed`: a transaction under an idempotency key (1 to 255 characters, else `Error::Config` before a request): the key is in the body (and the native parameter `idempotency-key`), a request that got no answer is sent again under it (`Transport::send_idempotent`, new with a default of `send`; `Client` and the native client send it again), and `Written::replayed` (new field) says whether the server answered with the stored result. Refs OliviaDB/oliviadb#322
- `Refusal` and `Error::refusal()` / `Problem::refusal()`: why a write was refused as an enum with typed members (`Condition { name, phase, op_index, path }`, `Stale`, `CheckFailed`, `Exists`, `Unique { index, existing, .. }`, `Referenced`, `IdempotencyConflict`, `NotFound`, `Forbidden`, `NotYetVisible`, `Gone`, `TooLarge`), and the accessors `op_index`, `path`, `reason`, `phase`, `condition_name`, `condition_index`, `since`, `scope` on `Problem`. `Db::txn` does not run its closure again after a `condition-failed`. Refs OliviaDB/oliviadb#326
- Conditions stated in the write: `dsl::Guards` (`where_`, `where_named`, `after`, `after_named`, `if_version`, `aggregate`, `returning`, `returning_all`) with `Db::update_guarded`, `update_guarded_async`, `Txn::update_guarded`, `Txn::delete_guarded` and `Delete::guards`, and `dsl::Operand` (`field`, `lit`, `negated`, `minus`, `plus`, `coalesce`) for a comparison of a field with another; at most 16 conditions, faults are `Error::Config` before a request. Refs OliviaDB/oliviadb#321
- `Native` sends a request again while the server answers 503 `busy` (no worker free; the request was not run), for 10 s by default with a pause of 50 ms growing to 1 s, as the Python, TypeScript and Java clients do; `Native::busy_retry(Duration)` changes the wait (zero: not at all). Refs OliviaDB/oliviadb#262.

### Changed

- **Upgrade note:** `dsl::Written` has a new public field `replayed: Option<bool>`; code that builds a `Written` with a struct literal, or matches it without `..`, must add it. `Transport` has a new provided method `send_idempotent`; an implementation that wraps another transport should forward it. Refs OliviaDB/oliviadb#322
- **Upgrade note:** `Members` (the extra members of a `Problem`) has new public fields (`op_index`, `path`, `reason`, `phase`, `condition_name`, `condition_index`, `since`, `scope`); code that builds a `Members` with a struct literal must add them or use `..Default::default()`. Refs OliviaDB/oliviadb#326

### Fixed

- `Written::path` of a write of one operation (a `put`) is the path of its result instead of `None`. Refs OliviaDB/oliviadb#275.
- The legacy `Decimal` (`oliviadb::dsl`) implements `Eq`, `Ord` and `Hash` by value (`1.5 == 1.50`, one hash for every scale), so it can be a key of a map or a set; comparison no longer fails for a pair whose scales cannot be brought together in 128 bits (it was `None`). `v2::Decimal` is the type with checked arithmetic. Refs OliviaDB/oliviadb#341

- `Db::txn` (and `txn_async`) does not send again a request it just had refused: a closure that builds the same operations (a version the caller gave `unchanged_since`) returns the 412 after one request, not `TXN_RETRIES + 1`. Refs OliviaDB/oliviadb#262.
- A lookup range bound (`from`, `to`) and a listing's `to`/`prefix` take a typed value: `.from(Date::ymd(2026, 3, 1))`, `.to(100_i64)`, also `Timestamp` and `Decimal`. Refs OliviaDB/oliviadb#262.
- `insert_many` (and the async and testing paths that share its batching): a chunk above the profile's `txn scope ... max N` bound, refused with 413 `txn-too-large` and nothing applied, is sent again in halves instead of ending as `Ok` with every item failed. Refs OliviaDB/oliviadb#269.

### Added

- `testing::OliviaDbServer`: an `oliviadb-server` process in its ephemeral mode with the connection side of `OliviaDbContainer` (`http()`, `connect()`, `ca_file()`, `key()`), `port_range` and `name`, no Docker; `stop()` or a drop removes its directory. Refs OliviaDB/oliviadb#119
- Code-first: `#[olv(field = N, optional)]` and a field of type `Option<T>` (`T` gives the type) declare an `optional` field; a key part cannot be optional. `schema::FieldDesc` has a new `optional` field. Refs OliviaDB/oliviadb#272
- The typed `ChangeStream` of `Db::watch(..).stream()` / `stream_async()` has `start_position()` and `start_confirmed()`: where the server fixed the start; `None` against a server older than 0.6. Refs OliviaDB/oliviadb#379.
- Change streams wait for the server's acknowledgement: HELLO offers `change_started=1`, `Native::changes` and `AsyncNative::changes` return after `STARTED` and expose `start_position()` / `start_confirmed()`; `Client::change_stream_started` does the same for the event stream's `started` event (waits `STARTED_WAIT` for a server that sends none). A write made after the call returns is on the stream; against a server without the acknowledgement the start is unconfirmed and the behaviour is as before. Refs OliviaDB/oliviadb#379.
- `oliviadb::v2`, the start of the 0.6 typed facade, beside the unchanged `oliviadb::dsl`: `Version` (opaque, unsigned 64-bit, canonical text, no default; a JSON member is read without rounding: a string, or a number that `serde_json` holds as an exact unsigned integer), `Decimal` (exact, private arbitrary-precision backing up to the schema's 63 digits, value equality and normalised hash, checked arithmetic, no `i128`) and `Reported<T>` (a value of a write result that may be omitted, undecodable or unreported). The crate depends on `num-bigint` and `num-traits` for it. Refs OliviaDB/oliviadb#349, OliviaDB/oliviadb#341, OliviaDB/oliviadb#356
- `oliviadb::v2::keytext` (key text: each part percent-encoded once by the RFC 3986 unreserved set with `~` also encoded, parts joined by `,`, levels by `/`, a parser that refuses text that does not round-trip), `oliviadb::v2::retry` (the single controlling retry layer of design 9.4: an `Attempt` a transport must hold before any send, one deadline, send ceiling, server delay as a floor, unknown write outcomes never replayed) and `Version::member` (a missing version is an error). Refs OliviaDB/oliviadb#344, OliviaDB/oliviadb#351.

## [0.5.5] - 2026-12-16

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
- Rust code generated by any codegen before 0.5.5 (0.5.4 included) reads an optional field an older layout lacks as `Some("")` until it is regenerated (OliviaDB/oliviadb#316).
- The docs of `List::send` say that it returns one page, which can be empty and still have a `next` (an empty page is not the end). Refs OliviaDB/oliviadb#340
- The Rust `live_server` tests wait until `instance.json` of the server they spawned parses as a whole (bounded at 30 s) instead of reading it as soon as it exists, which gave a serde EOF under load. Refs OliviaDB/oliviadb#347
- A typed call refuses a path that does not name its model's type (`Path::require_type`, `Error::Config`, nothing sent): `Path::from_text(&hit.path)` of another type or level can no longer steer a get, update or delete. Refs OliviaDB/oliviadb#343
- `List::stream_async()` returns a `ListStream` with `next().await`, not an `Iterator` whose `next()` blocked or panicked on the runtime thread. Refs OliviaDB/oliviadb#347
- `Db::txn_with(retries, f)` and `txn_async_with` make the retry count a per-call setting, `Txn::attempt()` gives the number of the run, and the docs say that the closure may run again after a 412 (keep side effects out of it) and that `Txn::get` is not part of the transaction. Refs OliviaDB/oliviadb#351
- An update, delete, `update_as` or `update_checked` of a path addressed by position (`Twin::At(n)`, `@n`) is refused with `Error::Config`: it names whichever child is n-th when the write arrives, so two concurrent "delete the first note" deleted two notes. Address the child by `Twin::Ord`. Refs OliviaDB/oliviadb#352

## [0.5.4] - 2026-12-16

Not published as a whole: the core release, the engine crates, Maven Central and PyPI were not built (the macOS release runners were unavailable). Everything listed here ships in 0.5.5.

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
