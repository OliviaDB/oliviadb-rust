# SPDX-License-Identifier: Apache-2.0
# Source this file after tools/dli-lib.sh: it finds OliviaDB's embedded library for the tests of
# the `embedded` feature and exports OLIVIADB_EMBEDDED_LIB and OLIVIADB_REQUIRE_EMBEDDED=1. The
# library comes from, in order: OLIVIADB_EMBEDDED_LIB already set; the core repository
# (OLIVIADB_CORE, OLIVIADB_TARGET: as for the DL/I library); the directory of OLIVIADB_DLI_LIB
# (a release archive holds both).

if [ -z "${OLIVIADB_EMBEDDED_LIB:-}" ]; then
  if [ -f "${OLIVIADB_CORE:-../oliviadb}/Cargo.toml" ]; then
    _core=${OLIVIADB_CORE:-../oliviadb}
    _target=${OLIVIADB_TARGET:-$_core/target}
    cargo build -q --release --manifest-path "$_core/Cargo.toml" --target-dir "$_target" -p oliviadb-embedded-ffi
    _dir=$(cd "$_target/release" && pwd)
  else
    _dir=$(dirname "$OLIVIADB_DLI_LIB")
  fi
  for _f in "$_dir"/liboliviadb_embedded_ffi.so "$_dir"/liboliviadb_embedded_ffi.dylib; do
    [ -f "$_f" ] && OLIVIADB_EMBEDDED_LIB=$_f
  done
fi
if [ -z "${OLIVIADB_EMBEDDED_LIB:-}" ] || [ ! -f "$OLIVIADB_EMBEDDED_LIB" ]; then
  echo "embedded-lib: no liboliviadb_embedded_ffi found (set OLIVIADB_EMBEDDED_LIB or OLIVIADB_CORE)" >&2
  exit 1
fi
export OLIVIADB_EMBEDDED_LIB OLIVIADB_REQUIRE_EMBEDDED=1
echo "embedded-lib: $OLIVIADB_EMBEDDED_LIB" >&2
