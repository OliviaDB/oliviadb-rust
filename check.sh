#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Everything this repository checks: build, unit tests and the retry/failover tests on stub
# nodes, the contract tests and the generated typed client against a live OliviaDB server
# (tools/test-server.sh: OLIVIADB_SERVER_URL, OLIVIADB_IMAGE or OLIVIADB_CORE, default a
# server built from the core at ../oliviadb), the DL/I binding's tests on liboliviadb_dli
# (tools/dli-lib.sh), clippy, rustfmt, licences.
set -eu
cd "$(dirname "$0")"
step() { printf '\n== %s\n' "$*"; }
step "REUSE compliance"
if command -v reuse >/dev/null 2>&1; then reuse lint
elif command -v uvx >/dev/null 2>&1; then uvx --from 'reuse[charset-normalizer]' reuse lint
else echo "reuse not installed: skipped here (CI runs it)"; fi
step build
cargo build --locked --all-targets
cargo build --locked --no-default-features -p oliviadb
step "live server"
python3 -m unittest tools/test_free_port.py tools/test_spawn_server.py  # the test server's port (tools/free_port.py)
. tools/test-server.sh
export OLIVIADB_REQUIRE_SERVER=1
step "DL/I library"
. tools/dli-lib.sh
step "conformance copy"
echo "a5f3a98c3e850844ebdcadcb2f57cc93e31169f68e330550d53745d89b77b8b8  oliviadb/tests/conformance/value-text.json" | (sha256sum -c - 2>/dev/null || shasum -a 256 -c -)
step tests
cargo test --locked --no-fail-fast
cargo test --locked -p oliviadb --features async --test async_db
cargo test --locked -p oliviadb --features async --doc
cargo test --locked -p oliviadb --features async-tls --test native_async --test native_async_live
cargo test --locked -p oliviadb --features testing --lib testing
cargo test --locked -p oliviadb --features async-tls,tracing --test tracing_hook
cargo test --locked -p oliviadb --features testing --test testing_container  # needs OLIVIADB_IMAGE and docker, else skips
step "native example"
cargo run --locked -p oliviadb --example native_shelf
step clippy
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets -p oliviadb --features async -- -D warnings
cargo clippy --locked --all-targets -p oliviadb --features async-tls -- -D warnings
cargo clippy --locked --all-targets -p oliviadb --features testing -- -D warnings
cargo clippy --locked --all-targets -p oliviadb --features async-tls,tracing -- -D warnings
cargo clippy --locked --no-default-features -p oliviadb -- -D warnings
step rustfmt
cargo fmt --check
step licences
python3 tools/licenses.py
step "crates carry LICENSE and NOTICE"
python3 tools/check-crate-files.py
echo
echo "check.sh: all checks passed"
