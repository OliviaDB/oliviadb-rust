// SPDX-License-Identifier: Apache-2.0
//! Must not compile: `update Shelf/{id}/Book/{n} fields(price)` grants no title, so a `put` of a
//! book (which would send the title of a book that exists) is not generated.
fn main() {
    let db: &oliviadb::dsl::Db = unimplemented!();
    let _ = db.put(sdk_sdk::Shelf::key("a").books(), sdk_sdk::NewBook { isbn: "1".into(), title: "t".into(), price: unimplemented!() });
}
