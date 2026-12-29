// SPDX-License-Identifier: Apache-2.0
//! The scenario of the core's C ABI test `tests/c/basic.c` through this crate, with the
//! same statuses and bytes: load a HIDAM database, LC for a root out of sequence (Messages
//! and Codes, Volume 4, "LC"), GU with a qualified SSA and its key feedback, GNP, a packed
//! field compared byte by byte (System Utilities, "FIELD statement", TYPE=), GN, GE and AC.
//!
//! Needs the library: OLIVIADB_DLI_LIB names it (check.sh builds it from the core). Without
//! it the tests say so and pass, unless OLIVIADB_REQUIRE_DLI=1.

use oliviadb_dli::{Error, Library, Runtime, Ssa, Status};

const DBD: &str = include_str!("../../tests/fixtures/dli/bankdb.dbd");
const PSBL: &str = include_str!("../../tests/fixtures/dli/loadpsb.psb");
const PSBA: &str = include_str!("../../tests/fixtures/dli/readpsb.psb");

fn library() -> Option<Library> {
    if std::env::var_os("OLIVIADB_DLI_LIB").is_none_or(|v| v.is_empty()) {
        assert!(std::env::var("OLIVIADB_REQUIRE_DLI").as_deref() != Ok("1"), "OLIVIADB_REQUIRE_DLI=1 but OLIVIADB_DLI_LIB is not set");
        eprintln!("SKIPPED: OLIVIADB_DLI_LIB is not set (the DL/I library); these tests did not run");
        return None;
    }
    Some(Library::load().expect("load OLIVIADB_DLI_LIB"))
}

