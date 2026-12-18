// SPDX-License-Identifier: Apache-2.0
//! The 0.6 typed facade, "v2" (design `sdk-0.6`, section 17.2): additive, beside the frozen
//! legacy [`crate::dsl`]. Generated v2 code (`oliviadb codegen --api 2`) imports from here.
//!
//! This module holds the pieces that do not depend on a transport: [`Version`] (opaque,
//! unsigned, lossless), [`Decimal`] (exact, arbitrary precision backing, no `i128`) and
//! [`Reported`] (a value a write may or may not report).

mod decimal;
pub mod find;
pub mod keytext;
mod reported;
pub mod retry;
mod version;
pub mod wire;

pub use decimal::{Decimal, DecimalError};
pub use find::{Find, FindAnswer, FindHit};
pub use reported::Reported;
pub use version::{Version, VersionError};
pub use wire::{Change, Masked, Ref, Wire, WireError};
