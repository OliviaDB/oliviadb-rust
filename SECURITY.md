# Security policy

## Supported versions

The crate has not had a release yet. Until 1.0, fixes go to the newest release and to
`main`; older releases are not patched.

## Reporting a vulnerability

Report it privately through GitHub's private vulnerability reporting (the repository's
**Security** tab, "Report a vulnerability"), never in a public issue, discussion or pull
request. Include what is affected, how to reproduce it, and the impact you see.

We acknowledge a report within three working days, give a first assessment within ten,
and agree a disclosure date with you; a fix and an advisory are published together. We
credit reporters who want to be named.

## Scope

The `oliviadb` crate (the SDK and the runtime of generated clients) of
this repository. Problems in third-party dependencies: please report them upstream as
well; `cargo deny check advisories` runs on every pull request and nightly.
