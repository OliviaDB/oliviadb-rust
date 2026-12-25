// SPDX-License-Identifier: Apache-2.0
//! What the client writes into its errors: no record key and no looked up value
//! (OliviaDB/oliviadb#1096).

use oliviadb::Transport;
use std::time::Duration;

#[test]
fn a_failed_requests_error_names_the_route_without_keys() {
    let c = oliviadb::Client::builder(["http://127.0.0.1:1"]).token("t").retries(0).retry_for(Duration::ZERO).build().unwrap();
    let e = c.send("GET", "/v1/Customer/secret-key/Account/A1", None).unwrap_err();
    assert!(!e.to_string().contains("secret-key"), "{e}");
}

#[test]
fn a_fragment_in_a_raw_path_is_refused() {
    let c = oliviadb::Client::builder(["http://127.0.0.1:1"]).token("t").retries(0).retry_for(Duration::ZERO).build().unwrap();
    let e = c.send("GET", "/v1/aggregates/Customer/A#1", None).unwrap_err();
    assert!(matches!(e, oliviadb::Error::Config(_)), "{e}");
}
