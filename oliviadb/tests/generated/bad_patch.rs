// SPDX-License-Identifier: Apache-2.0
//! Must not compile: `update Shelf/{id}/Book/{n} fields(price)` grants no title.
fn main() {
    let _ = sdk_sdk::BookPatch::new().set_title("x".into());
}