fn tmp(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("oliviadb-dli-rs-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn basic_scenario() {
    let Some(lib) = library() else { return };
    assert!(lib.abi_version() >= 13);
    let dir = tmp("basic");
    let sys = lib.open(&dir, true).unwrap();
    scenario(&sys);
    drop(sys);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The scenario of basic.c on `sys` (a store of its own, or a DL/I server's).
fn scenario(sys: &oliviadb_dli::System) {
    sys.define(DBD).unwrap();
    sys.define(PSBL).unwrap();
    sys.define(PSBA).unwrap();

    // Load.
    let mut p = sys.schedule("LOADPSB", Runtime::AsciiBigEndian).unwrap();
    assert_eq!(p.pcb_count(), 2);
    assert_eq!(p.pcb(1).unwrap().dbd_name(), b"BANKDB  ", "PCB DBD name at program start");
    let cust = Ssa::new("CUST").build().unwrap();
    let acct = Ssa::new("ACCT").build().unwrap();
    let custs: [&[u8; 20]; 3] = [b"C00001ALPHA     XXXX", b"C00002BRAVO     XXXX", b"C00003CHARLIE   XXXX"];
    for c in custs {
        let mut io = c.to_vec();
        assert_eq!(p.call(1, "ISRT", &mut io, &[&cust]).unwrap(), Status::BLANK, "load customer");
        for a in 0..2u8 {
            let mut seg = vec![b'A', b'0', b'0', b'1' + a, 0x00, 0x01, 0x23, 0x4C, b' ', b' ', b' ', b' '];
            assert!(p.call(1, "ISRT", &mut seg, &[&acct]).unwrap().is_blank(), "load account");
        }
    }
    // Out of sequence in load mode.
    let mut io = custs[1].to_vec();
    assert_eq!(p.call(1, "ISRT", &mut io, &[&cust]).unwrap(), "LC");
    p.terminate().unwrap();

    let mut p = sys.schedule("READPSB", Runtime::AsciiBigEndian).unwrap();
    let mut io = vec![b' '; 64];
    let q = Ssa::new("CUST").qual("CUSTNO", "=", b"C00002").build().unwrap();
    assert_eq!(q, b"CUST    (CUSTNO   =C00002)");
    assert!(p.call(1, "GU", &mut io, &[&q]).unwrap().is_blank());
    assert_eq!(&io[..11], b"C00002BRAVO");
    let pcb = p.pcb(1).unwrap();
    assert_eq!(&pcb.key_feedback()[..6], b"C00002", "key feedback");
    assert_eq!(pcb.level(), b"01");
    assert_eq!(pcb.segment_name(), b"CUST    ");

    assert!(p.call(1, "GNP", &mut io, &[]).unwrap().is_blank());
    assert_eq!(&io[..4], b"A001");
    let pcb = p.pcb(1).unwrap();
    assert_eq!(pcb.key_feedback(), b"C00002A001");
    assert_eq!(pcb.key_feedback_len(), 10);
    assert_eq!(pcb.bytes()[31], 10, "key feedback length, a big-endian fullword");

    // A packed field is compared byte by byte: +1234 with sign F does not equal the stored
    // +1234 with sign C; with sign C it does.
    let qp = Ssa::new("CUST").qual("CUSTNO", "=", b"C00003").build().unwrap();
    let qf = Ssa::new("ACCT").qual("BAL", "=", &[0x00, 0x01, 0x23, 0x4F]).build().unwrap();
    assert_eq!(p.call(1, "GU", &mut io, &[&qp, &qf]).unwrap(), "GE");
    let qc = Ssa::new("ACCT").qual("BAL", "=", &[0x00, 0x01, 0x23, 0x4C]).build().unwrap();
    assert!(p.call(1, "GU", &mut io, &[&qp, &qc]).unwrap().is_blank());
    assert_eq!(p.pcb(1).unwrap().key_feedback(), b"C00003A001");

    assert!(p.call(1, "GN", &mut io, &[]).unwrap().is_blank());
    assert_eq!(&io[..4], b"A002");

    // Status codes.
    let nf = Ssa::new("CUST").qual("CUSTNO", "=", b"C00009").build().unwrap();
    assert_eq!(p.call(1, "GU", &mut io, &[&nf]).unwrap(), "GE");
    let bad = Ssa::new("NOSUCH").build().unwrap();
    let st = p.call(1, "GU", &mut io, &[&bad]).unwrap();
    assert_eq!(st, "AC");
    assert_eq!(p.pcb(1).unwrap().status(), *b"AC", "status in the PCB");
    p.abort();
}

/// Client mode (C ABI 14): the same scenario through a DL/I server (the test server's
/// `dli` section serves this repository's tests/fixtures/dli library to principal
/// sdk-agent: tools/test-server.sh exports OLIVIADB_DLI_TEST_SERVER). The definitions are
/// the server's (the same source hashes); a different source is refused.
#[test]
fn basic_scenario_through_a_server() {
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
    assert!(sys.is_remote());
    scenario(&sys);
    let other = DBD.replace("BYTES=20", "BYTES=24");
    assert!(matches!(sys.define(&other), Err(Error::Library(m)) if m.contains("BANKDB")));
    // A local engine function is refused in client mode.
    assert!(matches!(sys.map_database("BANKDB", "/tmp/x"), Err(Error::Library(m)) if m.contains("client mode")));
}

#[test]
fn updates_commit_at_terminate_and_not_at_abort() {
    let Some(lib) = library() else { return };
    let dir = tmp("commit");
    let sys = lib.open(&dir, true).unwrap();
    sys.define(DBD).unwrap();
    sys.define(PSBA).unwrap();
    let cust = Ssa::new("CUST").build().unwrap();
    let mut p = sys.schedule("READPSB", Runtime::AsciiBigEndian).unwrap();
    let mut io = b"C00001ALPHA     XXXX".to_vec();
    assert!(p.call(1, "ISRT", &mut io, &[&cust]).unwrap().is_blank());
    p.terminate().unwrap();
    let mut p = sys.schedule("READPSB", Runtime::AsciiBigEndian).unwrap();
    let mut io = b"C00002BRAVO     XXXX".to_vec();
    assert!(p.call(1, "ISRT", &mut io, &[&cust]).unwrap().is_blank());
    p.abort();
    let mut p = sys.schedule("READPSB", Runtime::AsciiBigEndian).unwrap();
    let mut io = vec![0u8; 20];
    assert!(p.call(1, "GN", &mut io, &[&cust]).unwrap().is_blank());
    assert_eq!(&io, b"C00001ALPHA     XXXX");
    // Only the committed root: an unqualified GN reaches the end of the database, GB
    // (Messages and Codes, Volume 4, IMS 15.5, "GB", page 156).
    assert_eq!(p.call(1, "GN", &mut io, &[]).unwrap(), "GB");
    p.terminate().unwrap();
    drop(sys);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn errors_are_reported() {
    let Some(lib) = library() else { return };
    let dir = tmp("errors");
    let sys = lib.open(&dir, true).unwrap();
    assert!(matches!(sys.define("         NOT A STATEMENT\n"), Err(Error::Library(_))));
    assert!(matches!(sys.schedule("NOSUCH", Runtime::AsciiBigEndian), Err(Error::Library(_))));
    sys.define(DBD).unwrap();
    sys.define(PSBA).unwrap();
    let mut p = sys.schedule("READPSB", Runtime::AsciiBigEndian).unwrap();
    let mut io = vec![0u8; 20];
    assert!(matches!(p.call(5, "GU", &mut io, &[]), Err(Error::Argument(_))));
    assert!(matches!(p.call(1, "TOOLONG", &mut io, &[]), Err(Error::Argument(_))));
    p.abort();
    let e = sys.schedule("READPSB", Runtime::Ebcdic).unwrap().call(1, "GU", &mut io, &[]);
    assert!(matches!(e, Err(Error::Argument(_))), "names of an EBCDIC program are not ASCII");
    drop(sys);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(matches!(Library::load_from("/nonexistent/liboliviadb_dli.so"), Err(Error::Load(_))));
}

/// One system shared by threads (`oliviadb_dli.h`, "Online use": one system serves several
/// scheduled programs from several host threads; a program is used by one thread at a time):
/// each thread schedules programs of its own on the shared system and inserts roots of its
/// own; a call that needs a lock another program holds returns -3 ([`Error::LockWait`]:
/// nothing done) and is made again. Afterwards every root is there, once, with its bytes.
#[test]
fn one_system_serves_programs_on_many_threads() {
    fn shared<T: Send + Sync>() {}
    fn sendable<T: Send>() {}
    shared::<oliviadb_dli::System>();
    sendable::<oliviadb_dli::Program<'static>>();
    let Some(lib) = library() else { return };
    let dir = tmp("threads");
    let sys = lib.open(&dir, true).unwrap();
    sys.define(DBD).unwrap();
    sys.define(PSBA).unwrap();
    const THREADS: usize = 6;
    const ROOTS: usize = 10;
    let cust = Ssa::new("CUST").build().unwrap();
    std::thread::scope(|s| {
        for t in 0..THREADS {
            let (sys, cust) = (&sys, &cust);
            s.spawn(move || {
                for r in 0..ROOTS {
                    let mut p = sys.schedule("READPSB", Runtime::AsciiBigEndian).unwrap();
                    let mut io = format!("C{t}{r:04}T{t}R{r:<7}XXXX").into_bytes();
                    let st = loop {
                        match p.call(1, "ISRT", &mut io, &[cust]) {
                            Err(Error::LockWait) => std::thread::yield_now(),
                            r => break r.unwrap(),
                        }
                    };
                    assert!(st.is_blank(), "{st:?}");
                    p.terminate().unwrap();
                }
            });
        }
    });
    let mut p = sys.schedule("READPSB", Runtime::AsciiBigEndian).unwrap();
    let mut io = vec![0u8; 20];
    let mut seen = vec![];
    loop {
        let st = p.call(1, "GN", &mut io, &[&cust]).unwrap();
        if st == "GB" {
            break;
        }
        assert!(st.is_blank(), "{st:?}");
        seen.push(String::from_utf8(io.clone()).unwrap());
    }
    p.terminate().unwrap();
    let mut want: Vec<String> = (0..THREADS).flat_map(|t| (0..ROOTS).map(move |r| format!("C{t}{r:04}T{t}R{r:<7}XXXX"))).collect();
    want.sort();
    assert_eq!(seen, want, "the roots in key order, each once");
    drop(sys);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store that holds files and lost `CURRENT` is refused as damaged (OliviaDB/oliviadb#1053).
#[test]
fn a_store_without_current_is_store_damaged() {
    let Some(lib) = library() else { return };
    let dir = tmp("damaged");
    let sys = lib.open(&dir, true).unwrap();
    sys.define(DBD).unwrap();
    sys.define(PSBL).unwrap();
    sys.schedule("LOADPSB", Runtime::AsciiBigEndian).unwrap().terminate().unwrap();
    drop(sys);
    std::fs::remove_file(dir.join("CURRENT")).unwrap();
    let e = lib.open(&dir, true).unwrap_err();
    assert!(e.is_store_damaged() && e.to_string().contains("CURRENT"), "{e}");
    assert!(e.damaged_path().is_some(), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}
