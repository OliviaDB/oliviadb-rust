// SPDX-License-Identifier: Apache-2.0
//! Client of OliviaDB's network API (`oliviadb-api.openapi.json` of the specification
//! repository): agent memory, agent state, native aggregates and transactions, change
//! streams and watches, over HTTPS, with failover across the nodes of a high-availability
//! pair. Also the runtime of generated typed clients ([`typed`]).
//!
//! ```no_run
//! use oliviadb::{Client, memory::{Remember, Recall, Fact}};
//! # fn main() -> oliviadb::Result<()> {
//! let db = Client::builder(["https://a.example:8443", "https://b.example:8443"]).token("...").build()?;
//! db.remember(&Remember {
//!     thread: "t1".into(), text: "Ann works at Acme.".into(), step_id: "s1".into(),
//!     facts: vec![Fact { entity: "Ann".into(), attr: "employer".into(), value: "Acme".into() }],
//!     ..Default::default()
//! })?;
//! let pack = db.recall(&Recall { query: "Where does Ann work?".into(), budget: Some(500), ..Default::default() })?;
//! println!("{}", pack["text"]);
//! # Ok(()) }
//! ```
//!
//! Retries follow the API's contract (see [`Client`]): only answers marked `retryable`
//! (the request was not done) are sent again; a 504 `outcome-unknown` is returned to the
//! caller, who reads before deciding.
//!
//! # Threads and lifecycle
//!
//! | Type | Share across threads? | How many | Closing |
//! |---|---|---|---|
//! | [`Client`] (HTTP) | yes, `Send + Sync`, `Clone` | one per process (per installation) | nothing to close; reconnects and fails over by itself |
//! | [`native::Native`] | yes, `Send + Sync`, `Clone` (clones are the same connection) | one per process; a few when many threads issue small reads in a tight loop | [`native::Native::close`] or the last handle dropped; a connection that ended is not reconnected: connect again |
//! | [`dsl::Db`] (typed) | yes, `Send + Sync` | one per process, over one of the two above | its connection's |
//! | [`dsl::Txn`] | no: the closure of [`dsl::Db::txn`] gets it on its own thread | one per transaction | sent when the closure returns |
//! | [`native::Changes`], [`EventStream`] | `Send`, read by one thread | one per watch | dropped: cancelled |
//!
//! The calls block. From async code (tokio) call them in `spawn_blocking`. Do not pool these
//! types: the HTTP client pools its connections itself, and one native connection carries
//! many requests at once, each on its own stream. Answers never cross between threads:
//! `tests/concurrency.rs` runs transactions and reads on one client from many threads.

#![deny(missing_docs)]

#[cfg(feature = "async")]
pub mod aio;
mod cleartext;
mod cursor;
pub mod dsl;
#[cfg(feature = "embedded")]
pub mod embedded;
mod error;
mod interop;
pub mod model;
mod token;
pub use token::TokenSource;
pub mod native;
mod num;
pub mod schema;
pub mod sse;
#[cfg(feature = "testing")]
pub mod testing;
pub mod trace;
mod txnid;
pub mod typed;
pub mod v2;

#[cfg(feature = "http")]
pub mod aggregates;
#[cfg(feature = "http")]
pub mod changes;
#[cfg(feature = "http")]
mod client;
#[cfg(feature = "http")]
pub mod memory;

pub use error::{Cause, Conflict, Error, ErrorKind, Members, PositionExpired, Problem, Refusal, Result};
pub use num::{Int64, Uint64, Version};
#[cfg(feature = "derive")]
pub use oliviadb_derive::{Node, Value, Variant};
pub use trace::{new_traceparent, Protocol, RequestEvent, Traceparent};
pub use txnid::{new_txn_id, txn_route};
pub use typed::Transport;

#[cfg(feature = "http")]
pub use aggregates::{AggPath, TxnOp};
#[cfg(feature = "http")]
pub use changes::{EventStream, Since};
#[cfg(feature = "http")]
#[doc(hidden)]
pub use client::is_read;
#[cfg(feature = "http")]
pub use client::{Builder, Client};
