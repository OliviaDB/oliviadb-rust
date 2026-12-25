<!-- SPDX-License-Identifier: Apache-2.0 -->
# Releasing OliviaDB for Rust

A release is a tag `vX.Y.Z` on `main`, the same version as the core release it goes with.

This repository is tagged **first**, before the core: code that `oliviadb codegen` X.Y.Z writes names this version of the crate, so it must be on crates.io when the server arrives. The workflow first waits for the `ci` run of that commit on `main` (job `ci-green`) and publishes nothing if it did not succeed.

1. `./check.sh` green on `main` against the core release it goes with (`OLIVIADB_CORE`; the
   DL/I tests take `liboliviadb_dli` from it, `tools/dli-lib.sh`).
2. Set the version to X.Y.Z (`version` in `Cargo.toml` `[workspace.package]`) and move the `[Unreleased]` section of `CHANGELOG.md`
   to `[X.Y.Z] - YYYY-MM-DD`: the release notes are taken from it. Commit (`git commit -s`).
3. `git tag -s vX.Y.Z -m "OliviaDB for Rust X.Y.Z"` and `git push origin vX.Y.Z`.
4. The tag runs `.github/workflows/release.yml`: the crate package (`cargo package`: `oliviadb-derive`, `oliviadb`, `oliviadb-dli`), `SHA256SUMS` and an SPDX SBOM on a GitHub Release; then the crates on crates.io (`oliviadb-derive` first, `oliviadb` depends on it) by trusted publishing (no token) when the repository variable `OLIVIADB_CRATES_PUBLISH` is `true`.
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

`oliviadb-derive` is new in 0.5.0: before the 0.5.0 tag the owner publishes it by hand the same
way (`cargo publish --locked -p oliviadb-derive`) and adds its trusted publisher; crates.io
refuses trusted publishing for a crate that does not exist. With the variable already `true`,
the tag's workflow then publishes `oliviadb-derive` (already published at that version: the
step fails) - so publish the hand-made one at 0.4.0-free state only if the version differs, or
leave the variable unset for that tag and publish the three by hand in this order.

Then, on crates.io, for each crate (`oliviadb-derive`, `oliviadb`, `oliviadb-dli`), Settings, Trusted Publishing: add GitHub, owner
`OliviaDB`, repository `oliviadb-rust`, workflow `release.yml` (no environment). Set the
repository variable `OLIVIADB_CRATES_PUBLISH=true`; from 0.1.1 on the tag publishes. For
0.1.0 leave the variable unset when pushing the tag (the crates are already published).

Before the release branch is pushed, run `python3 tools/check_carried_entries.py` (after `git fetch origin`):
it lists the entries of the section being released that are also under `Unreleased` of the newest
`next-*` branch. For each, either find its change in the release or remove the entry; confirmed
ones go into `tools/carried-entries-confirmed.txt`. `check.sh` runs it on a `release-*` branch.
