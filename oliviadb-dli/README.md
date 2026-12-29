<!-- SPDX-License-Identifier: Apache-2.0 -->
# oliviadb-dli

DL/I calls from Rust on OliviaDB: open a store, import DBDGEN and PSBGEN source, schedule a
program on a PSB and make its calls (GU, GN, GNP, the hold forms, ISRT, REPL, DLET, and the
system service calls) with I/O areas and segment search arguments, as an IMS program does
through its PCBs.

```rust
use oliviadb_dli::{Library, Runtime, Ssa};

let lib = Library::load()?;                       // OLIVIADB_DLI_LIB, else the system search path
let sys = lib.open("./store", true)?;
sys.load_library("./dli")?;                       // PARTDB.dbd, PARTPSB.psb
let mut prog = sys.schedule("PARTPSB", Runtime::AsciiBigEndian)?;
let mut io = vec![b' '; prog.io_size(1)];
let ssa = Ssa::new("PART").qual("PARTNO", "=", b"P001").build()?;
let status = prog.call(1, "GU", &mut io, &[&ssa])?;
assert!(status.is_blank());
println!("{} {:?}", String::from_utf8_lossy(&io), prog.pcb(1)?.key_feedback());
prog.terminate()?;                                // commit; dropping the program backs out
```

## Through a server (client mode)

With OliviaDB 0.1.1 (C ABI 14) a program can run its calls in an `oliviadb-server` that holds the
store, beside other programs and network clients, isolated from them by the server's locks:

```rust
use oliviadb_dli::{ConnectOptions, Library, Runtime};

let lib = Library::load()?;
let opts = ConnectOptions { key: Some(api_key), ca_file: Some("ca.pem".into()), ..Default::default() };
let sys = lib.connect("dli.example.com:7655", &opts)?;   // or "unix:/run/oliviadb/dli.sock"
sys.load_library("./dli")?;                               // checked against the server's library
let mut prog = sys.schedule("PARTPSB", Runtime::AsciiBigEndian)?;
// calls as above; a lost connection is Error::Lost, then sys.outcome() for the last commit point
```

`Library::open` binds to a server too when `OLIVIADB_DLI_SERVER` is set. See
<https://docs.olivia-db.com/> ("DL/I programs").

## Errors

A refusal of the library is `Error::Library`. `is_store_damaged()` says that the store's directory is
damaged or incomplete (restore it, do not try again), with `damaged_path()`; a DL/I server's refusal
has `http_status()`, and a 403 has `missing_scope()`, `oliviadb.read` or `oliviadb.write`.
A database mapped with `map_database` whose directory holds a store's files but no `CURRENT` is
refused by the mapping (a library of 0.7.1 or later; an earlier one refuses the first `schedule` that uses it). A
mapped directory that does not exist is a new, empty database: check the path before you map it.

## HDAM databases

IMS places the roots of an HDAM or PHDAM database with the randomizing module its DBD names in
`RMNAME=`. The library includes no vendor module: a database whose module is not registered is
refused when first used (AO), and the error names the module. `system.register_olvhash1("*")`
(or the module's name instead of `*`) chooses OliviaDB's own module, `OLVHASH1`: the data are the
same, an unqualified `GN` visits the roots in another order than IMS. Needs C ABI 15; in client
mode the server's `randomizers` setting decides.

## Call-site layouts

A host that compiled a program knows the record layout of the I/O area at each call (the
copybook of `CALL 'CBLTDLI' USING ... IO-AREA`). It gives that layout, with the copybook's text,
before the call:

```rust,ignore
// JSON of spec schema.md 4.1 with "source": {"kind": "copybook", "name": ..., "text": ...}
let n = prog.call_layout(1, &layout_json, None)?;   // PCB 1; no REDEFINES variant
prog.call(1, "ISRT", &mut io, &[&cust])?;          // the insert records layout n
```

The database's layout registry keeps the layout (the same layout keeps its number) and its
text; the next call's inserts and replacements record it. `Some(v)` names the REDEFINES variant
(1-based). It works the same in client mode, where the server registers it. Needs C ABI 16.
Without it, a write records the program's layout binding or the segment's default layout.

## The library

This crate does not contain OliviaDB's DL/I library: it loads `liboliviadb_dli` at run time
from the file the environment variable `OLIVIADB_DLI_LIB` names, else by its platform name
(`liboliviadb_dli.so`, `liboliviadb_dli.dylib`) through the system's library search path. The
library is in the OliviaDB release archives (GitHub Releases of OliviaDB/oliviadb, next to
`oliviadb-server`) and needs C ABI version 13 or later (OliviaDB 0.1.0); client mode needs 14 (OliviaDB 0.1.1).

## Release notes

What DL/I does is the library's, so the notes of the OliviaDB core releases
(<https://github.com/OliviaDB/oliviadb/releases>) apply to the `liboliviadb_dli` this crate loads.
The crate's own changes are in
[CHANGELOG.md](https://github.com/OliviaDB/oliviadb-rust/blob/main/CHANGELOG.md); API
documentation: <https://docs.rs/oliviadb-dli>.

## Licence

This crate is Apache-2.0. The library it loads, `liboliviadb_dli`, is not part of it; it comes
from the OliviaDB core, which is Apache-2.0 too.

## Character sets

`Program::call` and `Ssa` write names, function codes and operators in ASCII, for programs
scheduled with `Runtime::AsciiBigEndian` or `Runtime::AsciiLittleEndian`. A program scheduled
with `Runtime::Ebcdic` makes its calls with `Program::call_bytes` and SSAs in EBCDIC bytes of
its own; `call` refuses it.
