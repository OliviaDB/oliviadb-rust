// SPDX-License-Identifier: Apache-2.0
//! A broken page cursor is an invalid request, and a key part that is empty is not sent:
//! `Product/` is the listing of all products, so a read of "" answered 403 about listing.

use oliviadb::dsl::Path;
use oliviadb::ErrorKind;

#[test]
fn an_empty_key_part_is_refused() {
    let refused = Path::root("Product").key([""]).usable().unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::InvalidRequest, "{refused}");
    assert!(Path::root("Product").key(["p"]).usable().is_ok());
}
