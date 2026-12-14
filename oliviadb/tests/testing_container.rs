// SPDX-License-Identifier: Apache-2.0
//! `oliviadb::testing::OliviaDbContainer` on a real image (OLIVIADB_IMAGE, the `docker` command):
//! both protocols with the container's certificate, a restart with another schema that keeps
//! ports, keys and data, and the command line in the container. Skipped without OLIVIADB_IMAGE
//! (a failure under OLIVIADB_REQUIRE_IMAGE=1).

use oliviadb::memory::StatePut;
use oliviadb::testing::OliviaDbContainer;
use serde_json::json;
use std::path::Path;

fn image() -> Option<String> {
    let i = std::env::var("OLIVIADB_IMAGE").ok().filter(|v| !v.is_empty());
    if i.is_none() {
        assert!(std::env::var("OLIVIADB_REQUIRE_IMAGE").as_deref() != Ok("1"), "OLIVIADB_REQUIRE_IMAGE=1 but OLIVIADB_IMAGE is not set");
        eprintln!("OLIVIADB_IMAGE not set: the test container is NOT tested");
    }
    i
}

#[test]
fn http_native_restart_and_cli() {
    let Some(image) = image() else { return };
    let schema = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/sdk.olv");
    let mut db = OliviaDbContainer::new(&image).schema(&schema);
    db.add_key("sdk-agent").unwrap();
    db.start().unwrap();
    let http = db.http("sdk-agent").unwrap();
    http.state_put(&StatePut { namespace: vec!["tc".into()], key: "k".into(), value: json!({"a": 1}), ..Default::default() }).unwrap();
    assert_eq!(http.state_get(&["tc"], "k").unwrap().unwrap()["value"], json!({"a": 1}));
    db.connect("sdk-agent").unwrap().get("/Shelf", &[]).unwrap();
    let before = (db.http_url(), db.native_port(), db.key("sdk-agent").unwrap().to_string());

    let v2 = std::env::temp_dir().join(format!("sdk2-{}.olv", std::process::id()));
    let text = std::fs::read_to_string(&schema)
        .unwrap()
        .replace("version 1", "version 2")
        .replace("  1 label: string(40)\n", "  1 label: string(40)\n  3 note: string(20)\n");
    std::fs::write(&v2, text).unwrap();
    db.restart_with(&v2).unwrap();
    let _ = std::fs::remove_file(&v2);
    assert_eq!(before, (db.http_url(), db.native_port(), db.key("sdk-agent").unwrap().to_string()));
    let http = db.http("sdk-agent").unwrap();
    assert_eq!(http.state_get(&["tc"], "k").unwrap().unwrap()["value"], json!({"a": 1}), "data survives the restart");
    let r = db.cli(&["schema", "check", "/data/schema.olv"]).unwrap();
    assert!(r.success, "{}{}", r.stdout, r.stderr);
    db.stop();
    assert!(db.ca_file().is_err());
}

