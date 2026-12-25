// SPDX-License-Identifier: Apache-2.0
//! The typed code generated from tests/fixtures/sdk.olv (profile `sdk`) by the core's command
//! line (OLIVIADB_GENERATOR, `oliviadb schema client --lang rust --sdk path:...`) is built on
//! this crate's `oliviadb::dsl`, clippy-clean, a patch with a field the profile does not grant
//! does not compile, and tests/generated/sdk_main.rs runs against the live server.
//! Skipped without OLIVIADB_GENERATOR and OLIVIADB_SERVER_URL; a failure then under
//! OLIVIADB_REQUIRE_SERVER=1.

use std::path::{Path, PathBuf};
use std::process::Command;

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

fn ok(o: &std::process::Output, what: &str) {
    assert!(o.status.success(), "{what} failed:\n{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
}

/// `cargo <args>` in `dir`, offline first (the crates are this workspace's), then fetching.
fn cargo(dir: &Path, target: &Path, args: &[&str]) -> std::process::Output {
    let run = |offline: bool| {
        let mut c = Command::new(env!("CARGO"));
        c.args(args).current_dir(dir).env("CARGO_TARGET_DIR", target).env_remove("RUSTFLAGS");
        if offline {
            c.arg("--offline");
        }
        c.output().unwrap()
    };
    let o = run(true);
    if o.status.success() || !String::from_utf8_lossy(&o.stderr).contains("offline") {
        return o;
    }
    run(false)
}

#[test]
fn generated_client_on_this_sdk() {
    let (Some(generator), Some(url)) = (env("OLIVIADB_GENERATOR"), env("OLIVIADB_SERVER_URL")) else {
        assert!(env("OLIVIADB_REQUIRE_SERVER").as_deref() != Some("1"), "OLIVIADB_REQUIRE_SERVER=1 without OLIVIADB_GENERATOR and OLIVIADB_SERVER_URL");
        eprintln!("OLIVIADB_GENERATOR or OLIVIADB_SERVER_URL not set: the generated client is NOT tested");
        return;
    };
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let sdk = here.canonicalize().unwrap();
    let fixture = here.join("../tests/fixtures/sdk.olv");
    let tag = format!("g{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros() % 0xffff_ffff);
    let dir: PathBuf = std::env::temp_dir().join(format!("oliviadb-rust-gen-{tag}"));
    std::fs::create_dir_all(dir.join("runner/src/bin")).unwrap();
    std::fs::copy(&fixture, dir.join("sdk.olv")).unwrap();
    // The generator runs in `dir` with relative paths (it may be a container with `dir` mounted).
    let o = Command::new(&generator)
        .args(["schema", "client", "sdk.olv", "--lang", "rust", "--profile", "sdk", "--out", "client", "--sdk"])
        .arg(format!("path:{}", sdk.display()))
        .current_dir(&dir)
        .output()
        .unwrap();
    ok(&o, "oliviadb schema client");
    let lib = std::fs::read_to_string(dir.join("client/src/lib.rs")).unwrap();
    assert!(lib.contains("pub use oliviadb::dsl::*;"), "the generated crate's runtime is the SDK");
    std::fs::write(
        dir.join("runner/Cargo.toml"),
        format!(
            "[package]\nname = \"runner\"\nversion = \"0.0.0\"\nedition = \"2021\"\npublish = false\n\n[workspace]\n\n[dependencies]\nsdk-sdk = {{ path = \"../client\" }}\noliviadb = {{ path = {:?}, features = [\"async-tls\"] }}\ntokio = {{ version = \"1\", features = [\"rt-multi-thread\", \"macros\", \"time\", \"sync\", \"net\", \"io-util\"] }}\n",
            sdk.display().to_string()
        ),
    )
    .unwrap();
    std::fs::copy(here.join("tests/generated/sdk_main.rs"), dir.join("runner/src/main.rs")).unwrap();
    std::fs::copy(here.join("tests/generated/async_load.rs"), dir.join("runner/src/bin/async_load.rs")).unwrap();
    std::fs::copy(here.join("tests/generated/node_origin.rs"), dir.join("runner/src/bin/node_origin.rs")).unwrap();
    std::fs::copy(here.join("tests/generated/node_origin_key.rs"), dir.join("runner/src/bin/node_origin_key.rs")).unwrap();
    std::fs::copy(here.join("tests/generated/readme_examples.rs"), dir.join("runner/src/bin/readme_examples.rs")).unwrap();
    std::fs::copy(here.join("tests/generated/bad_patch.rs"), dir.join("runner/src/bin/bad.rs")).unwrap();
    std::fs::copy(here.join("tests/generated/bad_put.rs"), dir.join("runner/src/bin/bad_put.rs")).unwrap();
    std::fs::copy(here.join("tests/generated/bad_pattern.rs"), dir.join("runner/src/bin/bad_pattern.rs")).unwrap();
    std::fs::copy(here.join("tests/generated/bad_after.rs"), dir.join("runner/src/bin/bad_after.rs")).unwrap();
    std::fs::copy(here.join("tests/generated/bad_bound.rs"), dir.join("runner/src/bin/bad_bound.rs")).unwrap();
    let target = here.join("../target/generated-clients");
    let r = dir.join("runner");
    ok(&cargo(&r, &target, &["clippy", "--bin", "runner", "--", "-D", "warnings"]), "cargo clippy (generated client)");
    ok(&cargo(&r, &target, &["clippy", "--bin", "async_load", "--", "-D", "warnings"]), "cargo clippy (generated client, async)");
    let o = cargo(&r, &target, &["check", "--bin", "bad"]);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success() && err.contains("set_title"), "bad_patch.rs must not compile:\n{err}");
    let o = cargo(&r, &target, &["check", "--bin", "bad_put"]);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success() && err.contains("CanPut"), "bad_put.rs must not compile:\n{err}");
    let o = cargo(&r, &target, &["check", "--bin", "bad_pattern"]);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success() && err.contains("CanDelete"), "bad_pattern.rs must not compile (a pattern is not a node path):\n{err}");
    let o = cargo(&r, &target, &["check", "--bin", "bad_after"]);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success() && err.contains("IntoAfter"), "bad_after.rs must not compile (`after` of a &String):\n{err}");
    let o = cargo(&r, &target, &["check", "--bin", "bad_bound"]);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success() && err.contains("Addable"), "bad_bound.rs must not compile (a field of another node):\n{err}");
    ok(&cargo(&r, &target, &["build", "--bin", "runner"]), "cargo build (generated client)");
    let o = Command::new(target.join("debug/runner"))
        .env("OLIVIADB_URL", url)
        .env("OLIVIADB_KEY", env("OLIVIADB_API_KEY").unwrap())
        .env("OLIVIADB_CA_FILE", env("OLIVIADB_CA_FILE").unwrap_or_default())
        .env("OLIVIADB_TAG", &tag)
        .output()
        .unwrap();
    ok(&o, "the generated client's program");
    // OliviaDB/oliviadb#557: a model is not written to the record of another model's path, nor, with a
    // changed key, to the record of its own.
    for bin in ["node_origin", "node_origin_key"] {
        ok(&cargo(&r, &target, &["clippy", "--bin", bin, "--", "-D", "warnings"]), "cargo clippy (node origin)");
        ok(&cargo(&r, &target, &["build", "--bin", bin]), "cargo build (node origin)");
        let o = Command::new(target.join("debug").join(bin))
            .env("OLIVIADB_URL", env("OLIVIADB_SERVER_URL").unwrap())
            .env("OLIVIADB_KEY", env("OLIVIADB_API_KEY").unwrap())
            .env("OLIVIADB_CA_FILE", env("OLIVIADB_CA_FILE").unwrap_or_default())
            .env("OLIVIADB_TAG", &tag)
            .output()
            .unwrap();
        ok(&o, "the node origin program");
    }
    // The README's examples of the 0.6 reads, writes and refusals (as_of_time, txn_keyed, desc, group_by,
    // Refusal, Guards, the start of a change stream), on the live server over HTTP and native.
    ok(&cargo(&r, &target, &["clippy", "--bin", "readme_examples", "--", "-D", "warnings"]), "cargo clippy (README examples)");
    ok(&cargo(&r, &target, &["build", "--bin", "readme_examples"]), "cargo build (README examples)");
    if let Some(addr) = env("OLIVIADB_NATIVE_ADDR") {
        let o = Command::new(target.join("debug/readme_examples"))
            .env("OLIVIADB_URL", env("OLIVIADB_SERVER_URL").unwrap())
            .env("OLIVIADB_NATIVE_ADDR", addr)
            .env("OLIVIADB_NATIVE_TLS", env("OLIVIADB_NATIVE_TLS").unwrap_or_default())
            .env("OLIVIADB_KEY", env("OLIVIADB_API_KEY").unwrap())
            .env("OLIVIADB_CA_FILE", env("OLIVIADB_CA_FILE").unwrap_or_default())
            .env("OLIVIADB_TAG", &tag)
            .output()
            .unwrap();
        ok(&o, "the README examples");
    } else {
        assert!(env("OLIVIADB_REQUIRE_SERVER").as_deref() != Some("1"), "OLIVIADB_REQUIRE_SERVER=1 without OLIVIADB_NATIVE_ADDR");
        eprintln!("OLIVIADB_NATIVE_ADDR not set: the README examples are NOT run");
    }
    // OliviaDB/oliviadb#105: 1000 concurrent typed async calls, two workers, a dead blocking pool.
    ok(&cargo(&r, &target, &["build", "--bin", "async_load"]), "cargo build (generated client, async)");
    if let Some(addr) = env("OLIVIADB_NATIVE_ADDR") {
        let o = Command::new(target.join("debug/async_load"))
            .env("OLIVIADB_NATIVE_ADDR", addr)
            .env("OLIVIADB_NATIVE_TLS", env("OLIVIADB_NATIVE_TLS").unwrap_or_default())
            .env("OLIVIADB_KEY", env("OLIVIADB_API_KEY").unwrap())
            .env("OLIVIADB_CA_FILE", env("OLIVIADB_CA_FILE").unwrap_or_default())
            .env("OLIVIADB_TAG", &tag)
            .output()
            .unwrap();
        ok(&o, "the async load program");
    } else {
        assert!(env("OLIVIADB_REQUIRE_SERVER").as_deref() != Some("1"), "OLIVIADB_REQUIRE_SERVER=1 without OLIVIADB_NATIVE_ADDR");
        eprintln!("OLIVIADB_NATIVE_ADDR not set: the async load test is NOT run");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
