// SPDX-License-Identifier: Apache-2.0
//! `OliviaDbServer` tries other ports when a chosen one is taken before the server binds it. The
//! server here is a script that always says so.
#![cfg(all(unix, feature = "testing"))]

use oliviadb::testing::OliviaDbServer;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

fn script(name: &str) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("oliviadb-ports-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (binary, runs) = (dir.join("server"), dir.join("runs"));
    let _ = std::fs::remove_file(&runs);
    std::fs::write(&binary, format!("#!/bin/sh\necho run >> '{}'\necho 'fatal: Address already in use'\nexit 1\n", runs.display())).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    (binary, runs)
}

fn started(runs: &PathBuf) -> usize {
    std::fs::read_to_string(runs).unwrap().lines().count()
}

#[test]
fn chosen_ports_are_tried_three_times() {
    let (binary, runs) = script("default");
    let e = OliviaDbServer::new(&binary).start().err().unwrap();
    assert!(e.to_string().contains("Address already in use"), "{e}");
    assert_eq!(started(&runs), 3);
}

#[test]
fn a_range_of_two_ports_fails_at_once() {
    let (binary, runs) = script("two");
    let e = OliviaDbServer::new(&binary).port_range(29996, 29997).start().err().unwrap();
    assert!(e.to_string().contains("the range 29996-29997 you gave is in use"), "{e}");
    assert_eq!(started(&runs), 1);
}
