# Changelog

Notable changes of the `oliviadb` crate, in the format of
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[Semantic Versioning](https://semver.org/) (`oliviadb-spec` `COMPATIBILITY.md` maps them to
server releases).

## [Unreleased]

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
