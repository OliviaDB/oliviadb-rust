// SPDX-License-Identifier: Apache-2.0
//! A node with a masked field (tests/fixtures/sdk.olv: `Account.secret`) is not put back as it was
//! read: the server answers 422 `masked-value` naming the field, whether the replacement sends the
//! mask or leaves the field out; a PATCH of the other fields is the way out. Over the native
//! protocol (the HTTP client has no replacement); needs OLIVIADB_NATIVE_ADDR.

use oliviadb::native::{Native, TlsOptions};
use oliviadb::{AggPath, Client, Error};
use serde_json::json;

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

#[test]
fn a_masked_field_is_not_written_back() {
    let Some(addr) = env("OLIVIADB_NATIVE_ADDR") else {
        assert!(env("OLIVIADB_REQUIRE_SERVER").as_deref() != Some("1"), "OLIVIADB_REQUIRE_SERVER=1 but OLIVIADB_NATIVE_ADDR is not set");
        eprintln!("OLIVIADB_NATIVE_ADDR not set: the masked-field test is NOT run");
        return;
    };
    let key = env("OLIVIADB_API_KEY").unwrap();
    let n = if env("OLIVIADB_NATIVE_TLS").as_deref() == Some("1") {
        let tls = TlsOptions { ca_file: Some(env("OLIVIADB_CA_FILE").unwrap().into()), ..Default::default() };
        Native::connect_tls(&addr, &tls, "token", &key).unwrap()
    } else {
        Native::connect_tcp(&addr, "token", &key).unwrap()
    };
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros();
    let id = format!("r{:x}", t % 0xffff_ffff);
    let path = format!("Account/{id}");
    let mut http = Client::builder([env("OLIVIADB_SERVER_URL").unwrap()]).api_key(&key);
    if let Some(ca) = env("OLIVIADB_CA_FILE") {
        http = http.ca_file(ca).unwrap();
    }
    let http = http.build().unwrap();
    let node = AggPath::new("Account").key([&id]);
    let (status, body) = n.write("POST", &path, &json!({"fields": {"label": "one", "secret": "s3cret-123"}})).unwrap();
    assert_eq!(status, 201, "{body}");
    let read = http.agg_get(&node, None).unwrap().fields;
    assert_ne!(read["secret"], "s3cret-123");
    for fields in [json!({"label": "two", "secret": read["secret"]}), json!({"label": "two"})] {
        let refused = n.write("PUT", &path, &json!({"fields": fields})).unwrap_err();
        let Error::Api(problem) = refused else { panic!("{refused}") };
        assert_eq!(problem.status, 422, "{}", problem.detail);
        let members = problem.members.expect("the refusal names the field");
        assert_eq!((members.reason.as_deref(), members.field.as_deref()), (Some("masked-value"), Some("secret")));
    }
    let (status, body) = n.write("PATCH", &path, &json!({"fields": {"label": "three"}})).unwrap();
    assert_eq!(status, 200, "{body}");
    let after = http.agg_get(&node, None).unwrap().fields;
    assert_eq!(after["label"], "three");
    assert_eq!(after["secret"], read["secret"]);
}
