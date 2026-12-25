// SPDX-License-Identifier: Apache-2.0
//! GSAM data sets loaded, named and read through the crate. Needs the library:
//! OLIVIADB_DLI_LIB (as `tests/basic.rs`).

use oliviadb_dli::{Library, Runtime, Status};

const DBD: &str = "         DBD   NAME=GS,ACCESS=(GSAM,BSAM)\n         DATASET DD1=GIN,DD2=GOUT,RECFM=F,RECORD=20\n";
const PSB: &str =
    "         PCB   TYPE=GSAM,DBDNAME=GS,PROCOPT=GS\n         PCB   TYPE=GSAM,DBDNAME=GS,PROCOPT=LS\n         PSBGEN LANG=COBOL,PSBNAME=COPY,CMPAT=YES\n";

fn library() -> Option<Library> {
    if std::env::var_os("OLIVIADB_DLI_LIB").is_none_or(|v| v.is_empty()) {
        assert!(std::env::var("OLIVIADB_REQUIRE_DLI").as_deref() != Ok("1"), "OLIVIADB_REQUIRE_DLI=1 but OLIVIADB_DLI_LIB is not set");
        eprintln!("SKIPPED: OLIVIADB_DLI_LIB is not set (the DL/I library); these tests did not run");
        return None;
    }
    Some(Library::load().expect("load OLIVIADB_DLI_LIB"))
}

#[test]
fn a_program_copies_the_named_data_sets() {
    let Some(lib) = library() else { return };
    let dir = std::env::temp_dir().join(format!("oliviadb-dli-rs-datasets-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let sys = lib.open(&dir, true).unwrap();
    sys.define(DBD).unwrap();
    sys.define(PSB).unwrap();
    sys.set_dd_dataset("GIN", Some("PROD.IN")).unwrap();
    sys.set_dd_dataset("GOUT", Some("PROD.OUT")).unwrap();
    let input: Vec<Vec<u8>> = (1..=3).map(|i| format!("{:<20}", format!("REC{i:02}")).into_bytes()).collect();
    sys.write_dataset("PROD.IN", &input).unwrap();
    let mut p = sys.schedule("COPY", Runtime::AsciiBigEndian).unwrap();
    let mut io = vec![0u8; 20];
    while p.call(1, "GN", &mut io, &[]).unwrap() == Status::BLANK {
        assert_eq!(p.call(2, "ISRT", &mut io, &[]).unwrap(), Status::BLANK);
    }
    p.terminate().unwrap();
    assert_eq!(sys.read_dataset("PROD.OUT").unwrap(), input);
    assert!(sys.read_dataset("PROD.NONE").unwrap().is_empty());
    drop(sys);
    let _ = std::fs::remove_dir_all(&dir);
}
