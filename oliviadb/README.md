<!-- SPDX-License-Identifier: Apache-2.0 -->
# oliviadb

The Rust client of [OliviaDB](https://olivia-db.com/)'s network API: agent memory
(remember, recall), agent state, native aggregates (reads, listings, transactions, lookups),
change streams, with failover across the nodes of a high-availability pair; and the runtime of
the typed clients `oliviadb schema client --lang rust` generates. Blocking, on `ureq` with
rustls.

## Install

```sh
cargo add oliviadb
```

## Example

A server from the core image (`docker run -d -p 8443:8443 -v oliviadb-data:/data
ghcr.io/oliviadb/oliviadb`), its API key in `OLIVIADB_API_KEY` and its certificate in
`oliviadb-ca.pem` (`docker cp <container>:/data/tls/server.pem oliviadb-ca.pem`):

```rust
use oliviadb::Client;
use oliviadb::memory::{Fact, Recall, Remember};

fn main() -> oliviadb::Result<()> {
    let db = Client::builder(["https://localhost:8443"])
        .api_key(&std::env::var("OLIVIADB_API_KEY").expect("OLIVIADB_API_KEY"))
        .ca_file("oliviadb-ca.pem")?
        .build()?;
    db.remember(&Remember {
        thread: "t1".into(),
        step_id: "ann-1".into(),
        text: "Ann works at Acme.".into(),
        facts: vec![Fact { entity: "Ann".into(), attr: "employer".into(), value: "Acme".into() }],
        ..Default::default()
    })?;
    let pack = db.recall(&Recall { query: "Where does Ann work?".into(), budget: Some(300), ..Default::default() })?;
    println!("{}", pack["text"].as_str().unwrap_or_default());
    Ok(())
}
```

Requests are sent again only when that cannot apply them twice (the network API's
`retryable`); `Error::outcome_unknown()` says a write may or may not be in.

## Links

* Documentation: <https://docs.olivia-db.com/>
* Repository: <https://github.com/OliviaDB/oliviadb-rust>

Licence: Apache-2.0.
