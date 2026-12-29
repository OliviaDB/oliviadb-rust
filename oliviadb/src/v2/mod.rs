// SPDX-License-Identifier: Apache-2.0
//! The 0.6 typed facade, "v2" (design `sdk-0.6`, section 17.2): additive, beside the frozen
//! legacy [`crate::dsl`]. Generated v2 code (`oliviadb codegen --api 2`) imports from here.
//!
//! This module holds the pieces that do not depend on a transport: [`Version`] (opaque,
//! unsigned, lossless), [`Decimal`] (exact, arbitrary precision backing, no `i128`) and
//! [`Reported`] (a value a write may or may not report).

#[cfg(feature = "async")]
mod asynch;
pub mod db;
mod decimal;
pub mod find;
pub mod keytext;
pub mod listing;
mod load;
mod reported;
pub mod retry;
mod version;
pub mod wire;

#[cfg(feature = "async")]
pub use asynch::{AsyncAll, AsyncChangeStream, AsyncDb, AsyncWatch};
pub use db::{watching, Tree, Versioned, Watching};
pub use decimal::{Decimal, DecimalError, Rounding};
pub use find::{Find, FindAnswer, FindHit};
pub use listing::totals::{
    day, month, year, Amount, Dated, Field, Group, GroupField, Grouped, Key, OrderField, Orderable, Ordered, SumField, Summable, Summed,
};
pub use listing::{Cursor, Include, Included, Listing, Page, Snapshot};
pub use load::{InsertOptions, InsertedMany, InsertedPart, PartState};
pub use reported::Reported;
pub use version::{Version, VersionError};
pub use wire::{Change, Masked, Ref, Wire, WireError};
