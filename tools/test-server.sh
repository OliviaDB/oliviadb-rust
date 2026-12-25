# SPDX-License-Identifier: Apache-2.0
# Source this file: it starts an OliviaDB server for the contract tests, with the SDK's
# test schema (tests/fixtures/sdk.olv), and exports
#   OLIVIADB_SERVER_URL   the server
#   OLIVIADB_API_KEY      a key of principal sdk-agent (profiles read, memory; schema profile `sdk`)
#   OLIVIADB_ADMIN_KEY    a key of principal sdk-admin (read, memory, admin; no schema profile)
#   OLIVIADB_CA_FILE      the server's certificate when it is served over TLS
#   OLIVIADB_NATIVE_ADDR  the native protocol's address (TLS, the same certificate, ALPN oliviadb/1)
#   OLIVIADB_NATIVE_TLS   1: the native protocol is TLS (both servers this script starts)
#   OLIVIADB_WRONG_CA_FILE a self-signed certificate that did not sign the server's (handshake test)
#   OLIVIADB_GENERATOR    the `oliviadb` command line (schema client generator), when built here
# and stops the server when the sourcing shell exits. The server comes from, in order:
#   OLIVIADB_SERVER_URL already set  a server you run with tests/fixtures/sdk.olv as its schema
#                                    (OLIVIADB_API_KEY must be set; OLIVIADB_ADMIN_KEY too for the
#                                    admin tests)
#   OLIVIADB_IMAGE=<image>           a Docker image of OliviaDB: oliviadb-server in it is started with
#                                    a configuration and a certificate made here (TLS)
#   OLIVIADB_CORE=<dir>              the core repository: oliviadb-server and oliviadb are built from it
#                                    (default ../oliviadb; OLIVIADB_TARGET: its cargo
#                                    target directory, default $OLIVIADB_CORE/target)

oliviadb_sha256() { printf %s "$1" | (sha256sum 2>/dev/null || shasum -a 256) | cut -d' ' -f1; }
# A port below the system's ephemeral range, free on 127.0.0.1 and ::1: an ephemeral one could
# be handed to a client's own socket on [::1] (clients given localhost try it first), which
# then connects to itself (tools/free_port.py).
oliviadb_free_port() { python3 tools/free_port.py; }

# A test CA ($1/ca.pem) and the server's certificate it signed for localhost and 127.0.0.1
# ($1/server.pem, server.key; an end-entity certificate, as TLS libraries want), and another
# CA that signed nothing of the server's ($1/wrong-ca.pem, wrong-ca.key).
oliviadb_certs() {
  for _c in ca wrong-ca; do
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 2 -subj "/CN=oliviadb test $_c" \
      -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign" \
      -keyout "$1/$_c.key" -out "$1/$_c.pem" 2>/dev/null
  done
  openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj /CN=localhost \
    -keyout "$1/server.key" -out "$1/server.csr" 2>/dev/null
  printf 'basicConstraints=critical,CA:FALSE\nsubjectAltName=DNS:localhost,IP:127.0.0.1\nextendedKeyUsage=serverAuth\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n' > "$1/server.ext"
  openssl x509 -req -in "$1/server.csr" -CA "$1/ca.pem" -CAkey "$1/ca.key" -CAcreateserial -days 2 \
    -extfile "$1/server.ext" -out "$1/server.pem" 2>/dev/null
  rm -f "$1/server.csr" "$1/server.ext" "$1/ca.srl"
}

oliviadb_wait() { # url, curl options...
  _u=$1; shift
  _i=0
  until curl -fsS "$@" "$_u/healthz" >/dev/null 2>&1; do
    _i=$((_i + 1))
    if [ $_i -gt 3000 ]; then echo "test-server: no answer from $_u (5 minutes)" >&2; return 1; fi
    sleep 0.1
  done
}

# config.json for a server whose data directory is $1 and schema file $2, keys of this script.
oliviadb_config() {
  cat <<JSON
{"listen": "$3", "dir": "$1", "schema": "$2",$4
 "api_keys": [
  {"sha256": "$(oliviadb_sha256 sdk-key)", "tenant": "sdk", "principal": "sdk-agent", "profiles": ["read", "memory"]},
  {"sha256": "$(oliviadb_sha256 sdk-admin-key)", "tenant": "sdk", "principal": "sdk-admin", "profiles": ["read", "memory", "admin"]},
  {"sha256": "$(oliviadb_sha256 proposer-key)", "tenant": "sdk", "principal": "sdk-proposer", "profiles": ["read", "memory"]},
  {"sha256": "$(oliviadb_sha256 approver-key)", "tenant": "sdk", "principal": "sdk-approver", "profiles": ["read", "memory"]}
 ]}
JSON
}

