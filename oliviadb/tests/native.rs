// SPDX-License-Identifier: Apache-2.0
//! The native protocol client against a server (tools/test-server.sh: OLIVIADB_NATIVE_ADDR,
//! OLIVIADB_API_KEY, and the HTTP server for the comparison). The answers are compared with the
//! same reads over HTTP: the rows, given as JSON by `Rows::to_json`, are the HTTP answer;
//! the typed accessors read the values the fixture wrote. Skipped without
//! OLIVIADB_NATIVE_ADDR (a failure under OLIVIADB_REQUIRE_SERVER=1).

use oliviadb::native::{Native, TlsOptions};
use oliviadb::{AggPath, Client};
use serde_json::json;

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

fn clients() -> Option<(Native, Client)> {
    let Some(addr) = env("OLIVIADB_NATIVE_ADDR") else {
        assert!(env("OLIVIADB_REQUIRE_SERVER").as_deref() != Some("1"), "OLIVIADB_REQUIRE_SERVER=1 but OLIVIADB_NATIVE_ADDR is not set");
        eprintln!("OLIVIADB_NATIVE_ADDR not set: the native protocol tests are NOT run");
        return None;
    };
    let key = env("OLIVIADB_API_KEY").unwrap();
    let mut b = Client::builder([env("OLIVIADB_SERVER_URL").unwrap()]).api_key(&key);
    if let Some(ca) = env("OLIVIADB_CA_FILE") {
        b = b.ca_file(ca).unwrap();
    }
    Some((connect(&addr, &key, env("OLIVIADB_CA_FILE")).unwrap(), b.build().unwrap()))
}

/// Over TLS when the server serves it (OLIVIADB_NATIVE_TLS=1, test-server.sh), with the CA file.
fn connect(addr: &str, key: &str, ca: Option<String>) -> oliviadb::Result<Native> {
    if env("OLIVIADB_NATIVE_TLS").as_deref() == Some("1") {
        let tls = TlsOptions { ca_file: ca.map(Into::into), server_name: None };
        Native::connect_tls(addr, &tls, "token", key)
    } else {
        Native::connect_tcp(addr, "token", key)
    }
}

#[test]
fn tls_handshake_checks_the_chain_and_the_name() {
    let Some(addr) = env("OLIVIADB_NATIVE_ADDR") else {
        assert!(env("OLIVIADB_REQUIRE_SERVER").as_deref() != Some("1"), "OLIVIADB_REQUIRE_SERVER=1 but OLIVIADB_NATIVE_ADDR is not set");
        return;
    };
    if env("OLIVIADB_NATIVE_TLS").as_deref() != Some("1") {
        assert!(env("OLIVIADB_REQUIRE_SERVER").as_deref() != Some("1"), "OLIVIADB_REQUIRE_SERVER=1 but the native protocol is not TLS");
        eprintln!("the native protocol is not TLS here: the TLS tests are NOT run");
        return;
    }
    let key = env("OLIVIADB_API_KEY").unwrap();
    // The server's certificate, by its CA file: the handshake and the session work.
    let n = connect(&addr, &key, env("OLIVIADB_CA_FILE")).unwrap();
    drop(n);
    // A CA that did not sign the server's certificate: the handshake fails, before any frame.
    let wrong = TlsOptions { ca_file: env("OLIVIADB_WRONG_CA_FILE").map(Into::into), server_name: None };
    let e = Native::connect_tls(&addr, &wrong, "token", &key).expect_err("a wrong CA must fail");
    assert!(matches!(e, oliviadb::Error::Connect(ref m) if m.contains("TLS handshake")), "{e}");
    // The right CA but another name than the certificate's (localhost, 127.0.0.1): refused.
    let other = TlsOptions { ca_file: env("OLIVIADB_CA_FILE").map(Into::into), server_name: Some("other.example".into()) };
    let e = Native::connect_tls(&addr, &other, "token", &key).expect_err("a wrong name must fail");
    assert!(matches!(e, oliviadb::Error::Connect(ref m) if m.contains("TLS handshake")), "{e}");
    // No CA file: the platform's roots do not hold this self-signed certificate.
    let roots = TlsOptions::default();
    assert!(Native::connect_tls(&addr, &roots, "token", &key).is_err(), "platform roots must not accept a self-signed certificate");
}

