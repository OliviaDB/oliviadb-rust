// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#984: the two revisions of a state write's version conflict as `u64`. The
//! problem document has them as decimal strings (core docs/network-api.md).

use oliviadb::memory::StatePut;
use oliviadb::{Client, Error, Problem, Version};
use serde_json::json;

#[test]
fn the_revisions_of_a_conflict_are_integers() {
    // 2^64-1 is the largest a 64-bit member can be.
    let p: Problem = serde_json::from_str(r#"{"status":409,"expected_revision":"1","actual_revision":"18446744073709551615"}"#).unwrap();
    assert_eq!((p.expected_revision(), p.actual_revision()), (Some(1), Some(u64::MAX)));
    let other: Problem = serde_json::from_str(r#"{"status":409,"reason":"exists"}"#).unwrap();
    assert_eq!((other.expected_revision(), other.actual_revision()), (None, None));
}

#[test]
fn the_revisions_of_a_conflict_compare_with_state_get() {
    let (Ok(url), Ok(key)) = (std::env::var("OLIVIADB_SERVER_URL"), std::env::var("OLIVIADB_API_KEY")) else {
        assert!(std::env::var("OLIVIADB_REQUIRE_SERVER").as_deref() != Ok("1"), "OLIVIADB_REQUIRE_SERVER=1 but OLIVIADB_SERVER_URL is not set");
        eprintln!("skipped: no server (OLIVIADB_SERVER_URL)");
        return;
    };
    let mut b = Client::builder([url.as_str()]).api_key(&key);
    if let Ok(ca) = std::env::var("OLIVIADB_CA_FILE") {
        b = b.ca_file(ca).unwrap();
    }
    let c = b.build().unwrap();
    let ns = format!("rev984-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
    let put = StatePut { namespace: vec![ns.clone()], key: "k".into(), value: json!(1), ..Default::default() };
    c.state_put(&put).unwrap();
    c.state_put(&put).unwrap();
    let e = c.state_put(&StatePut { expected_revision: Some(Version(1)), ..put }).unwrap_err();
    let Error::Api(p) = e else { panic!("expected the 409, got {e:?}") };
    let now = c.state_get(&[&ns], "k").unwrap().unwrap();
    assert_eq!(p.expected_revision(), Some(1));
    assert_eq!(p.actual_revision(), now["revision"].as_u64());
}
