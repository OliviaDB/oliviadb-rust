<!-- SPDX-License-Identifier: Apache-2.0 -->
# Releasing OliviaDB for Rust

A release is a tag `vX.Y.Z` on `main`, the same version as the core release it goes with.

1. `./check.sh` green on `main` against the core release it goes with (`OLIVIADB_CORE`; the
   DL/I tests take `liboliviadb_dli` from it, `tools/dli-lib.sh`).
2. Set the version to X.Y.Z (`version` in `Cargo.toml` `[workspace.package]`) and move the `[Unreleased]` section of `CHANGELOG.md`
   to `[X.Y.Z] - YYYY-MM-DD`: the release notes are taken from it. Commit (`git commit -s`).
3. `git tag -s vX.Y.Z -m "OliviaDB for Rust X.Y.Z"` and `git push origin vX.Y.Z`.
4. The tag runs `.github/workflows/release.yml`: the crate package (`cargo package`), `SHA256SUMS` and an SPDX SBOM on a GitHub Release; then the crate on crates.io by trusted publishing (no token) when the repository variable `OLIVIADB_CRATES_PUBLISH` is `true`.
5. Check the GitHub Release (archives, `SHA256SUMS`, SBOM) and the registry.

## crates.io, the first time (0.1.0)

crates.io accepts trusted publishing only for a crate that exists, so the owner publishes
0.1.0 by hand, under their own login:

```sh
git checkout v0.1.0
cargo login                 # the owner's crates.io token, entered by the owner
cargo publish --locked -p oliviadb
cargo publish --locked -p oliviadb-dli
```

Then, on crates.io, for each crate (`oliviadb`, `oliviadb-dli`), Settings, Trusted Publishing: add GitHub, owner
`OliviaDB`, repository `oliviadb-rust`, workflow `release.yml` (no environment). Set the
repository variable `OLIVIADB_CRATES_PUBLISH=true`; from 0.1.1 on the tag publishes. For
0.1.0 leave the variable unset when pushing the tag (the crates are already published).
