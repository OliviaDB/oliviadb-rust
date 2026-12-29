// SPDX-License-Identifier: Apache-2.0
//! Verifies every deprecated Rust symbol in the 0.7.1 inventory emits a `rustc` deprecation lint
//! warning (fails if any `#[deprecated]` attribute is missing).

use std::path::{Path, PathBuf};
use std::process::Command;

/// Locate the dependency search directories containing compiled `.rlib` artifacts.
/// Supports both classic `target/<profile>/deps` and Cargo's per-unit `target/<profile>/build/<crate>/<hash>/out` layout.
fn search_dirs() -> Vec<PathBuf> {
    let exe = std::env::current_exe().expect("current_exe");
    let parent = exe.parent().expect("test binary parent").to_path_buf();
    if has_rlib(&parent, "liboliviadb-") {
        return vec![parent];
    }
    let mut dirs = Vec::new();
    for dir in exe.ancestors().skip(1) {
        let build = dir.join("build");
        if build.is_dir() {
            let deps = dir.join("deps");
            if deps.is_dir() {
                dirs.push(deps);
            }
            if let Ok(crates) = std::fs::read_dir(&build) {
                for cr in crates.flatten() {
                    if let Ok(units) = std::fs::read_dir(cr.path()) {
                        for u in units.flatten() {
                            let out = u.path().join("out");
                            if out.is_dir() {
                                dirs.push(out);
                            }
                        }
                    }
                }
            }
            break;
        }
    }
    if dirs.is_empty() {
        dirs.push(parent);
    }
    dirs
}

fn has_rlib(dir: &Path, prefix: &str) -> bool {
    std::fs::read_dir(dir).ok().is_some_and(|rd| rd.flatten().any(|e| e.file_name().to_str().is_some_and(|n| n.starts_with(prefix) && n.ends_with(".rlib"))))
}

fn all_rlibs(dirs: &[PathBuf], prefix: &str) -> Vec<PathBuf> {
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for deps in dirs {
        for entry in std::fs::read_dir(deps).into_iter().flatten().flatten() {
            let p = entry.path();
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else { continue };
            if name.starts_with(prefix) && name.ends_with(".rlib") {
                let mtime = entry.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
                found.push((mtime, p));
            }
        }
    }
    found.sort_by_key(|a| std::cmp::Reverse(a.0));
    found.into_iter().map(|(_, p)| p).collect()
}

/// Pick the `libserde_json-*.rlib` matching the `serde_json` that `oliviadb_rlib` links against
/// (there may be multiple feature-set builds of `serde_json` in `target/`).
fn find_serde_json_rlib(dirs: &[PathBuf], rustc: &str, oliviadb_rlib: &Path, tmp: &Path) -> PathBuf {
    let candidates = all_rlibs(dirs, "libserde_json-");
    assert!(!candidates.is_empty(), "no libserde_json-*.rlib in {dirs:?}");
    let probe = tmp.join("serde_check.rs");
    let out = tmp.join("libserde_check.rlib");
    std::fs::write(&probe, "pub fn f(v: serde_json::Value) -> oliviadb::memory::StatePut { oliviadb::memory::StatePut { value: v, ..Default::default() } }\n")
        .unwrap();
    for cand in &candidates {
        let mut cmd = Command::new(rustc);
        cmd.args(["--edition=2021", "--crate-type=lib", "--crate-name=serde_check"]);
        add_search_dirs(&mut cmd, dirs);
        if cmd
            .arg("--extern")
            .arg(format!("oliviadb={}", oliviadb_rlib.display()))
            .arg("--extern")
            .arg(format!("serde_json={}", cand.display()))
            .arg("-o")
            .arg(&out)
            .arg(&probe)
            .output()
            .is_ok_and(|o| o.status.success())
        {
            let _ = std::fs::remove_file(&probe);
            let _ = std::fs::remove_file(&out);
            return cand.clone();
        }
    }
    panic!("no libserde_json-*.rlib matching {} among {candidates:?}", oliviadb_rlib.display());
}

/// Pick the `liboliviadb-*.rlib` that has the features this test build enabled (`http`, and `async`
/// when `cfg!(feature = "async")`), avoiding `--no-default-features` artifacts left in `target/`.
fn find_oliviadb_rlib(dirs: &[PathBuf], rustc: &str, tmp: &Path) -> PathBuf {
    let candidates = all_rlibs(dirs, "liboliviadb-");
    assert!(!candidates.is_empty(), "no liboliviadb-*.rlib in {dirs:?}");
    let mut check_code = String::from("pub type _A = oliviadb::memory::StatePut;\n");
    if cfg!(feature = "async") {
        check_code.push_str("#[allow(deprecated)] pub type _B = oliviadb::aio::AsyncDb;\n");
    }
    let probe = tmp.join("feat_check.rs");
    let out = tmp.join("libfeat_check.rlib");
    std::fs::write(&probe, check_code).unwrap();
    for cand in &candidates {
        let mut cmd = Command::new(rustc);
        cmd.args(["--edition=2021", "--crate-type=lib", "--crate-name=feat_check"]);
        add_search_dirs(&mut cmd, dirs);
        if cmd.arg("--extern").arg(format!("oliviadb={}", cand.display())).arg("-o").arg(&out).arg(&probe).output().is_ok_and(|o| o.status.success()) {
            let _ = std::fs::remove_file(&probe);
            let _ = std::fs::remove_file(&out);
            return cand.clone();
        }
    }
    panic!("no liboliviadb-*.rlib with required features among {candidates:?}");
}

