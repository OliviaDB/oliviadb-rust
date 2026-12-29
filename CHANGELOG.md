# Changelog

Notable changes of the `oliviadb` crate, in the format of
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[Semantic Versioning](https://semver.org/) (`oliviadb-spec` `COMPATIBILITY.md` maps them to
server releases).

## [Unreleased]

## [0.7.1] - 2026-12-29

Released with the server 0.7.1. The DL/I library that `oliviadb-dli` loads and the engine behind
`oliviadb-embedded` are the 0.7.1 core: see the
[release notes](https://docs.olivia-db.com/latest/release-notes/)
and [upgrading to 0.7.1](https://docs.olivia-db.com/latest/upgrade-0.7.1/).

### Added

- The typed model has `save_if_version`, `update_if_version` and `delete_if_version`: the write happens only if the node was not
  written since a version the caller read earlier, such as the `ETag` of a former request. A node
  written since it, deleted and made again, or a version older than the server keeps is a
  concurrent update; a transaction run again keeps the caller's version. The version is that of
  the read, not a counter of the node: hand it back as it came. Refs OliviaDB/oliviadb#332.

### Fixed

- A native request that waited to be sent (the server's `max_streams` requests in flight, for
  example held by change streams, or another request still being written) waited without limit or
  past the connection's timeout. It now fails with `Error::Connect` ("timed out before the request was
  sent") when the timeout passes. A write already on the wire is still bounded by the connection's
  write limit.
- A write that the server committed is no longer reported as failed when the returned node cannot be
  read (an enum value the struct does not have, a value that does not fit): `save`, `save_by_field`
  and the other saves returned the decode error, and a caller who repeated made the change twice. They
  return the receipt; `Receipt::value` returns the error, which says that the change is committed and
  must not be repeated, also for a receipt of `txn_result`. The value that was saved is stale.
- The blocking `Client` keeps up to 128 idle connections per node (ureq's default kept 3): with more
  than 3 concurrent callers it closed and opened connections in normal operation (hundreds for
  2,000 requests), and a busy program could use up its local ports.
- Every read of a reference to a node whose key holds `:` (`urn:isbn:1`, a time) failed with
  "key text has the raw character ':'", and so did the replay of a keyed `run_txn` that wrote such
  a key. Key text now keeps `:` as the server writes it; `%3A`, which earlier clients wrote, is
  still read, and text you stored compares unequal to the new form. Refs OliviaDB/oliviadb#344
- For a 504 the server marks retryable (`remember` with `step_id`), `outcome_unknown()` is now true
  and the kind is `ErrorKind::OutcomeUnknown`; `retryable()` stays true. Code that matched the
  earlier kind for it matches `OutcomeUnknown`. Refs OliviaDB/oliviadb#1230.
- Once a copy of a write was answered 504 `outcome-unknown` or got no answer, retries that
  subsequently give up on 503/429/401 or transport failures now end as outcome unknown with the
  last refusal in its text (including `remember` with `step_id`, keyed writes, and transactions
  with an `idempotency_key` over HTTP, native, and async native transports). Refs
  OliviaDB/oliviadb#1230.
- An operation added after the transaction was sent is refused, as in API 1 (`v2::db::Txn`, and a
  `model::Tx` handle kept while its run is committed). Refs OliviaDB/oliviadb#107
- `state_put` sends the revision guard as `expected_version`, the name every server release reads;
  the field stays `expected_revision`.

### Deprecated

- `oliviadb::dsl::Db` and `oliviadb::aio::AsyncDb` (API 1 entry points) are marked
  `#[deprecated(since = "0.7.1")]` (kept working through 0.7): use your structs as the model
  (`oliviadb::model::EntityDb`) or `oliviadb codegen --api 2` (`oliviadb::v2::Db` /
  `oliviadb::v2::AsyncDb`). Refs OliviaDB/oliviadb#975
- `StatePut::expected_version` is marked `#[deprecated(since = "0.6.0")]`: use `expected_revision`.
  Refs OliviaDB/oliviadb#975

### The embedded database (cargo feature `embedded`)

- `embedded::Embedded`: a database in your own process, temporary (`open`) or in a directory
  (`open_at`, `backup`, `restore_backup`); its `client(tenant, principal)` serves `EntityDb` and
  `v2::Db`. The library `liboliviadb_embedded_ffi` (C ABI 2) is loaded at run time; nothing is
  downloaded or built. Refs OliviaDB/oliviadb#975.

### Refused in words: a broken page cursor, an empty key

- `#[derive(oliviadb::Value)]` on a newtype struct now accepts `#[olv(ty = "...")]` (`string(n)`,
  `string(n chars)`, `bytes(n)`, `decimal(p, s)`, `int8`..`uint64`, `text`, `bytes`, `bool`,
  `float64`, `date`, `timestamp`) to set `Value::SCHEMA`, validate incoming wire values, and derive
  validating `TryFrom` (and `FromStr` for strings, decimals, and integers) returning
  `oliviadb::model::ValueError`. Plain newtypes without `#[olv(ty = "...")]`—or with
  `#[olv(ty = "...", no_try_from)]`—emit no `TryFrom`/`FromStr` so existing user conversions do not
  conflict. Refs OliviaDB/oliviadb#632
- `v2::Decimal::try_mul` and `round_to` (with the rounding names of the other clients): money
  arithmetic without another crate.
- A profile's settings are checked when the schema is written: a statement the schema language
  does not have (`txn scope cross max 100` without `records`) is refused by the program that declares
  it, not by the server at its start.
- A grant whose path ends wrong for its verb (`update Customer/{id}/Order`, `list Customer/{id}`) is
  refused when the schema is written, in the words the server uses at its start.
- A page cursor belongs to its listing. Its text carries a mark (`ol1.`) and a checksum of the listing
  (parent, node, index and its values, `from` and `to`, order, condition) and of itself. A cursor of
  another listing, and a text that was cut, changed or made up, is refused before anything is sent:
  `Error::Config`, whose `kind()` is `ErrorKind::InvalidRequest`. A web service answers 400. API 2 listings still take the cursors 0.7.0
  gave out. A 0.7.0 client does not read a new cursor: during a rolling upgrade, send the pages of one
  walk to one version. The checksum is no signature.
- A key part that is empty is refused before anything is sent. A read with an empty key was answered
  as a listing (403 about listing).

### Model: children that share a key, and children without one

A child that is not `unique` takes its place from the server (`Order/o-1~02`): the addresses of
receipts and fetched nodes now carry it, so `save`, `delete` and `get` reach that node and no
other. A `child` may now be declared without a `key` field (its key type is `()`); a root still
needs one.

### Deprecated: a keyed child that says neither unique nor duplicate

0.7 declares such a child `duplicate` and now says so when the schema is emitted; 0.8 will declare it
`unique`. Write the one you mean (`unique` or `duplicate`).

A child below a node that is not unique can no longer be sent with an unclear path: inside one
transaction, inserting it below a node inserted in that transaction is refused with a message that
says what to do.
### API 2 `Find::answer`

- `v2::Find::answer` reads both the canonical `shape=v2` answer (`items`/`node`) and the
  deprecated v1 shape (`results`/`root`). Refs OliviaDB/oliviadb#565

### Fixed: a test server whose port was taken

- `testing::OliviaDbServer` starts again on other ports, up to three times, when a port it chose was taken before the
  server bound it; with a range of just two ports it fails at once and says so.

### `state_delete` of one visibility

- Deleting a state document takes an optional `visibility` (`private` or `tenant`), for a key that has
  a document of each. A server before 0.7.1 refuses it with a 422 and deletes nothing. Refs
  OliviaDB/oliviadb#1195

- `oliviadb-dli`: a library that cannot be loaded is reported with the system loader's reason and the
  variable that names the file, `OLIVIADB_DLI_LIB`. Refs OliviaDB/oliviadb#1176.

### Plain tokio connection to a TLS port

- The tokio native client says that the port speaks TLS, and does not retry, when a plain
  connection reaches a TLS port (it could report a frame above `max_frame` and retry).

### A refused resend keeps the outcome unknown

- A write under an idempotency key whose first copy got no answer, and whose next copy could not
  connect or is refused (401, 429, 503), is `Error::Io` (`outcome_unknown()`) over HTTP and on
  reconnecting native connections, not the later copy's error: the first copy may have been
  applied. Refs OliviaDB/oliviadb#659

### A lost change stream

- The native `Changes` and `AsyncChanges` give a retryable error (503 `unavailable`) when the
  connection is lost; it was `Error::Io`, which is not retryable. Refs OliviaDB/oliviadb#1167

### `txn_result` against an older server

- A server before 0.7 is `Error::NotSupported` whatever its refusal says: the client reads the
  capability `txn.idempotency-lookup` instead of the answer's text. A 0.6.13 server answered a
  plain 422; the model API gave the 422 on every old server. Refs OliviaDB/oliviadb#1193

### Variants in the class model

- `#[derive(oliviadb::Variant)]` on an enum of cases and `#[olv(variant)]` on the field that holds it:
  the cases of a `variant on` are read, written and changed through the struct. Refs
  OliviaDB/oliviadb#634

### Typed node keys

- `node_key(NoteKey::TYPE, NoteKey::from_wire)` on a result and on a change record, and
  `v2::db::Txn::last_step` for the place of a step's result. Refs OliviaDB/oliviadb#356

### The release's SBOM

- The SPDX document of a release describes the packages of the release: each with its checksums,
  the runtime dependencies it declares, and the native libraries it holds with the crates linked
  into them. It no longer lists what is in the repository checkout (test pins, workflows). Refs
  OliviaDB/oliviadb#1123

### Results and change records

- `outcome()` on a result of a version 2 write (`OpResult`) and on a change record: `Inserted`,
  `Updated`, `Deleted`, `Checked`, `Read`, `Moved`, `Copied`, or `Other` with the word of a newer
  server. A change's replace is `Updated`. Refs OliviaDB/oliviadb#356
- `Twin::At(n)` is deprecated: a position names another node after a concurrent insert or delete.
  Name the child by `Twin::Ord`. Refs OliviaDB/oliviadb#352

### The typed layer in async code

- `v2::AsyncDb` (feature `async`): the methods of `v2::db::Db` under the same names, `async`, with
  `all` and `changes` as asynchronous streams. A dropped future sends no further request; a write in
  flight has an unknown outcome. Refs OliviaDB/oliviadb#354

### The model and the key's profile

- `model`: a struct with a field that the key's profile neither reads nor writes, or a masked field
  that is not a string, is refused when the handle first uses it; an answer that does not give a
  declared field is an error, never `None`; `NotFound` says when row rules may hide the node; no
  idempotency key is made where the profile keeps no results. `Native::catalog` and
  `AsyncNative::catalog` read the data catalog over the native protocol. Refs OliviaDB/oliviadb#626
### Many inserts with the typed layer

- `v2::db::Db::insert_many` and `insert_many_auto`: rows cut into transactions, an outcome for each
  row and each transaction, and with an idempotency key a repeat that stores every row once.
  Refs OliviaDB/oliviadb#354

### Documentation (classes as the model)

- The READMEs link the guides for the model. Refs OliviaDB/oliviadb#975.

#### `rust_decimal`, `chrono` and `time`

- Features of these names: `From`/`TryFrom` between their types and `Decimal`, `Date` and
  `Timestamp`, and their types as fields of a model. Refs OliviaDB/oliviadb#328

#### DL/I errors that can be told apart

- `oliviadb-dli`: `Error::is_store_damaged`, `damaged_path`, `http_status` and `missing_scope` say what
  a refusal of the library or a DL/I server is, so that a service does not read the message's text.
  Refs OliviaDB/oliviadb#1053

#### A token given as a function

- `Client::builder(..).token_fn(f)` and `TokenSource`: the access token comes from a function, kept
  until shortly before its `exp` and asked again after a 401; one refresh for parallel callers, and a
  refused request is sent once more when the function gives another token. Native and tokio
  connections: `connect_tcp_token`, `connect_tls_token`, `connect_unix_token`,
  `reconnecting_tcp_token`, `reconnecting_tls_token`; a reconnecting one moves to a new connection
  before the token ends, and typed change streams go on across it. New error `Error::Token`: the
  function gave none, nothing was sent. A keyed write whose answer was lost and whose resend is
  refused with 401 is now an unknown outcome. Refs OliviaDB/oliviadb#1153

#### The application's structs as the model

- `#[olv(model)]` beside `aggregate` or `child` makes a struct what `oliviadb::model` reads, writes
  and returns: `EntityDb` with repositories, addresses, `save` and `update`, transactions that run
  again when what they read changed, child collections, listings, unique and other indexes, declared
  conditions and results under an idempotency key. `#[olv(projection = Type)]` declares a read-only
  part of a node, `#[derive(oliviadb::Value)]` a newtype or enum field. `Error` has the model's
  variants. A struct without `model` is what it was. Refs OliviaDB/oliviadb#626

## [0.7.0] - 2026-12-25
Released with the server 0.7.0. The DL/I library that `oliviadb-dli` loads and the engine behind
`oliviadb-embedded` are the 0.7.0 core: see the
[release notes](https://docs.olivia-db.com/latest/release-notes/).

#### The error of an expired position can be named

- `oliviadb::PositionExpired`, what `Error::position_expired()` returns, is exported: it could
  not be written in a signature or a field.

#### A version of the version 2 types in the version 1 client

- `v2::Version` converts into `Version` (`.into()`), so it can be given to `as_of` and `if_version`
  of the version 1 client; there was no conversion. Refs OliviaDB/oliviadb#262

#### A batch above the request size limit is halved

- `insert_many` sends a batch the server refuses with 413 `body-too-large` again in halves, as it
  does for `txn-too-large`; only a node that is too large alone gets the error.
  Refs OliviaDB/oliviadb#1122

## A path a URL would rewrite is refused

- A raw path with `#` is refused and not sent: the part after it would be dropped and the request would name another node. Percent-encode it, as the typed calls do.

### Less in errors, and a warning for clear text

- The client's error texts and its rate-limit warning name the route without record keys and looked
  up values.
- A connection without TLS to a host other than this machine logs one warning: the key and the data
  go unencrypted.
### Transactions: what `read` guards

- `read` in a transaction guards the node it returns, not what is under it. The documentation said
  "or anything under it", which was not so. New: `unchanged_since_aggregate` (the node and everything under it; refused
  under `rows` rules and above 100,000 nodes).
- API 2, inside a transaction: the read the commit does not check is `peek` (it was `get` before the
  release). `read` is checked. The same word no longer means opposite things in two APIs; API 1 keeps
  `get`, unchecked, as released.

### Code-first schemas

- A line break or a tab in a `label` or `description` is written as `\n` or `\t`; before, `oliviadb schema check` refused the emitted file. Refs OliviaDB/oliviadb#1096

### Redirects are errors

- The HTTP client followed redirects, and after a 301, 302 or 303 sent a POST as a GET without its body, so a write could look done. No redirect is followed: it is `Error::Api` with the status and the `Location`. Refs OliviaDB/oliviadb#1096

### Added
- API 2: `Ref::to((&key,))` (keys root first) builds the value of a `ref` field from the typed key; the key of another node type does not compile (`v2::db::RefTo`, implemented by code of `oliviadb codegen` 0.7.0). Before, a `Ref` could only be read. Refs OliviaDB/oliviadb#335

### Changed (checks)

- `OLIVIADB_REQUIRE_LIVE=1 ./check.sh`: a test skipped for want of a server, an image or a library makes the run red; `tools/allowed-skips.txt` names the skips that stay, each with its reason.

### GSAM data sets

- `oliviadb-dli`: `System::write_dataset`, `read_dataset` and `set_dd_dataset`. `set_dd` takes a
  `Path` but means a data set name of the store, as its documentation now says. Refs
  OliviaDB/oliviadb#1162

### Changed

- Dependencies: `ureq` 3.6 (with the ring provider passed by the client, so no `aws-lc-rs` is
  built), `tokio` 1.54.2, `tracing` 0.1.45, `rustls` 0.23.49, `num-bigint` 0.5.
- API 2: `txn_result(key)` of `v2::db::Db`, the stored result of the transaction sent under an idempotency key, or nothing when none has committed, without writing (needs a server of 0.7). Refs OliviaDB/oliviadb#351
- API 2: transactions that read: `t.peek`, `t.read`, `t.unchanged_since`, `t.update_checked`, `t.check`, `t.update_as` with `t.insert_bound`, and `db.run_txn` (`run_txn_with`), which runs the closure again after a 412 for a version the run read itself. `v2::db::Txn` now has a lifetime parameter. Refs OliviaDB/oliviadb#351
- **API 2 writes compile only for what the profile grants** (`sdk-dsl.md` 3): `insert`, `insert_auto`, `put`,
  `update` and `delete` of `v2::db` take a draft or patch (`v2::db::Draft`, `Patch`) and the node's keys as a
  tuple, `(&customer, &account)`, whose last key carries `CanInsert`, `CanUpdate`, `CanDelete` or `CanPut`;
  they took `&[&dyn NodeKey]` and any `Fields`. `KeyType` has the key as a type parameter. Code generated by
  an older `oliviadb codegen --api 2` is generated again. Test: `tests/v2_db.rs`. Refs OliviaDB/oliviadb#355
- API 2: watching without API 1 code: the generated `watch_..` functions give what `v2::Db::changes` takes, with typed changes (`v2::Watching`). Refs OliviaDB/oliviadb#335
- API 2: `include` reads the records a page's reference field names (generated `...Include` values; needs `oliviadb` 0.7 codegen). Refs OliviaDB/oliviadb#335
- Code-first schema emitter (`oliviadb::schema` & `oliviadb::schema::cli`): support `--help`/`-h` (exit `0`), align exit codes (`0` ok, `1` failure, `2` usage, `3` schema/plan refused), refuse duplicate field numbers and key part names before invoking `oliviadb`, align emitted layout with `oliviadb schema fmt` (`history` before `subject`, profile defaults), support `name = "..."` on `#[olv(field)]` in `oliviadb-derive`, and pass the shared `conformance.olv` fixture. Refs OliviaDB/oliviadb#923
- **One state or a sign** (OliviaDB/oliviadb#324): `.snapshot(Snapshot::Required)` on a listing (both APIs) keeps the server's refusal of a profile without `as_of allowed`; `Page::one_state` and `one_state()` of the iteration say whether everything read came from one state. Without the option the behaviour is as before. `Page` has the new field `one_state`: a struct literal of it must name it.
- `check.sh`: fail on git-tracked files above 2 MiB (`tools/check_large_files.py`, with a short `ALLOW` list and unit test `tools/test_check_large_files.py`).
- `ErrorKind::TooLarge` for a 413 (it was `ErrorKind::Other`). Refs OliviaDB/oliviadb#326
- `txn` waits 1 ms to min(20 * 2^(k-1), 200) ms, drawn at random, before the k-th further run after a 412, so writers of one record no longer use up their runs against each other. Refs OliviaDB/oliviadb#351
- A 401 is an error of its own, `ErrorKind::Unauthenticated`, apart from the 403 of a grant. Refs OliviaDB/oliviadb#262
- **API 2 `Masked`** prints and serialises to JSON as the text the server sent (`serde::Serialize`) (OliviaDB/oliviadb#357).
- Documentation of listings with `where`: from the next server release `limit` is the most matches a page holds (before, the nodes examined). Paging is unchanged: follow `next` until there is none. Refs OliviaDB/oliviadb#340
- Idempotency keys on one-node writes: `.idempotency_key(k)` on `insert`, `update`, `delete` and `put`; a write without an answer is sent again under it, as a keyed transaction is. A custom `Transport` implements `send_keyed` for it (the default refuses). Tests: `tests/keyed_writes.rs`, `tests/v2_live.rs`. Refs OliviaDB/oliviadb#322
- **Behaviour change**, code generated by `oliviadb codegen` 0.7.0: a model whose `path` is not the one it was read with (`Account { path: other.path.clone(), ..mine }`, a changed key, or a model the program built) is not written to that record: `node()` gives a handle whose every read, write, watch, batch and transaction step returns `Error::Config` before anything is sent (a transaction with such a step is not sent even when the step's error is ignored), and `try_node()` returns that error at once; 0.6.5 wrote to the other record. A model has a new hidden field `sdk_origin`, filled by the SDK: `..model` copies keep it, a struct literal that names every field no longer compiles (use `..model` for a copy, the `New` type for an insert). `oliviadb::dsl::Path::usable` says why a path is refused. Regenerate the code and update the client together. Refs OliviaDB/oliviadb#557
- **A stale version the caller gave no longer runs the transaction function again**: `txn` runs it again after a 412 only when the run read the refused version itself (`t.read`, `t.update_checked`, or `t.get` with the version given to `unchanged_since`); a version from outside the run is refused at once, so the function's side effects do not happen twice. Tests changed because they expected the second run: `tests/txn_paths.rs` `retries_are_configuration_and_the_attempt_is_exposed` (now `a_version_from_outside_the_run_is_not_run_again`). `txn_result` on a server before 0.7 is `Error::NotSupported`. Refs OliviaDB/oliviadb#351
- `t.read(..)` in a typed transaction: a `get` that the commit checks (`unchanged since`); `Db::txn_result(key)`
  (and `txn_result_async`), the stored result of an idempotency key without writing; `Db::txn_value`, a
  transaction function that returns a value (spec `sdk-dsl.md` 3). Test: `tests/txn_reads.rs`, `tests/v2_live.rs`. Refs OliviaDB/oliviadb#351, OliviaDB/oliviadb#322.
- Code-first schemas need no field numbers: `#[olv(field)]`, with `renamed_from` and `removed` for renames and removals; `oliviadb` keeps the numbers in the schema's `.lock` file. `FieldDesc` and `NodeDesc` gain `renamed_from` and `removed`. Refs OliviaDB/oliviadb#877, OliviaDB/oliviadb#627.
- Typed reads: a field name that the server numbers differently from the generated code, under a layout the server never had, is a `SchemaMismatch` instead of being read by number (schema field numbers may now be assigned by the tools). Refs OliviaDB/oliviadb#877.
- One change stream on both transports (spec `sdk-dsl.md` 8): `db.watch(..).stream()` works over HTTP (a paged pull) as over the native protocol, is credit-controlled (the reader's pace is the flow control; `.buffer(n)`, default 256), has `position()`, resumes by itself after `stream-paused`, a lost connection or a busy server, and ends with `Error::position_expired()` when the history is gone. `v2::db::Db::changes` is the same call. `Native::changes` and `AsyncNative::changes` grant credit to a server that does it; `changes_buffered`'s capacity is then that credit. `Transport` has a defaulted `owned()` (a custom transport gives one to stream over HTTP). Tests: `tests/v2_live.rs`, `tests/change_stream.rs`. Refs OliviaDB/oliviadb#333, OliviaDB/oliviadb#354

- `Refusal::Unique` has `path`, the node written (the server names it from 0.7.0; `existing` is the node that holds the key); the members `path` and `existing` of 404 and 409 `exists` are filled by a 0.7.0 server. Test: `conflicts_by_reason` (`tests/typed_errors.rs`). Refs OliviaDB/oliviadb#326

### Fixed

- Native client: an offset or a length of a descriptor above 2^31 - 1, and a date or timestamp key part outside 64 bits, are protocol errors, as in the specification. Refs OliviaDB/oliviadb#967
- `native::Rows::to_json(false)` of a listing's answer is `Error::Config` saying to pass `true`: it gave the last node and dropped the others, and an empty listing was reported as a decoding error. Refs OliviaDB/oliviadb#952
- The native clients refuse a frame longer than `max_frame` (at least 1 MiB; four times that for a CHANGE and a result's last ROWS frame) at its header and close the connection. Refs OliviaDB/oliviadb#968
- `check.sh` runs `tests/testing_server.rs` and `tests/otel_context.rs`, which cargo skipped without their features, and lints with `--all-features`; clippy passes with `opentelemetry`. Refs OliviaDB/oliviadb#954
- A lost answer to a Mem0-compatible search or listing (`POST /v3/memories/search/` and the like) is sent
  again like other reads, not reported as an unknown outcome. Refs OliviaDB/oliviadb#1011
- One table for a request that fails on the way (spec `transport-errors.md`), for HTTP, the native clients and event streams:
  - a certificate, or a port that does not speak TLS (or does, for a plain connection), is `Error::Connect` and not retryable: nothing was sent (OliviaDB/oliviadb#1014);
  - a reconnecting native client tries the first connect and every request again for at least 15 s and 3 rounds (`Retry`, `reconnecting_with`, `reconnecting_tcp_with`, `reconnecting_tls_with`); a read that gets no answer then ends as a retryable 503 (OliviaDB/oliviadb#1009);
  - a keyed write is sent again under its key;
  - a refused credential at a native connect is the server's 401, not `0 about:blank`; errors name `host:port`; after an error that is not retryable an `EventStream` is over (OliviaDB/oliviadb#1015).
- The native client's pauses after a 503 `busy` are drawn from their upper half, so that callers refused together do not come back together. Refs OliviaDB/oliviadb#262
- **API 2 keys of several parts** were written into a path sorted by part name, so a key declared in another order named the wrong node; the declared order is used (`NodeKey::names`, which newly generated code states: generate again).
- `Where::with(field, Cmp::Eq, &operand)` is sent as `{"eq": operand}`; before, the server refused it with 422. Refs OliviaDB/oliviadb#321
- `dsl::Timestamp::from_str` now refuses a trailing decimal point with no fraction digits (`2000-02-29T00:00:00.Z`) and signed hour/minute/second components (`+1:00:00`, RFC 3339 5.6); `dsl::Decimal::from_str` refuses scales above 63 (`spec/schema.md`) and trailing decimal points (`5.`). Added `TryFrom` conversions both ways between `dsl::Decimal` and `v2::Decimal`. Tests: `tests/timestamp_parse.rs`, `tests/decimal_checked.rs`. Refs OliviaDB/oliviadb#341
- `string(n chars)` fields (`spec/schema.md` 4.17): the check before a write counts Unicode scalar values (`chars().count()`), not bytes, and a node written as `string(n)` is read by code whose type is `string(m chars)` (and the other way round) instead of `SchemaMismatch`. A `string(n,ebcdic(37))` limit, which was not checked, is. Test: `tests/v2_live.rs`, `dsl::tests`. Refs OliviaDB/oliviadb#647
- The `Db::txn_async` doc example updated a node with `NoteChange::default().title(..)`, the watch enum; it now uses a patch. Refs OliviaDB/oliviadb#358

### Added

- `Problem::expected_revision()` and `actual_revision()`: the two revisions of a state write's version conflict as `u64` (the problem document has them as decimal strings). Refs OliviaDB/oliviadb#984
- `Txn::update_as` takes the generated handle of an integer or decimal field (`ShelfFields::count()`) as well as its name: a field of another node type, or one without an `add` result, does not compile (trait `Addable`). Code that passes a string builds as before. Refs OliviaDB/oliviadb#262
- **A node with what is under it, API 2** (`sdk-dsl.md` 3.6): `v2::db::Db::get_tree` reads the generated subtree type from one state as a `Tree` (`value`, `version`, `cuts`, `complete`); `rest` goes on with a cut listing. Refs OliviaDB/oliviadb#353
- **API 2 totals** (`sdk-dsl.md` 3.5): `count`, `sum`, `min`, `max`, `avg` and `group_by` of a listing of the version 2 handle, with the generated field handles (`...Fields`); exact, folded page by page in one state unless the listing says `snapshot(Snapshot::Any)`. Refs OliviaDB/oliviadb#335
- **API 2 reads give the version** (`sdk-dsl.md` 3.4): `get_versioned` of the version 2 handle returns the node and its version (`Versioned`), which `if_version` of a later write takes. Refs OliviaDB/oliviadb#335
- **API 2 listings**: the generated `list_..` functions give a `v2::Listing` with typed `from`/`to`, `after(cursor)`, `limit`, `descending`, `where_`, `as_of`, `snapshot(Snapshot::Required)`; `Db::list`, `Db::next`, `Db::all` (OliviaDB/oliviadb#353).
- Declared conditions of code generated by `oliviadb codegen` 0.7.0: `Guards::require` (both APIs), `AccountCondition::of(&error)`; `Operand::field_of(&path, field)` compares with a field of another node; `Problem::conflicts()`. Refs OliviaDB/oliviadb#321, OliviaDB/oliviadb#326
- `Written::twin_id()`, `Position::before_twin` and `after_twin`; `Twin` can be compared. Refs OliviaDB/oliviadb#352.
- `XPath::from_text(text)` of code generated by `oliviadb codegen` 0.7.0 makes the typed path from the text a refusal (`existing`) or a lookup hit gives; another type is refused. Refs OliviaDB/oliviadb#356
- `Where::null`, which generated code offers as `x_is_none()` and `x_is_some()` on an optional field. Refs OliviaDB/oliviadb#280.
- The version 2 handle (`v2::db::Db`) has `get_many`, `lookup`, `search`, `vector_search` and the single `insert`, `update` and `delete`; `Native::vector_search`. Test: `tests/v2_live.rs` (scenario "reads").
- `dsl::Decimal::checked_new(unscaled, scale)`: refuses a scale above 63, which no `decimal(p,s)` has. Test: `tests/decimal_checked.rs`. Refs OliviaDB/oliviadb#341
- `dsl::year`, `month` and `day`: the computed keys of `List::group_by` and `group_sum` without a string. Test: `tests/v2_live.rs` (groups over pages, by month, under a range of two comparisons of one field). Refs OliviaDB/oliviadb#324
- v2 `Error::failed(&condition)`: a 412 `condition-failed` of a version 2 write is matched to the condition of the request by value, named or not. Test: `tests/v2_live.rs` (against a server). Refs OliviaDB/oliviadb#321
- v2 `IdempotencyKey::new(Op::Post, ref)`: the wire key `post:ref`, the same in every SDK; and a transaction under an idempotency key whose outcome is unknown (504, connection lost) is sent again under it, three times at most (also `Db::txn_keyed`). Tests: `tests/idempotency.rs`, `tests/v2_live.rs`. Refs OliviaDB/oliviadb#322
- v2 `Db::get_as_of`: a node as of a version or a `SystemTime`. Test: `tests/v2_live.rs`. Refs OliviaDB/oliviadb#325
- v2 `Db::put`, `Db::insert_auto` (an insert at `Type/+` whose key the server assigns, given the key's `KeyType`) and `returning` on inserts and puts (`*_returning`): the typed read takes its key from the answer's path. Test: `tests/v2_db.rs`. Refs OliviaDB/oliviadb#565
- `Txn::update_returning` and `Written::get`: the node an update answered (`returning`) as the generated model; `Model::KEY` lists the key parts. Test: `tests/returning_v1.rs`. Refs OliviaDB/oliviadb#320
- `v2::db::Cmp`, `Cond` and `Condition::of`: the typed `XCond` structs of `--api 2` code give the `Condition` of `Guards::where_` and `after`. Test: `tests/v2_db.rs`. Refs OliviaDB/oliviadb#565
- `v2::db::Fields::to_add`: the amounts a generated patch adds to numeric fields, sent as `add` of the update (an update may be only an add). Test: `tests/v2_db.rs`. Refs OliviaDB/oliviadb#565
- `oliviadb::v2::db::Db`, the database handle of `--api 2` code: `get`, `transaction` (`Txn::insert`, `update`, `update_returning`, `delete`, idempotency key), `update_returning` (the node back as the generated read type, `Written::get(&Handle)`), conditions (`Guards`: `where_`, `after`, `if_version`, `aggregate`, `returning`) and `find`, over HTTP or the native protocol; generated keys implement `NodeKey`, drafts and patches `Fields`. Test: `tests/v2_db.rs`. Refs OliviaDB/oliviadb#565
- A test of the codec against the specification's byte-level vectors (`conformance/native-frames.json`, a copy checked by `check.sh`): varints, frames, the request writer, DESCRIBE, ROWS (head, nodes, lists, masks, cuts, SEARCH and LOOKUP forms) and CHANGE. All conform. Refs OliviaDB/oliviadb#437
- `Timestamp` parses lower-case `t` and `z` and any number of fraction digits (past the sixth truncated, RFC 3339 5.6), has `Timestamp::now()` and converts to and from `SystemTime`. Test: `oliviadb/tests/timestamp_parse.rs`. Refs OliviaDB/oliviadb#341
### Deprecated

- `oliviadb::v2::retry` (the v2 retry controller): no client call uses it (a v2 call is sent once, a keyed one again under its key); it goes in 0.8. No replacement is needed.
- `dsl::Decimal::new`: it accepts any scale; use `checked_new` or `parse`. It keeps working. Refs OliviaDB/oliviadb#341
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
