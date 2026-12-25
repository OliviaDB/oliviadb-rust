# Contributing to OliviaDB for Rust

## Build and test

```sh
./check.sh     # build, unit and stub-node tests, contract tests against a live server, clippy, rustfmt, licences
```

Before a push and before a release the checks run with `OLIVIADB_REQUIRE_LIVE=1 OLIVIADB_IMAGE=<image of the core under test>`: a test that is skipped then makes the run red, unless `tools/allowed-skips.txt` names it with its reason.

The contract tests need an OliviaDB server: `tools/test-server.sh` starts one from a Docker
image (`OLIVIADB_IMAGE`), a core checkout (`OLIVIADB_CORE`), or uses yours
(`OLIVIADB_SERVER_URL` with `OLIVIADB_API_KEY`). CI adds the MSRV build (`rust-version`),
rustdoc with warnings as errors, `cargo deny check`, typos, and the workflow linters.

## What a change needs

* A test that fails before it and passes after it; tests wait for observable state, never
  for a fixed time.
* Expected behaviour from the network API's specification (`oliviadb-spec`,
  `oliviadb-api.openapi.json`) and the live server, never from what the SDK printed.
* `CHANGELOG.md` updated under "Unreleased" for a user-visible change.
* Signed-off commits (`git commit -s`); pull request titles follow Conventional Commits.
  Contributions are under Apache-2.0 (`LICENSE`).

Report security issues as [`SECURITY.md`](SECURITY.md) says. Everyone taking part follows
the [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md).
