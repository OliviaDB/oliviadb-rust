#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Everything this repository checks: build, unit tests and the retry/failover tests on stub
# nodes, the contract tests and the generated typed client against a live OliviaDB server
# (tools/test-server.sh: OLIVIADB_SERVER_URL, OLIVIADB_IMAGE or OLIVIADB_CORE, default a
# server built from the core at ../oliviadb), the DL/I binding's tests on liboliviadb_dli
# (tools/dli-lib.sh), clippy, rustfmt, licences.
set -eu
cd "$(dirname "$0")"
# OLIVIADB_REQUIRE_LIVE=1 (the runs before a push and before a release): a test that is skipped for
# want of a server, an image or a library makes the run red. tools/allowed-skips.txt names the skips
# that stay, each with its reason; tools/check_skips.py compares the output of this script with it.
if [ "${OLIVIADB_REQUIRE_LIVE:-}" = 1 ]; then
  : "${OLIVIADB_IMAGE:?OLIVIADB_REQUIRE_LIVE=1 needs OLIVIADB_IMAGE, an image of OliviaDB built from the core under test}"
  export OLIVIADB_REQUIRE_IMAGE=1 OLIVIADB_REQUIRE_CLI=1
  if [ -z "${OLIVIADB_SKIP_LOG:-}" ]; then
    python3 -m unittest tools/test_check_skips.py
    _log=$(mktemp)
    _rc=$(mktemp)
    { rc=0; OLIVIADB_SKIP_LOG=$_log sh ./check.sh 2>&1 || rc=$?; echo "$rc" >"$_rc"; } | tee "$_log"
    rc=$(cat "$_rc")
    [ "$rc" != 0 ] || python3 tools/check_skips.py "$_log" . || rc=1
    rm -f "$_log" "$_rc"
    exit "$rc"
  fi
else
  echo "check.sh: without OLIVIADB_REQUIRE_LIVE=1 a test without its server, image or library is skipped"
fi
step() { printf '\n== %s\n' "$*"; }
step "REUSE compliance"
# At release preparation (a release-* branch): no CHANGELOG entry of the next trunk was carried into the
# section being released without its change (tools/check_carried_entries.py).
python3 -m unittest tools/test_check_carried_entries.py
# The release SBOM describes the built packages (tools/release-sbom.py, OliviaDB/oliviadb#1123).
python3 -B tools/test_release_sbom.py
case "$(git rev-parse --abbrev-ref HEAD)" in release-*) git fetch -q origin && python3 tools/check_carried_entries.py ;; esac
if command -v reuse >/dev/null 2>&1; then reuse lint
elif command -v uvx >/dev/null 2>&1; then uvx --from 'reuse[charset-normalizer]' reuse lint
else echo "reuse not installed: skipped here (CI runs it)"; fi
step "large tracked files"
python3 -m unittest tools/test_check_large_files.py
python3 tools/check_large_files.py
step build
cargo build --locked --all-targets
cargo build --locked --no-default-features -p oliviadb
cargo check --locked -p oliviadb-derive  # alone, as cargo package builds it: no other crate turns a feature on for it
step "live server"
python3 -m unittest tools/test_free_port.py tools/test_spawn_server.py  # the test server's port (tools/free_port.py)
. tools/test-server.sh
export OLIVIADB_REQUIRE_SERVER=1
step "DL/I library"
. tools/dli-lib.sh
step "embedded library"
. tools/embedded-lib.sh
step "conformance copy"
printf "%s\n%s\n%s\n" \
  "a5f3a98c3e850844ebdcadcb2f57cc93e31169f68e330550d53745d89b77b8b8  oliviadb/tests/conformance/value-text.json" \
  "b616bddf8dd83edb98dc04c323bfb6e9f2f798be87ead12cdad34ed2466d305c  oliviadb/tests/conformance/native-frames.json" \
  "c6256394d389788090cf521a948e4f27a5799a09e1607bfaddec679e45be0451  oliviadb/tests/conformance/native-refusals.json" \
  "d3c909e50457a058f500776ce8fd69a3ec6a146e6788740dcd88679f499e9e12  oliviadb/tests/conformance/value-parse.json" \
  "6a6a0c12e904809486f0f45fb2e3fb45c09e24a9677369a112a1aa6b02d2d292  oliviadb/tests/conformance/decimal-arithmetic.json" \
  "8de0a60f9bffbfe316e046cf9fcbf662050b0bff72d4887b571a648eca8d2b5d  oliviadb/tests/conformance/model-operations.json" \
  "bffb19eb28c98b6c15a832e3eeb655e1c15271ebbb4ebf0177321c285f6e0073  oliviadb/tests/conformance/model-open.json" \
  "89c4bec1c28cec1bfb09cf58946ff389f19add63c4a930e5aeb44746f30639c7  oliviadb/tests/conformance/key-text.json" | (sha256sum -c - 2>/dev/null || shasum -a 256 -c -)
step tests
cargo test --locked --no-fail-fast
cargo test --locked -p oliviadb --features async --test async_db
cargo test --locked -p oliviadb --features async --test model_native --test model_if_version --test token  # need OLIVIADB_SERVER_BIN (token: openssl too)
cargo test --locked -p oliviadb --features async --doc
cargo test --locked -p oliviadb --features rust_decimal,chrono,time --lib interop
cargo test --locked -p oliviadb --features async-tls --test native_async --test native_async_live
cargo test --locked -p oliviadb --features testing --lib testing
cargo test --locked -p oliviadb --features testing --test server_ports
cargo test --locked -p oliviadb --features async-tls,tracing --test tracing_hook
cargo test --locked -p oliviadb --features opentelemetry --test otel_context
cargo test --locked -p oliviadb --features embedded --test embedded  # needs OLIVIADB_EMBEDDED_LIB
cargo test --locked -p oliviadb --features testing --test testing_container  # needs OLIVIADB_IMAGE and docker, else skips
cargo test --locked -p oliviadb --features testing --test testing_server     # needs OLIVIADB_SERVER_BIN, else skips
step "native example"
cargo run --locked -p oliviadb --example native_shelf
step clippy
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets -p oliviadb --features async -- -D warnings
cargo clippy --locked --all-targets -p oliviadb --features async-tls -- -D warnings
cargo clippy --locked --all-targets -p oliviadb --features testing -- -D warnings
cargo clippy --locked --all-targets -p oliviadb --features async-tls,tracing -- -D warnings
cargo clippy --locked --all-targets -p oliviadb --features embedded -- -D warnings
cargo clippy --locked --no-default-features -p oliviadb -- -D warnings
cargo clippy --locked --all-targets --all-features -- -D warnings
step rustfmt
cargo fmt --check
step "API reference docs"
python3 -m unittest tools/test_missing_docs.py
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --workspace --all-features
cargo test --locked --workspace --all-features --doc
step "one crypto provider"
# A second rustls provider (aws-lc-rs, C code) makes a program's own ClientConfig::builder() panic.
if cargo tree --locked -p oliviadb --all-features -e normal | grep aws-lc; then echo "aws-lc-rs is a dependency of oliviadb"; exit 1; fi
step licences
python3 tools/licenses.py
step "crates carry LICENSE and NOTICE"
python3 tools/check-crate-files.py
echo
echo "check.sh: all checks passed"
