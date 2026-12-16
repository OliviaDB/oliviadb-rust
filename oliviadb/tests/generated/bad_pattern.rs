// SPDX-License-Identifier: Apache-2.0
//! Must not compile (OliviaDB/oliviadb#311, #345): `Shelf::any()` is a pattern (`*` for the key),
//! which only a watch takes; a `delete`, an `update` or a `get` of it is refused by the compiler.
fn main() {
    let db: &oliviadb::dsl::Db = unimplemented!();
    let _ = db.delete(sdk_sdk::Shelf::any());
}
