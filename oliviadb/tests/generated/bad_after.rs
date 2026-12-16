// SPDX-License-Identifier: Apache-2.0
//! Must not compile (OliviaDB/oliviadb#346): `after` does not take a `&String`, which is as likely
//! a page's `next` (already encoded) as a key (to be encoded); encoding a `next` again skipped rows.
fn main() {
    let db: &oliviadb::dsl::Db = unimplemented!();
    let next: String = unimplemented!();
    let _ = db.list(sdk_sdk::Shelf::all()).after(&next);
}
