// SPDX-License-Identifier: Apache-2.0
//! Code-first schemas (src/schema.rs): structs deriving `Node` emit the .olv text, which
//! `oliviadb schema check` accepts, a server deploys, `oliviadb codegen` turns back into
//! equivalent structs, and whose incompatible changes are refused. The expected text
//! (tests/fixtures/bank.olv) is the canonical layout of `oliviadb schema fmt`, written out by
//! hand. The CLI and the server come from OLIVIADB_CLI and OLIVIADB_SERVER_BIN
//! (tools/test-server.sh sets them); the tests that need them are skipped without them, or fail with
//! OLIVIADB_REQUIRE_CLI=1.
#![allow(dead_code)]

use oliviadb::schema::{Index, Profile, Schema, SchemaError, DEV_DEPLOY_ENV};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

#[derive(oliviadb::Node)]
#[olv(aggregate)]
struct Customer {
    #[olv(key, ty = "string(12)")]
    id: String,
    #[olv(field = 1, ty = "string(80)", pii = "name", label = "Full name")]
    name: String,
    #[olv(field = 2, ty = "string(120)")]
    email: String,
    #[olv(field = 3, ty = "date")]
    joined: String,
}

#[derive(oliviadb::Node)]
#[olv(child, parent = Customer, unique)]
struct Account {
    #[olv(key, ty = "string(20)")]
    number: String,
    #[olv(field = 1, ty = "string(3)")]
    currency: String,
    #[olv(field = 2, ty = "decimal(18,2)")]
    balance: String,
    #[olv(field = 3, ty = "enum { open = \"O\", closed = \"C\" }")]
    status: String,
}

#[derive(oliviadb::Node)]
#[olv(child, parent = Account, duplicate)]
struct Txn {
    #[olv(key, ty = "timestamp", desc)]
    posted: String,
    #[olv(key)]
    seq: i32,
    #[olv(field = 1, ty = "decimal(18,2)")]
    amount: String,
}

#[derive(oliviadb::Node)]
#[olv(child, parent = Customer, ordered)]
struct Note {
    #[olv(field = 1, ty = "text")]
    text: String,
}

fn bank(version: u32) -> Schema {
    Schema::new("bank", version)
        .node::<Customer>()
        .node::<Account>()
        .node::<Txn>()
        .node::<Note>()
        .index(Index::new::<Customer>("customer_by_email", &["email"]).unique())
        .profile(
            Profile::new("app")
                .service("bank-app")
                .line("consistency strong")
                .line("txn scope cross max 4 records")
                .line("get Customer/{id}/**")
                .line("list Customer limit 100")
                .line("insert Customer")
                .line("lookup customer_by_email -> Customer"),
        )
}

fn cli() -> Option<PathBuf> {
    let c = std::env::var_os("OLIVIADB_CLI").map(PathBuf::from);
    if c.is_none() {
        assert!(std::env::var("OLIVIADB_REQUIRE_CLI").as_deref() != Ok("1"), "OLIVIADB_CLI is required (OLIVIADB_REQUIRE_CLI=1)");
        eprintln!("skipped: OLIVIADB_CLI not set");
    }
    c
}

