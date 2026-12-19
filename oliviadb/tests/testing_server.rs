// SPDX-License-Identifier: Apache-2.0
//! `oliviadb::testing::OliviaDbServer` on a real `oliviadb-server` binary (OLIVIADB_SERVER_BIN): the
//! ports come from the given range, both protocols answer with the server's certificate, and
//! nothing is left behind. Skipped without OLIVIADB_SERVER_BIN (a failure under
//! OLIVIADB_REQUIRE_IMAGE=1). OliviaDB/oliviadb#119.

use oliviadb::testing::OliviaDbServer;
use std::path::Path;

#[test]
fn starts_in_the_given_range_answers_and_leaves_nothing_behind() {
    let Some(bin) = std::env::var("OLIVIADB_SERVER_BIN").ok().filter(|v| !v.is_empty()) else {
        assert!(std::env::var("OLIVIADB_REQUIRE_IMAGE").as_deref() != Ok("1"), "OLIVIADB_REQUIRE_IMAGE=1 but OLIVIADB_SERVER_BIN is not set");
        eprintln!("OLIVIADB_SERVER_BIN not set: the test server is NOT tested");
        return;
    };
    let schema = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/sdk.olv");
    let mut srv = OliviaDbServer::new(bin).name("olv-server-it").port_range(21100, 21200).schema(&schema).principal("sdk-agent").start().unwrap();
    assert!((21100..=21200).contains(&srv.native_port()));
    let ca = srv.ca_file().unwrap();
    assert!(ca.parent().unwrap().file_name().unwrap().to_string_lossy().starts_with("olv-server-it-"));
    srv.http().unwrap();
    srv.connect().unwrap().get("/Shelf", &[]).unwrap();
    srv.stop();
    assert!(!ca.exists(), "the directory is removed at stop");
    assert!(srv.ca_file().is_err());
}
