# Security policy

## Reporting a vulnerability

Report it privately at
**<https://github.com/OliviaDB/oliviadb-rust/security/advisories/new>** (GitHub's private
vulnerability reporting; the repository's **Security** tab, "Report a vulnerability", leads
to the same form). Never report it in a public issue, discussion or pull request. Include
what is affected, how to reproduce it, and the impact you see.

## Response time

| Step | Within |
|---|---|
| Acknowledgement of the report | 3 working days |
| First assessment: confirmed or not, severity, affected versions | 10 working days |
| Fix released and advisory published, for a confirmed critical or high severity issue | 30 days, or a date agreed with you |
| Fix released and advisory published, for medium and low severity | the next release |

We agree the disclosure date with you; the fix and the advisory are published together, and
the advisory names the fixed versions. We credit reporters who want to be named.

## Supported versions

| Version | Security fixes |
|---|---|
| The newest release (0.1.x) | yes |
| `main` | yes |
| Any older release | no: upgrade to the newest release |

Until 1.0 only the newest release line gets fixes. From 1.0 on, this table will name every
supported release line and its end date.

## Scope

The `oliviadb` crate (the SDK and the runtime of generated clients) of
this repository. Problems in third-party dependencies: please report them upstream as
well; `cargo deny check advisories` runs on every pull request and nightly, and Dependabot
proposes dependency updates weekly.
