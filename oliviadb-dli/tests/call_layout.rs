// SPDX-License-Identifier: Apache-2.0
//! A call site's layout (`Program::call_layout`, C ABI 16 `oliviadb_call_layout`; spec
//! `dli-programs.md` 3.5, `schema.md` 4.1 and 4.2) in process and through a DL/I server: the
//! layout's number (the same layout, the same number), refusals of a PCB the PSB does not have
//! and of a segment the database does not have, the writes after it, and (through the server,
//! read with the admin API: `GET /v1/admin/layouts`, `/v1/admin/layouts/{id}`) the registry
//! keeping the copybook's text with the layout. Needs OLIVIADB_DLI_LIB; the client-mode test
//! needs the test server (tools/test-server.sh) and curl. Skipped, said so, unless
//! OLIVIADB_REQUIRE_DLI=1.

use oliviadb_dli::{Error, Library, Runtime, Ssa, Status};

const DBD: &str = include_str!("../../tests/fixtures/dli/bankdb.dbd");
const PSBA: &str = include_str!("../../tests/fixtures/dli/readpsb.psb");

/// Segment CUST of the fixture's BANKDB (20 bytes), JSON of spec schema.md 4.1 with its source.
const TEXT: &str = "       01 CUST-REC.\n          05 CUSTNO PIC X(6).\n          05 REST   PIC X(14).\n";

fn layout() -> String {
    serde_json::json!({
        "fields": [
            {"encoding": "char(819)", "length": 6, "name": "CUSTNO", "number": 1, "offset": 0},
            {"encoding": "char(819)", "length": 14, "name": "REST", "number": 2, "offset": 6}
        ],
        "length": 20, "node_type": "CUST", "variants": [],
        "source": {"kind": "copybook", "name": "RSCALLST", "text": TEXT}
    })
    .to_string()
}

const NOSEG: &str = r#"{"fields":[],"length":4,"node_type":"NOSUCH","variants":[]}"#;

fn library() -> Option<Library> {
    if std::env::var_os("OLIVIADB_DLI_LIB").is_none_or(|v| v.is_empty()) {
        assert!(std::env::var("OLIVIADB_REQUIRE_DLI").as_deref() != Ok("1"), "OLIVIADB_REQUIRE_DLI=1 but OLIVIADB_DLI_LIB is not set");
        eprintln!("SKIPPED: OLIVIADB_DLI_LIB is not set (the DL/I library); these tests did not run");
        return None;
    }
    Some(Library::load().expect("load OLIVIADB_DLI_LIB"))
}

/// The calls, the same in both modes: roots R00001 and R00002 written after the layout.
fn calls(sys: &oliviadb_dli::System) {
    sys.define(DBD).unwrap();
    sys.define(PSBA).unwrap();
    let mut p = sys.schedule("READPSB", Runtime::AsciiBigEndian).unwrap();
    let l = layout();
    let n = p.call_layout(1, &l, None).unwrap();
    assert!(n >= 1, "a local number: {n}");
    assert!(matches!(p.call_layout(2, &l, None), Err(Error::Library(m)) if m.contains("PCB")));
    assert!(matches!(p.call_layout(1, NOSEG, None), Err(Error::Library(_))));
    let cust = Ssa::new("CUST").build().unwrap();
    assert_eq!(p.call(1, "ISRT", &mut b"R00001ONE           ".to_vec(), &[&cust]).unwrap(), Status::BLANK);
    assert_eq!(p.call_layout(1, &l, None).unwrap(), n, "the same layout, the same number");
    assert_eq!(p.call(1, "ISRT", &mut b"R00002TWO           ".to_vec(), &[&cust]).unwrap(), Status::BLANK);
    p.terminate().unwrap();
}

#[test]
fn call_layout_in_process() {
    let Some(lib) = library() else { return };
    let dir = std::env::temp_dir().join(format!("oliviadb-dli-rs-layout-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let sys = lib.open(&dir, true).unwrap();
    calls(&sys);
    drop(sys);
    let _ = std::fs::remove_dir_all(&dir);
}

/// GET of the test server's admin API with its admin key, as JSON.
fn admin_get(path: &str) -> serde_json::Value {
    let url = format!("{}{path}", std::env::var("OLIVIADB_SERVER_URL").expect("OLIVIADB_SERVER_URL"));
    let mut c = std::process::Command::new("curl");
    c.args(["-fsS", "-H"]).arg(format!("Authorization: Token {}", std::env::var("OLIVIADB_ADMIN_KEY").expect("OLIVIADB_ADMIN_KEY")));
    if let Ok(ca) = std::env::var("OLIVIADB_CA_FILE") {
        c.arg("--cacert").arg(ca);
    }
    let o = c.arg(&url).output().expect("curl");
    assert!(o.status.success(), "GET {url}: {}", String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).unwrap()
}

#[test]
fn call_layout_through_a_server() {
    let Some(lib) = library() else { return };
    let Some(addr) = std::env::var("OLIVIADB_DLI_TEST_SERVER").ok().filter(|v| !v.is_empty()) else {
        assert!(std::env::var("OLIVIADB_REQUIRE_DLI").as_deref() != Ok("1"), "OLIVIADB_REQUIRE_DLI=1 but OLIVIADB_DLI_TEST_SERVER is not set");
        eprintln!("SKIPPED: OLIVIADB_DLI_TEST_SERVER is not set (a DL/I server); the client-mode test did not run");
        return;
    };
    let opts = oliviadb_dli::ConnectOptions {
        key: std::env::var("OLIVIADB_API_KEY").ok(),
        ca_file: std::env::var("OLIVIADB_CA_FILE").ok(),
        server_name: Some("localhost".into()),
        ..Default::default()
    };
    let sys = lib.connect(&addr, &opts).unwrap();
    calls(&sys);
    drop(sys);
    let all = admin_get("/v1/admin/layouts");
    let ids: Vec<&str> = all["layouts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|l| l["sources"].as_array().unwrap().iter().any(|s| s["name"] == "RSCALLST"))
        .map(|l| l["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 1, "{all}");
    let one = admin_get(&format!("/v1/admin/layouts/{}", ids[0]));
    let src: Vec<&serde_json::Value> = one["sources"].as_array().unwrap().iter().filter(|s| s["name"] == "RSCALLST").collect();
    assert_eq!(src.len(), 1, "{one}");
    assert_eq!(src[0]["kind"], "copybook");
    assert_eq!(src[0]["text"], TEXT);
    assert_eq!(one["node_type"], "CUST");
}
