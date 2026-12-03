# SPDX-License-Identifier: Apache-2.0
# Source this file: it finds OliviaDB's DL/I library for the tests of oliviadb-dli and
# exports OLIVIADB_DLI_LIB (its file) and OLIVIADB_REQUIRE_DLI=1. The library comes from, in
# order:
#   OLIVIADB_DLI_LIB already set   that file
#   OLIVIADB_CORE=<dir>            the core repository (default ../oliviadb when it exists):
#                                  built there (OLIVIADB_TARGET: its cargo target directory)
#   OLIVIADB_DLI_RELEASE=<tag>     the core's GitHub Release (default: the latest), with gh:
#                                  the archive of this platform, checked against SHA256SUMS
# Anything else stops check.sh: the DL/I tests do not pass by being skipped.

oliviadb_dli_platform() {
  _os=$(uname -s); _m=$(uname -m)
  case "$_m" in arm64|aarch64) _m=aarch64 ;; x86_64|amd64) _m=x86_64 ;; esac
  case "$_os" in
    Linux) echo "$_m-unknown-linux-gnu" ;;
    Darwin) echo "$_m-apple-darwin" ;;
    *) echo "dli-lib: no release archive of liboliviadb_dli for $_os" >&2; return 1 ;;
  esac
}

if [ -n "${OLIVIADB_DLI_LIB:-}" ]; then
  :
elif [ -f "${OLIVIADB_CORE:-../oliviadb}/Cargo.toml" ]; then
  _core=${OLIVIADB_CORE:-../oliviadb}
  _target=${OLIVIADB_TARGET:-$_core/target}
  cargo build -q --release --manifest-path "$_core/Cargo.toml" --target-dir "$_target" -p oliviadb-dli-lib
  for _f in "$_target"/release/liboliviadb_dli.so "$_target"/release/liboliviadb_dli.dylib; do
    [ -f "$_f" ] && OLIVIADB_DLI_LIB=$(cd "$(dirname "$_f")" && pwd)/$(basename "$_f")
  done
else
  _plat=$(oliviadb_dli_platform)
  OLIVIADB_DLI_DIR=$(mktemp -d)
  if [ -n "${OLIVIADB_DLI_RELEASE:-}" ]; then _tag=$OLIVIADB_DLI_RELEASE; else
    _tag=$(gh release view --repo OliviaDB/oliviadb --json tagName --jq .tagName); fi
  gh release download "$_tag" --repo OliviaDB/oliviadb --dir "$OLIVIADB_DLI_DIR" \
    --pattern "oliviadb-$_tag-$_plat.tar.gz" --pattern SHA256SUMS
  (cd "$OLIVIADB_DLI_DIR" && grep " \./oliviadb-$_tag-$_plat.tar.gz\$" SHA256SUMS | (sha256sum -c 2>/dev/null || shasum -a 256 -c))
  tar -xzf "$OLIVIADB_DLI_DIR/oliviadb-$_tag-$_plat.tar.gz" -C "$OLIVIADB_DLI_DIR"
  for _f in "$OLIVIADB_DLI_DIR/oliviadb-$_tag-$_plat"/liboliviadb_dli.*; do
    case "$_f" in *.so|*.dylib) OLIVIADB_DLI_LIB=$_f ;; esac
  done
fi
if [ -z "${OLIVIADB_DLI_LIB:-}" ] || [ ! -f "$OLIVIADB_DLI_LIB" ]; then
  echo "dli-lib: no liboliviadb_dli found (set OLIVIADB_DLI_LIB, OLIVIADB_CORE or OLIVIADB_DLI_RELEASE)" >&2
  exit 1
fi
export OLIVIADB_DLI_LIB OLIVIADB_REQUIRE_DLI=1
echo "dli-lib: $OLIVIADB_DLI_LIB" >&2
