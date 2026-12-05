// SPDX-License-Identifier: Apache-2.0
//! HDAM databases and their randomizing module (C ABI 15, `oliviadb_register_olvhash1`). IMS
//! places the roots of an HDAM database with the module its DBD names in RMNAME= (IMS
//! Database Administration, "Determining which randomizing module to use (HDAM and PHDAM
//! only)"); the library includes no vendor module, so a database whose module is not
//! registered is refused, naming it, and `System::register_olvhash1` is the explicit choice
//! of OliviaDB's own module.
//!
//! Needs the library at C ABI 15 or later: OLIVIADB_DLI_LIB names it. Without it the tests
//! say so and pass, unless OLIVIADB_REQUIRE_DLI=1.

use oliviadb_dli::{Library, Runtime, Ssa, Status, System};

const DBD: &str = "         DBD   NAME=HDB,ACCESS=(HDAM,VSAM),RMNAME=(DFSHDC40,2,5)
         SEGM  NAME=ROOT,PARENT=0,BYTES=12
         FIELD NAME=(RK,SEQ,U),BYTES=4,START=1,TYPE=C
";
const PSB: &str = "         PCB   TYPE=DB,DBDNAME=HDB,PROCOPT=A,KEYLEN=4
         SENSEG NAME=ROOT,PARENT=0
         PSBGEN LANG=COBOL,PSBNAME=HPSB
";

fn library() -> Option<Library> {
    if std::env::var_os("OLIVIADB_DLI_LIB").is_none_or(|v| v.is_empty()) {
        assert!(std::env::var("OLIVIADB_REQUIRE_DLI").as_deref() != Ok("1"), "OLIVIADB_REQUIRE_DLI=1 but OLIVIADB_DLI_LIB is not set");
        eprintln!("SKIPPED: OLIVIADB_DLI_LIB is not set (the DL/I library); these tests did not run");
        return None;
    }
    let lib = Library::load().expect("load OLIVIADB_DLI_LIB");
    if lib.abi_version() < 15 {
        eprintln!("SKIPPED: the library has C ABI {}; OLVHASH1 needs 15", lib.abi_version());
        return None;
    }
    Some(lib)
}

fn system(lib: &Library, tag: &str) -> (System, std::path::PathBuf) {
    let d = std::env::temp_dir().join(format!("oliviadb-dli-rs-rm-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let sys = lib.open(&d, true).unwrap();
    sys.define(DBD).unwrap();
    sys.define(PSB).unwrap();
    (sys, d)
}

/// ISRT of a root: its status, or the error that kept the program from running it.
fn insert(sys: &System, key: &[u8]) -> Result<Status, String> {
    let mut p = sys.schedule("HPSB", Runtime::AsciiBigEndian).map_err(|e| e.to_string())?;
    let mut io = [key, b"DATADATA"].concat();
    let st = p.call(1, "ISRT", &mut io, &[&Ssa::new("ROOT").build().unwrap()]).map_err(|e| e.to_string());
    p.abort();
    st
}

#[test]
fn an_unregistered_module_is_refused() {
    let Some(lib) = library() else { return };
    let (sys, d) = system(&lib, "refused");
    match insert(&sys, b"K001") {
        // The call fails with AO (docs/integration.md, "When the module is not registered").
        Ok(st) => assert_eq!(st, "AO", "the root is not placed with another module"),
        Err(e) => assert!(e.contains("DFSHDC40"), "{e}"),
    }
    drop(sys);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn olvhash1_under_star_serves_every_module() {
    let Some(lib) = library() else { return };
    let (sys, d) = system(&lib, "star");
    sys.register_olvhash1("*").unwrap();
    let mut p = sys.schedule("HPSB", Runtime::AsciiBigEndian).unwrap();
    let mut io = b"K001DATADATA".to_vec();
    assert!(p.call(1, "ISRT", &mut io, &[&Ssa::new("ROOT").build().unwrap()]).unwrap().is_blank());
    let mut io = vec![0u8; 12];
    let q = Ssa::new("ROOT").qual("RK", "=", b"K001").build().unwrap();
    assert!(p.call(1, "GU", &mut io, &[&q]).unwrap().is_blank());
    assert_eq!(io, b"K001DATADATA");
    p.terminate().unwrap();
    // By the module's own name.
    drop(sys);
    let (sys, d2) = system(&lib, "name");
    sys.register_olvhash1("DFSHDC40").unwrap();
    assert_eq!(insert(&sys, b"K002"), Ok(Status::BLANK));
    drop(sys);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&d2);
}
