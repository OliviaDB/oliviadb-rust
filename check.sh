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
step build
cargo build --locked --all-targets
cargo build --locked --no-default-features -p oliviadb
step "live server"
python3 -m unittest tools/test_free_port.py  # the test server's port (tools/free_port.py)
. tools/test-server.sh
export OLIVIADB_REQUIRE_SERVER=1
step "DL/I library"
. tools/dli-lib.sh
step tests
cargo test --locked --no-fail-fast
step "native example"
cargo run --locked -p oliviadb --example native_shelf
step clippy
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --no-default-features -p oliviadb -- -D warnings
step rustfmt
cargo fmt --check
step licences
python3 tools/licenses.py
echo
echo "check.sh: all checks passed"