#[test]
fn a_tree_read_that_each_cuts_carries_its_next() {
    // Core issue 84: the last ROWS frame sets flag bit 5 and carries the cut listings (spec
    // native-protocol.md section 6); a client that did not read it failed with P13.
    let Some((n, c)) = clients() else { return };
    let shelf = AggPath::new("Shelf").key([format!("c{}", std::process::id())]);
    c.agg_insert(&shelf, json!({"label": "Cut shelf", "count": 1}), None).unwrap();
    for i in 1..=3 {
        c.agg_insert(&shelf.clone().child("Log"), json!({"note": format!("note {i}")}), None).unwrap();
    }
    c.agg_insert(&shelf.clone().child("Book").key(["1"]), json!({"title": "Book", "price": "1.00"}), None).unwrap();
    let listing = format!("{}/Log", shelf.as_str());
    let rows = n.get(shelf.as_str(), &[("tree", "true"), ("each", "2")]).unwrap();
    assert_eq!(rows.cuts.keys().collect::<Vec<_>>(), [&listing]);
    let v = rows.to_json(false).unwrap();
    assert_eq!(v["children"]["Log"].as_array().unwrap().len(), 2, "{v}");
    assert_eq!(v["next"], json!({ listing.clone(): rows.cuts[&listing] }));
    // The next continues the listing: the third note.
    let rest = n.get(&listing, &[("limit", "10"), ("after", &rows.cuts[&listing])]).unwrap();
    let notes: Vec<String> = rest.nodes().map(|x| x.unwrap().segment().unwrap().to_string()).collect();
    assert_eq!(notes.len(), 1, "{notes:?}");
    // No cut: the bit is clear and there is no next.
    let whole = n.get(shelf.as_str(), &[("tree", "true"), ("each", "3")]).unwrap();
    assert!(whole.cuts.is_empty() && whole.to_json(false).unwrap().get("next").is_none());
}

#[test]
fn rows_are_the_http_answer_and_fields_read_without_json() {
    let Some((n, c)) = clients() else { return };
    let s = format!("n{}", std::process::id());
    let shelf = AggPath::new("Shelf").key([&s]);
    c.agg_insert(&shelf, json!({"label": "Native  shelf", "count": 3}), None).unwrap();
    for (isbn, price) in [(format!("1{s}"), "12.50"), (format!("2{s}"), "-0.07")] {
        c.agg_insert(&shelf.clone().child("Book").key([&isbn]), json!({"title": format!("Book {isbn}"), "price": price}), None).unwrap();
    }
    c.agg_insert(&shelf.clone().child("Log"), json!({"note": "first note"}), None).unwrap();
    // A tree read: the rows are the HTTP answer.
    let rows = n.get(shelf.as_str(), &[("tree", "true")]).unwrap();
    let native = rows.to_json(false).unwrap();
    // Read the HTTP answer at the same version: other tests write to the server in parallel,
    // and a later read would carry a newer version.
    let at: oliviadb::Version = serde_json::from_value(native["version"].clone()).unwrap();
    assert_eq!(native, c.agg_tree(&shelf, Some(at)).unwrap());
    // Typed accessors, from the frame's bytes.
    let mut prices = vec![];
    for node in rows.nodes() {
        let node = node.unwrap();
        match node.desc().type_name() {
            "Shelf" => {
                let (l, k) = (node.desc().field("label").unwrap(), node.desc().field("count").unwrap());
                assert_eq!((node.str(&l), node.int(&k), node.depth), (Some("Native  shelf"), Some(3), 0));
                assert_eq!(node.segment().unwrap(), s);
            }
            "Book" => prices.push(node.decimal(&node.desc().field("price").unwrap()).unwrap()),
            "Log" => assert_eq!(node.str(&node.desc().field("note").unwrap()), Some("first note")),
            t => panic!("type {t}"),
        }
    }
    assert_eq!(prices, [(1250, 2), (-7, 2)]);
    // A listing page with its next page.
    let p1 = n.get(&format!("{}/Book", shelf.as_str()), &[("limit", "1")]).unwrap();
    assert_eq!(p1.nodes().count(), 1);
    let after = p1.next.clone().unwrap();
    let p2 = n.get(&format!("{}/Book", shelf.as_str()), &[("limit", "1"), ("after", &after)]).unwrap();
    assert_eq!(p2.nodes().next().unwrap().unwrap().segment().unwrap(), format!("2{s}"));
    // Many requests at once from several threads on one connection.
    let hs: Vec<_> = (0..8)
        .map(|_| {
            let (n, p) = (n.clone(), shelf.as_str().to_string());
            std::thread::spawn(move || (0..20).map(|_| n.get(&p, &[]).unwrap().nodes().count()).sum::<usize>())
        })
        .collect();
    assert_eq!(hs.into_iter().map(|h| h.join().unwrap()).sum::<usize>(), 160);
    // An error: the HTTP status.
    assert_eq!(n.get("Shelf/does-not-exist", &[]).err().and_then(|e| e.status()), Some(404));
    // A lookup: the record's root node and the indexed node's path.
    let l = n.lookup("book_by_isbn", &[("key", &format!("1{s}"))]).unwrap();
    let root = l.nodes().next().unwrap().unwrap();
    assert_eq!((root.desc().type_name(), root.hit), ("Shelf", Some(format!("{}/Book/1{s}", shelf.as_str()).as_str())));
    // A write over the native protocol, read back.
    let (st, _) = n.write("POST", &format!("{}/Book/3{s}", shelf.as_str()), &json!({"fields": {"title": "Third", "price": "1"}})).unwrap();
    assert_eq!(st, 201);
    assert_eq!(n.get(&format!("{}/Book", shelf.as_str()), &[]).unwrap().nodes().count(), 3);
}