fn run(cli: &Path, args: &[&str]) -> (i32, String) {
    let o = Command::new(cli).args(args).output().unwrap();
    (o.status.code().unwrap(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("olv-rust-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn emits_the_reference_text() {
    assert_eq!(bank(1).olv().unwrap(), include_str!("fixtures/bank.olv"));
}

#[test]
fn a_child_without_its_parent_is_refused() {
    let e = Schema::new("x", 1).node::<Account>().olv().unwrap_err();
    assert!(e.to_string().contains("Account: its parent Customer is not in the schema"), "{e}");
}

#[test]
fn check_fmt_and_codegen_round_trip() {
    let Some(cli) = cli() else { return };
    let d = dir("check");
    let file = d.join("bank.olv");
    bank(1).write(&file).unwrap();
    let (code, out) = run(&cli, &["schema", "check", file.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("1 aggregates, 1 indexes, 1 profiles"), "{out}");
    assert_eq!(run(&cli, &["schema", "fmt", file.to_str().unwrap()]).1, bank(1).olv().unwrap());
    let gen = d.join("gen");
    let (code, out) = run(&cli, &["codegen", file.to_str().unwrap(), "--lang", "rust", "--out", gen.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    let src = std::fs::read_to_string(gen.join("src/lib.rs")).unwrap();
    let fields = |name: &str| -> Vec<String> {
        let start = src.find(&format!("pub struct {name} {{")).unwrap_or_else(|| panic!("no struct {name}"));
        let body = &src[start..start + src[start..].find("\n}").unwrap()];
        let mut v: Vec<String> = body
            .lines()
            .filter_map(|l| l.trim().strip_prefix("pub ").and_then(|l| l.split(':').next()).map(str::to_string))
            .filter(|n| !["path", "sdk_origin", "is_tree", "ordinal", "accounts", "txns", "notes"].contains(&n.as_str()) && !n.contains(' '))
            .collect();
        v.sort();
        v
    };
    assert_eq!(fields("Customer"), ["email", "id", "joined", "name"]);
    assert_eq!(fields("Account"), ["balance", "currency", "number", "status"]);
    assert_eq!(fields("Txn"), ["amount", "posted", "seq"]);
    assert_eq!(fields("Note"), ["text"]);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn plan_accepts_compatible_and_refuses_incompatible() {
    let Some(cli) = cli() else { return };
    let d = dir("plan");
    let deployed = d.join("deployed.olv");
    bank(1).write(&deployed).unwrap();
    std::env::set_var("OLIVIADB_CLI", &cli);
    let ok = bank(2).plan(&deployed).unwrap();
    assert_eq!(ok.code, 0, "{}", ok.text);
    assert!(ok.text.contains("plan accepted"), "{}", ok.text);
    let wide = d.join("wide.olv");
    std::fs::write(&wide, bank(2).olv().unwrap().replace("key id: string(12)", "key id: string(20)")).unwrap();
    assert_eq!(run(&cli, &["schema", "plan", wide.to_str().unwrap(), "--against", deployed.to_str().unwrap()]).0, 3);
    std::fs::remove_dir_all(d).unwrap();
}

// The environment is the process's: the tests that set it take turns.
static ENV: Mutex<()> = Mutex::new(());

#[test]
fn dev_deploy_is_off_by_default_and_refuses_incompatible() {
    let Some(cli) = cli() else { return };
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("OLIVIADB_CLI", &cli);
    let d = dir("dev");
    let target = d.join("schema.olv");
    std::env::remove_var(DEV_DEPLOY_ENV);
    assert!(matches!(bank(1).deploy_dev(&target), Err(SchemaError::DeployRefused(m)) if m.contains("dev auto-deploy is off")));
    assert!(!target.exists());
    std::env::set_var(DEV_DEPLOY_ENV, "1");
    assert!(bank(1).deploy_dev(&target).unwrap());
    assert!(!bank(1).deploy_dev(&target).unwrap());
    assert!(bank(2).deploy_dev(&target).unwrap());
    let before = std::fs::read_to_string(&target).unwrap();
    assert!(before.contains("version 2"));
    // A key part that changes type is breaking: a Customer whose key is string(20).
    #[derive(oliviadb::Node)]
    #[olv(aggregate, name = "Customer")]
    struct Wide {
        #[olv(key, ty = "string(20)")]
        id: String,
    }
    let broken = Schema::new("bank", 3).node::<Wide>();
    let r = broken.deploy_dev(&target);
    std::env::remove_var(DEV_DEPLOY_ENV);
    assert!(matches!(r, Err(SchemaError::DeployRefused(_))), "{r:?}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), before);
    std::fs::remove_dir_all(d).unwrap();
}

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(server: &Path, d: &Path, schema: &str) -> (Server, u16, PathBuf) {
    std::fs::write(d.join("schema.olv"), schema).unwrap();
    let hash = String::from_utf8(Command::new(server).args(["--hash-key", "k"]).output().unwrap().stdout).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let cfg = format!(
        r#"{{"listen":"127.0.0.1:{port}","dir":"{0}/data","schema":"{0}/schema.olv","api_keys":[{{"sha256":"{1}","tenant":"acme","principal":"bank-app","profiles":["read","memory","admin"]}}]}}"#,
        d.display(),
        hash.trim()
    );
    std::fs::write(d.join("c.json"), cfg).unwrap();
    let log = d.join(format!("server-{port}.log"));
    let f = std::fs::File::create(&log).unwrap();
    let child = Command::new(server)
        .arg("--config")
        .arg(d.join("c.json"))
        .current_dir(d)
        .stdout(f.try_clone().unwrap())
        .stderr(f)
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    (Server(child), port, log)
}

fn ready(s: &mut Server, port: u16) -> bool {
    use std::io::{Read, Write};
    for _ in 0..300 {
        if s.0.try_wait().unwrap().is_some() {
            return false;
        }
        if let Ok(mut c) = std::net::TcpStream::connect(("127.0.0.1", port)) {
            c.write_all(b"GET /readyz HTTP/1.0\r\n\r\n").unwrap();
            let mut r = String::new();
            let _ = c.read_to_string(&mut r);
            if r.starts_with("HTTP/1.0 200") || r.starts_with("HTTP/1.1 200") {
                return true;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

#[test]
fn a_server_deploys_the_emitted_schema_and_refuses_an_incompatible_one() {
    let Some(_) = cli() else { return };
    let Some(server) = std::env::var_os("OLIVIADB_SERVER_BIN").map(PathBuf::from) else {
        assert!(std::env::var("OLIVIADB_REQUIRE_CLI").as_deref() != Ok("1"), "OLIVIADB_SERVER_BIN is required");
        return;
    };
    let d = dir("srv");
    let (mut a, port, _) = start(&server, &d, &bank(1).olv().unwrap());
    assert!(ready(&mut a, port), "the server did not start with the emitted schema");
    drop(a);
    // The same data directory with a key part widened: the server does not start.
    let (mut b, _, log) = start(&server, &d, &bank(2).olv().unwrap().replace("key id: string(12)", "key id: string(20)"));
    let status = b.0.wait().unwrap();
    assert!(!status.success());
    let text = std::fs::read_to_string(log).unwrap();
    assert!(text.contains("cannot replace the deployed schema"), "{text}");
    let (mut c, port, _) = start(&server, &d, &bank(2).olv().unwrap());
    assert!(ready(&mut c, port), "the server did not start with the compatible schema");
    drop(c);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn the_command_line_emits_and_plans() {
    let Some(cli_path) = cli() else { return };
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("OLIVIADB_CLI", &cli_path);
    let d = dir("cli");
    let (out, deployed) = (d.join("out.olv"), d.join("deployed.olv"));
    bank(1).write(&deployed).unwrap();
    let args: Vec<String> = ["emit", "--out", out.to_str().unwrap(), "--plan", deployed.to_str().unwrap()].map(String::from).to_vec();
    assert_eq!(oliviadb::schema::cli::run(&bank(2), &args), 0);
    assert!(std::fs::read_to_string(&out).unwrap().contains("version 2"));
    // A deployed key part of another type: the plan refuses (exit code 3).
    std::fs::write(&deployed, bank(1).olv().unwrap().replace("key id: string(12)", "key id: string(20)")).unwrap();
    assert_eq!(oliviadb::schema::cli::run(&bank(2), &args), 3);
    assert_eq!(oliviadb::schema::cli::run(&bank(1), &["--help".into()]), 0);
    assert_eq!(oliviadb::schema::cli::run(&bank(1), &["-h".into()]), 0);
    assert_eq!(oliviadb::schema::cli::run(&bank(1), &["--bogus".into()]), 2);
    std::fs::remove_dir_all(d).unwrap();
}

#[derive(oliviadb::Node)]
#[olv(aggregate)]
struct Person {
    #[olv(key, ty = "string(4)")]
    id: String,
    #[olv(field = 1, ty = "string(20)", optional, pii)]
    nick: String,
    // Option<T>: optional, and T gives the type when `ty` is left out.
    #[olv(field = 2)]
    age: Option<i64>,
    #[olv(field = 3, ty = "text")]
    note: Option<String>,
    #[olv(field = 4, ty = "text")]
    name: String,
}

// The keyword follows the type, before `pii` (docs/schema-language.md "Optional fields"; the layout
// is the one `oliviadb schema fmt` writes).
#[test]
fn optional_fields_are_emitted_with_the_keyword() {
    let text = Schema::new("p", 1).node::<Person>().olv().unwrap();
    for line in ["1 nick: string(20) optional pii", "2 age: int64 optional", "3 note: text optional", "4 name: text\n"] {
        assert!(text.contains(&format!("  {line}")), "{line} missing in\n{text}");
    }
}

/// schema.md 4.22: `name: type`, `renamed from`, `removed`.
#[test]
fn numbers_may_be_left_to_the_lock_file() {
    #[derive(oliviadb::Node)]
    #[olv(aggregate, removed = "memo")]
    #[allow(dead_code)]
    struct A {
        #[olv(key, ty = "string(4)")]
        id: String,
        #[olv(field, ty = "string(8)", renamed_from = "name")]
        full: String,
        #[olv(field, optional)]
        born: i64,
    }
    assert_eq!(
        oliviadb::schema::Schema::new("s", 1).node::<A>().olv().unwrap(),
        "schema s version 1\n\naggregate A {\n  key id: string(4)\n  removed memo\n  full: string(8) renamed from name\n  born: int64 optional\n}\n"
    );
}

#[test]
fn emits_conformance_fixture_refuses_duplicate_numbers_and_supports_help() {
    #[derive(oliviadb::Node)]
    #[olv(aggregate, name = "Customer", history = "7y", subject = "id")]
    struct ConfCustomer {
        #[olv(key, ty = "string(12)")]
        id: String,
        #[olv(field = 1, ty = "string(80)", pii = "name", label = "Full name")]
        name: String,
        #[olv(field = 2)]
        active: bool,
        #[olv(field = 3, ty = "string(120)", optional)]
        email: String,
        #[olv(field = 4, ty = "enum { active = \"A\", closed = \"C\" }")]
        status: String,
        #[olv(field = 5, name = "Größe")]
        groesse: i32,
    }

    #[derive(oliviadb::Node)]
    #[olv(child, parent = ConfCustomer, name = "Account", unique)]
    struct ConfAccount {
        #[olv(key, ty = "string(20)")]
        number: String,
        #[olv(field = 1, ty = "decimal(18,2)")]
        balance: String,
        #[olv(field = 2, ty = "date")]
        opened: String,
        #[olv(field = 3, ty = "timestamp")]
        updated: String,
    }

    let s = Schema::new("conformance", 1)
        .node::<ConfCustomer>()
        .node::<ConfAccount>()
        .index(Index::new::<ConfCustomer>("customer_by_email", &["email"]).unique())
        .index(Index::new::<ConfAccount>("account_by_opened", &["opened desc"]).asynchronous())
        .profile(Profile::new("app").service("app").line("get Customer/{id}/**").line("list Customer limit 50"));
    let got = s.olv().unwrap();
    assert_eq!(got, include_str!("fixtures/conformance.olv"));

    // Duplicate field numbers refused before invoking oliviadb.
    #[derive(oliviadb::Node)]
    #[olv(aggregate)]
    struct Dup {
        #[olv(key, ty = "string(4)")]
        id: String,
        #[olv(field = 1, ty = "string(3)")]
        a: String,
        #[olv(field = 1)]
        b: i32,
    }
    let dup = Schema::new("dup", 1).node::<Dup>();
    let err = dup.olv().unwrap_err();
    assert!(err.to_string().contains("field number 1 used twice"), "{err}");
    assert_eq!(oliviadb::schema::cli::run(&dup, &["emit".into()]), 3);
    assert_eq!(oliviadb::schema::cli::run(&s, &["--help".into()]), 0);
    assert_eq!(oliviadb::schema::cli::run(&s, &["-h".into()]), 0);
    assert_eq!(oliviadb::schema::cli::run(&s, &["--bogus".into()]), 2);

    if let Some(cli_path) = cli() {
        let d = dir("conf");
        let file = d.join("conformance.olv");
        s.write(&file).unwrap();
        let (code, out) = run(&cli_path, &["schema", "check", file.to_str().unwrap()]);
        assert_eq!(code, 0, "{out}");
        assert_eq!(run(&cli_path, &["schema", "fmt", file.to_str().unwrap()]).1, got);
        std::fs::remove_dir_all(d).unwrap();
    }
}

#[test]
fn a_keyed_child_that_says_neither_unique_nor_duplicate_is_named() {
    #[derive(oliviadb::Node)]
    #[olv(aggregate)]
    #[allow(dead_code)]
    struct Shop {
        #[olv(key, ty = "string(8)")]
        id: String,
    }
    #[derive(oliviadb::Node)]
    #[olv(child, parent = Shop)]
    #[allow(dead_code)]
    struct Neither {
        #[olv(key, ty = "string(8)")]
        number: String,
    }
    #[derive(oliviadb::Node)]
    #[olv(child, parent = Shop, unique)]
    #[allow(dead_code)]
    struct One {
        #[olv(key, ty = "string(8)")]
        number: String,
    }
    #[derive(oliviadb::Node)]
    #[olv(child, parent = Shop, duplicate)]
    #[allow(dead_code)]
    struct Many {
        #[olv(key, ty = "string(8)")]
        number: String,
    }
    let schema = oliviadb::schema::Schema::new("twins", 1).node::<Shop>().node::<Neither>().node::<One>().node::<Many>();
    assert!(schema.olv().unwrap().contains("child Neither [number: string(8)] duplicate {"));
    assert_eq!(schema.warnings(), ["Shop/Neither: says neither unique nor duplicate; 0.7 emits duplicate, 0.8 will emit unique; write the one you mean"]);
}
