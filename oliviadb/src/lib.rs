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

pub mod dsl;
mod error;
pub mod native;
mod num;
pub mod sse;
pub mod typed;

#[cfg(feature = "http")]
pub mod aggregates;
#[cfg(feature = "http")]
pub mod changes;
#[cfg(feature = "http")]
mod client;
#[cfg(feature = "http")]
pub mod memory;

pub use error::{Error, Problem, Result};
pub use num::{Int64, Uint64, Version};
pub use typed::Transport;

#[cfg(feature = "http")]
pub use aggregates::{AggPath, TxnOp};
#[cfg(feature = "http")]
pub use changes::{EventStream, Since};
#[cfg(feature = "http")]
pub use client::{Builder, Client};