_oliviadb_repo=$(cd "$(dirname "${0}")" && pwd)
[ -f "$_oliviadb_repo/tests/fixtures/sdk.olv" ] || _oliviadb_repo=$(pwd)

if [ -n "${OLIVIADB_SERVER_URL:-}" ]; then
  : "${OLIVIADB_API_KEY:?OLIVIADB_API_KEY must be set with OLIVIADB_SERVER_URL}"
  export OLIVIADB_SERVER_URL OLIVIADB_API_KEY
# With OLIVIADB_REQUIRE_LIVE=1 the image is for the container tests and the server comes from the core.
elif [ -n "${OLIVIADB_IMAGE:-}" ] && [ "${OLIVIADB_REQUIRE_LIVE:-}" != 1 ]; then
  OLIVIADB_TEST_DIR=$(mktemp -d)
  mkdir -p "$OLIVIADB_TEST_DIR/conf/tls"
  oliviadb_certs "$OLIVIADB_TEST_DIR/conf/tls"
  cp "$_oliviadb_repo/tests/fixtures/sdk.olv" "$OLIVIADB_TEST_DIR/conf/sdk.olv"
  # DL/I programs through the server, as below: the library of tests/fixtures/dli, its PSBs
  # granted to sdk-agent, the store in the container's data directory.
  mkdir -p "$OLIVIADB_TEST_DIR/conf/dli"
  cp "$_oliviadb_repo"/tests/fixtures/dli/* "$OLIVIADB_TEST_DIR/conf/dli/"
  _dli=' "dli": {"store": "/data/state/dli-store", "library": "/conf/dli", "views": {}, "programs": {"grants": {"sdk-agent": ["LOADPSB", "READPSB"]}}},'
  oliviadb_config /data/state /conf/sdk.olv 0.0.0.0:8443 " \"tls\": {\"cert\": \"/conf/tls/server.pem\", \"key\": \"/conf/tls/server.key\"}, \"native_listen\": \"0.0.0.0:7655\",$_dli" > "$OLIVIADB_TEST_DIR/conf/config.json"
  chmod -R a+rX "$OLIVIADB_TEST_DIR/conf"
  _port=$(oliviadb_free_port)
  _nport=$(oliviadb_free_port)
  OLIVIADB_TEST_CONTAINER=$(docker run -d --rm -p "127.0.0.1:$_port:8443" -p "127.0.0.1:$_nport:7655" -v "$OLIVIADB_TEST_DIR/conf:/conf:ro" \
    --entrypoint /usr/local/bin/oliviadb-server "$OLIVIADB_IMAGE" --config /conf/config.json)
  export OLIVIADB_SERVER_URL="https://localhost:$_port" OLIVIADB_API_KEY=sdk-key OLIVIADB_ADMIN_KEY=sdk-admin-key OLIVIADB_PROPOSER_KEY=proposer-key OLIVIADB_APPROVER_KEY=approver-key
  export OLIVIADB_CA_FILE="$OLIVIADB_TEST_DIR/conf/tls/ca.pem" OLIVIADB_WRONG_CA_FILE="$OLIVIADB_TEST_DIR/conf/tls/wrong-ca.pem"
  export OLIVIADB_NATIVE_ADDR="localhost:$_nport" OLIVIADB_NATIVE_TLS=1
  export OLIVIADB_DLI_TEST_SERVER="localhost:$_nport"
  trap '_rc=$?; docker rm -f "$OLIVIADB_TEST_CONTAINER" >/dev/null 2>&1; rm -rf "$OLIVIADB_TEST_DIR"; exit $_rc' EXIT
  oliviadb_wait "$OLIVIADB_SERVER_URL" --cacert "$OLIVIADB_CA_FILE" || { docker logs "$OLIVIADB_TEST_CONTAINER" >&2; exit 1; }
  # The generator from the image, when it has the command line.
  if [ -z "${OLIVIADB_GENERATOR:-}" ]; then
    cat > "$OLIVIADB_TEST_DIR/oliviadb" <<SH
#!/bin/sh
# oliviadb of the image, the working directory mounted at /w.
exec docker run --rm -u "\$(id -u):\$(id -g)" -v "\$(pwd):/w" -w /w --entrypoint /usr/local/bin/oliviadb "$OLIVIADB_IMAGE" "\$@"
SH
    chmod +x "$OLIVIADB_TEST_DIR/oliviadb"
    export OLIVIADB_GENERATOR="$OLIVIADB_TEST_DIR/oliviadb"
  fi
else
  OLIVIADB_CORE=${OLIVIADB_CORE:-../oliviadb}
  OLIVIADB_TARGET=${OLIVIADB_TARGET:-$OLIVIADB_CORE/target}
  cargo build -q --release --manifest-path "$OLIVIADB_CORE/Cargo.toml" --target-dir "$OLIVIADB_TARGET" -p oliviadb-server -p oliviadb-ops
  # The schema tools of the code-first tests (oliviadb schema check|plan, oliviadb codegen) and a server to start.
  export OLIVIADB_CLI="$OLIVIADB_TARGET/release/oliviadb" OLIVIADB_SERVER_BIN="$OLIVIADB_TARGET/release/oliviadb-server"
  export OLIVIADB_GENERATOR="${OLIVIADB_GENERATOR:-$OLIVIADB_TARGET/release/oliviadb}"
  OLIVIADB_TEST_DIR=$(mktemp -d)
  export OLIVIADB_TEST_DIR  # tools/spawn-server.py copies its configuration
  export OLIVIADB_REQUIRE_SPAWN=1  # the tests that start servers of their own (tests/live_server.rs) need this mode
  _port=$(oliviadb_free_port)
  _nport=$(oliviadb_free_port)
  cp "$_oliviadb_repo/tests/fixtures/sdk.olv" "$OLIVIADB_TEST_DIR/sdk.olv"
  oliviadb_certs "$OLIVIADB_TEST_DIR"
  # DL/I programs through the server (client mode of liboliviadb_dli): the library of
  # tests/fixtures/dli, its PSBs granted to sdk-agent, over the native protocol's TLS.
  mkdir -p "$OLIVIADB_TEST_DIR/dli"
  cp "$_oliviadb_repo"/tests/fixtures/dli/* "$OLIVIADB_TEST_DIR/dli/"
  _dli=' "dli": {"store": "dli-store", "library": "dli", "views": {}, "programs": {"grants": {"sdk-agent": ["LOADPSB", "READPSB"]}}},'
  oliviadb_config data sdk.olv "127.0.0.1:$_port" " \"native_listen\": \"127.0.0.1:$_nport\", \"tls\": {\"cert\": \"server.pem\", \"key\": \"server.key\"},$_dli" > "$OLIVIADB_TEST_DIR/config.json"
  (cd "$OLIVIADB_TEST_DIR" && exec "$OLIVIADB_TARGET/release/oliviadb-server" --config config.json 2>server.log) &
  OLIVIADB_TEST_PID=$!
  trap '_rc=$?; kill $OLIVIADB_TEST_PID 2>/dev/null || true; wait $OLIVIADB_TEST_PID 2>/dev/null || true; rm -rf "$OLIVIADB_TEST_DIR"; exit $_rc' EXIT
  export OLIVIADB_SERVER_URL="https://localhost:$_port" OLIVIADB_API_KEY=sdk-key OLIVIADB_ADMIN_KEY=sdk-admin-key OLIVIADB_PROPOSER_KEY=proposer-key OLIVIADB_APPROVER_KEY=approver-key
  export OLIVIADB_CA_FILE="$OLIVIADB_TEST_DIR/ca.pem" OLIVIADB_WRONG_CA_FILE="$OLIVIADB_TEST_DIR/wrong-ca.pem"
  # The native protocol over TLS, with the same certificate.
  export OLIVIADB_NATIVE_ADDR="localhost:$_nport" OLIVIADB_NATIVE_TLS=1
  export OLIVIADB_DLI_TEST_SERVER="localhost:$_nport"
  oliviadb_wait "$OLIVIADB_SERVER_URL" --cacert "$OLIVIADB_CA_FILE" || { cat "$OLIVIADB_TEST_DIR/server.log" >&2; exit 1; }
fi
echo "test-server: $OLIVIADB_SERVER_URL" >&2
