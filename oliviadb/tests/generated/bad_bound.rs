// SPDX-License-Identifier: Apache-2.0
//! Must not compile: `update_as` of a shelf binds a field of a shelf, not one of a book.
use sdk_sdk::*;

fn main() {
    let _ = |t: &mut Txn<'_>| t.update_as(Shelf::key("a"), ShelfPatch::new().add_count(1), "s", BookFields::price());
}