#[test]
fn fresh_tenants_are_isolated_and_a_fixture_seeds_one() {
    let Some(image) = image() else { return };
    let schema = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/sdk.olv");
    let mut db = OliviaDbContainer::new(&image).schema(&schema);
    db.add_key("sdk-agent").unwrap();
    db.start().unwrap();
    let a = db.fresh_tenant("sdk-agent", &[], &["read", "memory"]).unwrap();
    let b = db.fresh_tenant("sdk-agent", &[], &["read", "memory"]).unwrap();
    assert_ne!(a.tenant(), b.tenant());

    let dir = std::env::temp_dir().join(format!("olv-fixture-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let fixture = dir.join("shelves.ndjson");
    std::fs::write(
        &fixture,
        "# two shelves\n{\"op\":\"insert\",\"path\":\"Shelf/s1\",\"fields\":{\"label\":\"one\",\"count\":1}}\n\
         {\"op\":\"insert\",\"path\":\"Shelf/s2\",\"fields\":{\"label\":\"two\",\"count\":2}}\n",
    )
    .unwrap();
    assert_eq!(a.load_ndjson(&fixture, 1).unwrap(), 2);
    let listing = |c: &oliviadb::Client| -> usize {
        let v: serde_json::Value = oliviadb::typed::call(c, "GET", "/v1/aggregates/Shelf?limit=10", None).unwrap();
        v["nodes"].as_array().unwrap().len()
    };
    assert_eq!(listing(&a.http().unwrap()), 2);
    assert_eq!(listing(&b.http().unwrap()), 0);
    a.connect().unwrap().get("/Shelf", &[]).unwrap();
    let dup = a.load_ndjson(&fixture, 16).unwrap_err().to_string();
    assert!(dup.contains("fixture lines from 2"), "{dup}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The core image holds no curl (its health check is `oliviadb-server --health`): readiness must not
/// depend on it. Run with OLIVIADB_IMAGE set to such an image (built from the core).
#[test]
fn ready_on_an_image_without_curl() {
    let Some(image) = image() else { return };
    let schema = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/sdk.olv");
    let mut db = OliviaDbContainer::new(&image).schema(&schema);
    db.add_key("sdk-agent").unwrap();
    db.start().unwrap();
    let http = db.http("sdk-agent").unwrap();
    http.state_put(&StatePut { namespace: vec!["tc".into()], key: "ready".into(), value: json!({"a": 1}), ..Default::default() }).unwrap();
    assert_eq!(http.state_get(&["tc"], "ready").unwrap().unwrap()["value"], json!({"a": 1}));
    db.stop();
}

/// The configuration of an ephemeral container asks the server for its ephemeral mode: no Docker needed.
#[test]
fn the_ephemeral_configuration_asks_for_the_ephemeral_store() {
    let mut db = OliviaDbContainer::new("img").ephemeral();
    db.add_key("a").unwrap();
    let cfg = db.config_json();
    assert_eq!((cfg["dir"].as_str(), cfg["ephemeral"].as_bool()), (Some(":memory:"), Some(true)));
    let mut db = OliviaDbContainer::new("img");
    db.add_key("a").unwrap();
    let cfg = db.config_json();
    assert_eq!((cfg["dir"].as_str(), cfg.get("ephemeral")), (Some("store"), None));
    // A restart forgets an ephemeral container's data: refused, before anything runs.
    let mut e = OliviaDbContainer::new("img").ephemeral();
    let err = e.restart_with("x.olv").unwrap_err().to_string();
    assert!(err.contains("forgets its data"), "{err}");
}

/// The ephemeral container on an image of 0.5.0 or newer: it works, says so in its log, forgets its data at
/// a restart of the server (the container is restarted with docker), and refuses restart_with.
#[test]
fn an_ephemeral_container_forgets_its_data_at_a_restart() {
    let Some(image) = image() else { return };
    let schema = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/sdk.olv");
    let mut db = OliviaDbContainer::new(&image).schema(&schema).ephemeral();
    db.add_key("sdk-agent").unwrap();
    db.start().unwrap();
    assert!(db.logs().contains("EPHEMERAL mode"), "{}", db.logs());
    let http = db.http("sdk-agent").unwrap();
    http.state_put(&StatePut { namespace: vec!["tc".into()], key: "k".into(), value: json!({"a": 1}), ..Default::default() }).unwrap();
    assert_eq!(http.state_get(&["tc"], "k").unwrap().unwrap()["value"], json!({"a": 1}));
    let id = db.container_id().unwrap().to_string();
    assert!(std::process::Command::new("docker").args(["restart", "-t", "10", &id]).status().unwrap().success());
    for _ in 0..100 {
        if db.http("sdk-agent").and_then(|c| c.state_get(&["tc"], "k").map(|_| ())).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    assert!(db.http("sdk-agent").unwrap().state_get(&["tc"], "k").unwrap().is_none(), "the data is gone after a restart");
    db.stop();
}
