// SPDX-License-Identifier: Apache-2.0
//! The fuzz targets' seed inputs (fuzz/seeds/<target>/) and every input that once crashed one
//! (fuzz/regressions/<target>/), replayed through the same entry points on the stable
//! toolchain. `write_seeds` (ignored; run it by name) writes the seeds: a DESCRIBE and a ROWS
//! body as spec native-protocol.md sections 5 and 6 lay them out, and an event stream.

use std::path::{Path, PathBuf};

/// A fuzz target: its name and the entry point it calls.
type Target = (&'static str, fn(&[u8]));

const TARGETS: [Target; 2] = [("frames", oliviadb::native::fuzz_frames), ("sse", oliviadb::sse::fuzz_events)];

fn fuzz_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../fuzz")
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let mut v: Vec<PathBuf> = rd.map(|e| e.unwrap().path()).filter(|p| p.is_file()).collect();
    v.sort();
    v
}

#[test]
fn every_seed_and_regression_input_runs_through_its_target() {
    for (name, f) in TARGETS {
        let seeds = files(&fuzz_dir().join("seeds").join(name));
        assert!(!seeds.is_empty(), "no seeds for {name}: cargo test --test fuzz_inputs -- --ignored write_seeds");
        for p in seeds.iter().chain(files(&fuzz_dir().join("regressions").join(name)).iter()) {
            f(&std::fs::read(p).unwrap());
        }
    }
}

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn s(out: &mut Vec<u8>, x: &str) {
    varint(out, x.len() as u64);
    out.extend_from_slice(x.as_bytes());
}

/// A field: number, name, type, tail, offset, length, scale, shown.
fn field(out: &mut Vec<u8>, number: u64, name: &str, ty: &str, offset: u64, length: u64, scale: u8) {
    varint(out, number);
    s(out, name);
    s(out, ty);
    out.push(0);
    varint(out, offset);
    varint(out, length);
    out.push(scale);
    out.push(1);
}

fn chunk(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut v = vec![kind];
    v.extend_from_slice(&(body.len() as u16).to_be_bytes());
    v.extend_from_slice(body);
    v
}

#[test]
#[ignore = "writes fuzz/seeds; run by name when the protocol changes"]
fn write_seeds() {
    // DESCRIBE: descriptor 1, layout hash, aggregate and type Acct, code 1, bucket 0, no
    // ordinal, key (id string(6) ascending binary), 24 fixed bytes, three fields, no cases,
    // no defaults, one child list.
    let mut d = vec![];
    varint(&mut d, 1);
    d.extend_from_slice(&[0x5a; 32]);
    s(&mut d, "Acct");
    s(&mut d, "Acct");
    d.extend_from_slice(&1u16.to_be_bytes());
    d.push(0);
    d.push(0);
    varint(&mut d, 1);
    s(&mut d, "id");
    s(&mut d, "string(6)");
    d.push(0);
    s(&mut d, "binary");
    varint(&mut d, 24);
    varint(&mut d, 3);
    field(&mut d, 1, "name", "string(10)", 0, 10, 0);
    field(&mut d, 2, "balance", "decimal(18,2)", 10, 8, 2);
    field(&mut d, 3, "opened", "date", 18, 4, 0);
    varint(&mut d, 0);
    varint(&mut d, 0);
    varint(&mut d, 1);
    d.extend_from_slice(&7u16.to_be_bytes());
    s(&mut d, "Entry");
    // ROWS: flags (version, base), version 9, base "Acct", one node of descriptor 1.
    let mut r = vec![1 | 4];
    r.extend_from_slice(&9u64.to_be_bytes());
    s(&mut r, "Acct");
    varint(&mut r, 1);
    varint(&mut r, 0);
    // The key: the string part escaped and ended by 0x00 0x01 (spec section 6.2).
    let mut key = b"A00001".to_vec();
    key.extend_from_slice(&[0, 1]);
    varint(&mut r, key.len() as u64);
    r.extend_from_slice(&key);
    // The value: the fixed string `name` trimmed (its length as a varint, then "Ann": spec
    // section 6.3), then the rest of the 24-byte fixed area from offset 10.
    let mut data = vec![3];
    data.extend_from_slice(b"Ann");
    data.extend_from_slice(&12345i64.to_be_bytes());
    data.extend_from_slice(&19_000i32.to_be_bytes());
    data.extend_from_slice(&[0, 0]);
    varint(&mut r, data.len() as u64);
    r.extend_from_slice(&data);
    r.push(0);
    let frames = [chunk(0, &d), chunk(1, &r)].concat();
    let sse = b"\x10id: 1\nevent: change\ndata: {\"seq\":1,\"path\":\"Acct/A00001\"}\n\n: keep-alive\r\nid: 2\r\ndata: {\"seq\"\r\ndata: :2}\r\n\r\n".to_vec();
    for (t, n, b) in [("frames", "describe-rows", frames), ("sse", "events", sse)] {
        let dir = fuzz_dir().join("seeds").join(t);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(n), b).unwrap();
    }
}
