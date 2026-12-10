<!-- SPDX-License-Identifier: Apache-2.0 -->
# Rust examples

[Native shelf](../oliviadb/examples/native_shelf.rs) inserts, reads and deletes a record
of the SDK test server's `Shelf` aggregate. It checks the fields before printing the
record's path. Run it from the workspace with the test server settings:

```sh
cargo run --locked -p oliviadb --example native_shelf
```

Set `OLIVIADB_NATIVE_ADDR` and `OLIVIADB_API_KEY`; for a TLS listener also set
`OLIVIADB_NATIVE_TLS=1` and, for a test CA, `OLIVIADB_CA_FILE`. The reader needs both
read and write grants for that aggregate. The repository's `check.sh` starts the
test server and runs this program in CI.

> **Ask your agent:** Adapt the shelf example to our schema and run it using a
> profile that grants only the example's paths.