fn add_search_dirs(cmd: &mut Command, dirs: &[PathBuf]) {
    for d in dirs {
        cmd.arg("-L").arg(format!("dependency={}", d.display()));
    }
}

#[test]
fn rustc_emits_deprecation_warnings_for_every_deprecated_symbol() {
    let dirs = search_dirs();
    let dir = std::env::temp_dir().join(format!("oliviadb-rust-dep-lint-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let oliviadb_rlib = find_oliviadb_rlib(&dirs, &rustc, &dir);
    let src = dir.join("probe.rs");
    let out = dir.join("libprobe.rlib");

    // Touch every deprecated symbol from the 0.7.1 inventory table; omit `AsyncDb` if the `async`
    // feature was not enabled in this test build.
    let async_probe = if cfg!(feature = "async") {
        r#"
pub fn use_async_db(db: oliviadb::dsl::Db) -> oliviadb::aio::AsyncDb {
    oliviadb::aio::AsyncDb::new(db)
}
"#
    } else {
        ""
    };
    let code = format!(
        r#"
pub fn use_dsl_db(c: oliviadb::Client) -> oliviadb::dsl::Db {{
    oliviadb::dsl::Db::new(c)
}}
{async_probe}
pub fn use_decimal_new() -> oliviadb::dsl::Decimal {{
    oliviadb::dsl::Decimal::new(100, 2)
}}
pub fn use_ref_is_none(r: &oliviadb::dsl::Ref<()>) -> bool {{
    r.is_none()
}}
pub fn use_page_next(p: &oliviadb::dsl::Page<()>) -> &Option<String> {{
    &p.next
}}
pub fn use_twin_at() -> oliviadb::typed::Twin {{
    oliviadb::typed::Twin::At(0)
}}
pub fn use_v2_retry_run() -> oliviadb::v2::retry::RetryStats {{
    let clock = oliviadb::v2::retry::SystemClock::new();
    let (_, stats) = oliviadb::v2::retry::run(
        oliviadb::v2::retry::CallKind::Read,
        oliviadb::v2::retry::RetryBudget::background(),
        &clock,
        |_| {{}},
        |_| Ok::<i32, oliviadb::v2::retry::AttemptError<()>>(1),
    );
    stats
}}
pub fn use_state_put_expected_version() -> oliviadb::memory::StatePut {{
    oliviadb::memory::StatePut {{
        expected_version: Some(oliviadb::Version(0)),
        ..Default::default()
    }}
}}
"#
    );
    std::fs::write(&src, code).unwrap();

    let mut cmd = Command::new(&rustc);
    cmd.args(["--edition=2021", "--crate-type=lib", "--crate-name=dep_probe", "-W", "deprecated"]);
    add_search_dirs(&mut cmd, &dirs);
    let output = cmd.arg("--extern").arg(format!("oliviadb={}", oliviadb_rlib.display())).arg("-o").arg(&out).arg(&src).output().expect("invoke rustc");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "deprecated probe must still compile:\n{stderr}");

    let mut expected = vec![
        "deprecated struct `oliviadb::dsl::Db`",
        "deprecated associated function `oliviadb::dsl::Decimal::new`",
        "deprecated method `oliviadb::dsl::Ref::<T>::is_none`",
        "deprecated field `oliviadb::dsl::Page::next`",
        "deprecated tuple variant `oliviadb::typed::Twin::At`",
        "deprecated struct `oliviadb::v2::retry::RetryBudget`",
        "deprecated function `oliviadb::v2::retry::run`",
        "deprecated field `oliviadb::memory::StatePut::expected_version`",
    ];
    if cfg!(feature = "async") {
        expected.push("deprecated struct `oliviadb::aio::AsyncDb`");
    }
    for needle in expected {
        assert!(stderr.contains(needle), "missing rustc deprecation warning {needle:?} in:\n{stderr}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn api1_code_generated_by_070_compiles_and_runs_against_071() {
    let dirs = search_dirs();
    let dir = std::env::temp_dir().join(format!("oliviadb-rust-compat-070-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let oliviadb_rlib = find_oliviadb_rlib(&dirs, &rustc, &dir);
    let serde_json_rlib = find_serde_json_rlib(&dirs, &rustc, &oliviadb_rlib, &dir);

    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/compat_070_api1.rs.txt");
    let gen_src = dir.join("compat_app.rs");
    std::fs::copy(&fixture, &gen_src).unwrap();
    let gen_rlib = dir.join("libcompat_app.rlib");

    let mut cmd = Command::new(&rustc);
    cmd.args(["--edition=2021", "--crate-type=lib", "--crate-name=compat_app"]);
    add_search_dirs(&mut cmd, &dirs);
    let out = cmd
        .arg("--extern")
        .arg(format!("oliviadb={}", oliviadb_rlib.display()))
        .arg("--extern")
        .arg(format!("serde_json={}", serde_json_rlib.display()))
        .arg("-o")
        .arg(&gen_rlib)
        .arg(&gen_src)
        .output()
        .expect("compile 0.7.0 generated crate");
    assert!(out.status.success(), "0.7.0 generated API 1 must compile:\n{}", String::from_utf8_lossy(&out.stderr));

    let main_src = dir.join("main.rs");
    let main_bin = dir.join("compat_runner");
    std::fs::write(
        &main_src,
        r##"
use compat_app::prelude::*;
use oliviadb::dsl::{Conn, Model};
use oliviadb::{Result, Transport};
use std::collections::BTreeMap;
use std::sync::Mutex;

struct Fake(Mutex<BTreeMap<String, String>>);

impl Transport for Fake {
    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        let mut s = self.0.lock().unwrap();
        if method == "POST" && path.starts_with("/v1/aggregates/Note/") {
            let id = path.trim_start_matches("/v1/aggregates/Note/").to_string();
            let v: serde_json::Value = serde_json::from_str(body.unwrap()).unwrap();
            s.insert(id.clone(), v["fields"]["body"].as_str().unwrap().to_string());
            return Ok((201, format!(r#"{{"path":"Note/{id}","version":"1"}}"#)));
        }
        if method == "GET" && path.starts_with("/v1/aggregates/Note/") {
            let id = path.trim_start_matches("/v1/aggregates/Note/");
            let text = s.get(id).unwrap();
            return Ok((
                200,
                serde_json::json!({
                    "path": format!("Note/{id}"),
                    "type": "Note",
                    "key": {"id": id},
                    "fields": {"body": text},
                    "layout": Note::LAYOUT,
                    "version": "1",
                })
                .to_string(),
            ));
        }
        if method == "GET" && path.starts_with("/v1/aggregates/Note") {
            let nodes: Vec<_> = s
                .iter()
                .map(|(id, text)| {
                    serde_json::json!({
                        "path": format!("Note/{id}"),
                        "type": "Note",
                        "key": {"id": id},
                        "fields": {"body": text},
                        "layout": Note::LAYOUT,
                    })
                })
                .collect();
            return Ok((200, serde_json::json!({"nodes": nodes, "next": null, "version": "1"}).to_string()));
        }
        panic!("unexpected {method} {path}");
    }
}

fn main() {
    #[allow(deprecated)]
    let db = Db::new(Conn::Http(Box::new(Fake(Default::default()))));
    db.insert(Note::all(), NewNote { id: "n1".into(), body: "hello from 0.7.0".into() }).send().unwrap();
    let got = db.get(Note::key("n1")).send().unwrap();
    assert_eq!((got.id.as_str(), got.body.as_str()), ("n1", "hello from 0.7.0"));
    let page = db.list(Note::all()).send().unwrap();
    assert_eq!(page.nodes.len(), 1);
    assert_eq!(page.nodes[0].body, "hello from 0.7.0");
}
"##,
    )
    .unwrap();
    let mut cmd = Command::new(&rustc);
    cmd.args(["--edition=2021", "--crate-type=bin"]);
    add_search_dirs(&mut cmd, &dirs);
    let out = cmd
        .arg("--extern")
        .arg(format!("oliviadb={}", oliviadb_rlib.display()))
        .arg("--extern")
        .arg(format!("serde_json={}", serde_json_rlib.display()))
        .arg("--extern")
        .arg(format!("compat_app={}", gen_rlib.display()))
        .arg("-o")
        .arg(&main_bin)
        .arg(&main_src)
        .output()
        .expect("compile 0.7.0 runner");
    assert!(out.status.success(), "0.7.0 runner must compile:\n{}", String::from_utf8_lossy(&out.stderr));
    let run = Command::new(&main_bin).output().expect("run 0.7.0 compat binary");
    assert!(run.status.success(), "0.7.0 compat binary failed:\n{}", String::from_utf8_lossy(&run.stderr));
    let _ = std::fs::remove_dir_all(&dir);
}
