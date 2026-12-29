// SPDX-License-Identifier: Apache-2.0
//! Contract tests against a live OliviaDB server started by tools/test-server.sh
//! (OLIVIADB_SERVER_URL, OLIVIADB_API_KEY, OLIVIADB_ADMIN_KEY, OLIVIADB_CA_FILE for TLS),
//! whose schema is tests/fixtures/sdk.olv. Skipped without OLIVIADB_SERVER_URL, a failure
//! then with OLIVIADB_REQUIRE_SERVER=1. The expected values follow from the requests made
//! here and the API's documented behaviour (core repository `docs/network-api.md`):
//! decimals at their scale as strings, listings in key order, 409 for an insert of an
//! existing node, 412 for a failed `unchanged`, change records with `op` and `position`.

use oliviadb::memory::{Fact, Recall, Remember, StateOp, StatePut, StateSearch};
use oliviadb::typed::{PageOpts, Position, Twin};
use oliviadb::{AggPath, Client, Error, Since, TxnOp, Version};
use serde_json::json;
use std::time::Duration;

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

fn client_with(key: &str) -> Client {
    let mut b = Client::builder([env("OLIVIADB_SERVER_URL").unwrap()]).api_key(key);
    if let Some(ca) = env("OLIVIADB_CA_FILE") {
        b = b.ca_file(ca).unwrap();
    }
    b.build().unwrap()
}

fn client() -> Option<Client> {
    if env("OLIVIADB_SERVER_URL").is_none() {
        assert!(env("OLIVIADB_REQUIRE_SERVER").as_deref() != Some("1"), "OLIVIADB_REQUIRE_SERVER=1 but OLIVIADB_SERVER_URL is not set");
        eprintln!("OLIVIADB_SERVER_URL not set: the contract tests are NOT run");
        return None;
    }
    Some(client_with(&env("OLIVIADB_API_KEY").unwrap()))
}

/// A name no other run of these tests uses on the same server.
fn uniq(tag: &str) -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros();
    format!("{tag}{:x}", t % 0xffff_ffff)
}

#[test]
fn operator_routes_use_the_http_rights() {
    let Some(c) = client() else { return };
    let Some(key) = env("OLIVIADB_ADMIN_KEY") else {
        assert!(env("OLIVIADB_REQUIRE_SERVER").as_deref() != Some("1"), "set OLIVIADB_ADMIN_KEY");
        return;
    };
    let admin = client_with(&key);
    assert!(admin.admin_report("stats").unwrap()["trees"].is_array());
    assert_eq!(admin.admin_report("check").unwrap()["result"], "clean");
    assert!(admin.admin_layouts(None).unwrap()["layouts"].is_array());
    if env("OLIVIADB_API_KEY").as_ref() != Some(&key) {
        for reply in [c.admin_report("stats"), c.admin_layouts(None), c.agg_erase_subject("Shelf", "S1", None), c.memory_index_purge()] {
            assert!(matches!(reply, Err(Error::Api(p)) if p.status == 403));
        }
    }
}

#[test]
fn memory_remember_recall_expand_feedback_and_paths() {
    let Some(c) = client() else { return };
    let step = uniq("rs-");
    let w = c
        .remember(&Remember {
            thread: "rs".into(),
            text: "Ann works at Acme.".into(),
            step_id: step.clone(),
            entities: vec!["Ann".into()],
            facts: vec![Fact { entity: "Ann".into(), attr: "employer".into(), value: "Acme".into() }],
            ..Default::default()
        })
        .unwrap();
    // Transaction times are beyond 2^53 - 1: sent as decimal strings, read exactly.
    let wts: Version = serde_json::from_value(w["wts"].clone()).unwrap();
    assert!(w["wts"].is_string() && wts.0 > (1 << 53) - 1, "{w}");
    // The same step again replays the first call's result.
    let again = c
        .remember(&Remember {
            thread: "rs".into(),
            text: "Ann works at Acme.".into(),
            step_id: step.clone(),
            entities: vec!["Ann".into()],
            facts: vec![Fact { entity: "Ann".into(), attr: "employer".into(), value: "Acme".into() }],
            ..Default::default()
        })
        .unwrap();
    // The same step with another body is refused (the server keeps a hash of the first request).
    let other = c.remember(&Remember {
        thread: "rs".into(),
        text: "Ann works at Acme.".into(),
        step_id: step.clone(),
        entities: vec!["Ann".into()],
        ..Default::default()
    });
    assert!(other.is_err(), "a different body under the same step id must be refused");
    assert_eq!(again["wts"], w["wts"]);
    let r = c.recall(&Recall { query: "Where does Ann work?".into(), budget: Some(300), min_ts: Some(wts), ..Default::default() }).unwrap();
    assert!(r["text"].as_str().unwrap().contains("Acme"), "{r}");
    let item = r["items"][0]["ref"].as_str().unwrap().to_string();
    let pack = r["pack"].as_str().unwrap().to_string();
    assert!(c.expand(&pack, &item).unwrap().get("text").is_some());
    c.feedback(&oliviadb::memory::Feedback { pack, used_refs: vec![item], outcome: Some("success".into()), ..Default::default() }).unwrap();
    assert_eq!(c.path("ENTITY=Ann").unwrap()["facts"][0]["value"], "Acme");
}

#[test]
fn state_documents_and_concurrent_updates() {
    let Some(c) = client() else { return };
    let ns = uniq("rs-state-");
    let nsv = [ns.as_str(), "t"];
    let v = c
        .state_put(&StatePut { namespace: vec![ns.clone(), "t".into()], key: "a".into(), value: json!({"n": 1, "who": "ann"}), ..Default::default() })
        .unwrap();
    assert!(v["version"].is_number() || v["version"].is_string(), "{v}");
    // expected_revision 0: only if absent -> a conflict now.
    let e = c
        .state_put(&StatePut {
            namespace: vec![ns.clone(), "t".into()],
            key: "a".into(),
            value: json!({}),
            expected_revision: Some(Version(0)),
            ..Default::default()
        })
        .unwrap_err();
    assert_eq!(e.status(), Some(409), "{e}");
    assert_eq!(c.state_get(&nsv, "a").unwrap().unwrap()["value"], json!({"n": 1, "who": "ann"}));
    assert_eq!(c.state_get(&nsv, "nope").unwrap(), None);
    // Four clients, ten increments each: the optimistic transactions count all forty.
    let hs: Vec<_> = (0..4)
        .map(|_| {
            let c = client_with(&env("OLIVIADB_API_KEY").unwrap());
            let ns = ns.clone();
            std::thread::spawn(move || {
                for _ in 0..10 {
                    c.state_update(&[ns.as_str(), "t"], "votes", &[StateOp::Inc { path: "/yes".into(), by: 1.into() }], true).unwrap();
                }
            })
        })
        .collect();
    for h in hs {
        h.join().unwrap();
    }
    let u = c.state_update(&nsv, "votes", &[StateOp::Merge { value: json!({"closed": true}) }], true).unwrap();
    assert_eq!(u.value, json!({"yes": 40, "closed": true}));
    let k = c.state_append(&nsv, json!({"e": 1}), None).unwrap();
    assert!(k["key"].is_string());
    let items = c.state_list(&nsv, None, None, false).unwrap();
    // Key order: the appended key (digits) before "a" before "votes".
    assert_eq!(items.iter().map(|i| i["key"].clone()).collect::<Vec<_>>(), [k["key"].clone(), json!("a"), json!("votes")]);
    assert!(c.state_namespaces(&[ns.as_str()], None, None).unwrap().contains(&vec![ns.clone(), "t".to_string()]));
    let found = c
        .state_search(&StateSearch {
            namespace_prefix: vec![ns.clone()],
            filter: Some(json!({"who": "ann"}).as_object().unwrap().clone()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(c.state_delete(&nsv, Some("a")).unwrap(), 1);
    assert_eq!(c.state_delete(&nsv, None).unwrap(), 2);
}

#[test]
fn errors_are_problem_documents() {
    let Some(_) = client() else { return };
    let e = client_with("wrong-key").recall(&Recall { query: "x".into(), budget: Some(100), ..Default::default() }).unwrap_err();
    assert_eq!((e.status(), e.retryable()), (Some(401), false));
    let admin = client_with(&env("OLIVIADB_ADMIN_KEY").unwrap());
    // A key without the admin scope is refused an admin route.
    if env("OLIVIADB_API_KEY") != env("OLIVIADB_ADMIN_KEY") {
        assert_eq!(client().unwrap().export_subject("Ann").unwrap_err().status(), Some(403));
    }
    // An erasure needs a person's confirmation: the first answer asks for it, a second
    // call before it is confirmed is refused.
    // The subject must be one the store holds: an unknown one is a 404 at this first step, before
    // another administrator is asked (core issue 161; spec/memory-index.md, Erasure, Answer).
    assert_eq!(admin.erase_subject("Nobody", None).unwrap_err().status(), Some(404));
    client()
        .unwrap()
        .remember(&Remember {
            thread: "rs".into(),
            text: "Nobody was here.".into(),
            step_id: uniq("rs-erase-"),
            entities: vec!["Nobody".into()],
            ..Default::default()
        })
        .unwrap();
    let r = admin.erase_subject("Nobody", None).unwrap();
    assert!(r["input_required"]["confirm"]["params"]["url"].is_string(), "{r}");
    let e = admin.erase_subject("Nobody", r["request_state"].as_str()).unwrap_err();
    assert_eq!(e.status(), Some(403));
}

#[test]
fn watch_events_arrive_and_resume() {
    let Some(c) = client() else { return };
    let who = uniq("Zoe");
    let w = c.watch(&[who.as_str()], &[]).unwrap();
    let (c2, id) = (c.clone(), w.id.clone());
    let h = std::thread::spawn(move || c2.watch_events(&id, None).next().unwrap().unwrap());
    std::thread::sleep(Duration::from_millis(300));
    c.remember(&Remember {
        thread: "rs".into(),
        text: format!("{who} lives in Lima."),
        step_id: uniq("rs-w"),
        entities: vec![who.clone()],
        facts: vec![Fact { entity: who.clone(), attr: "city".into(), value: "Lima".into() }],
        ..Default::default()
    })
    .unwrap();
    let ev = h.join().unwrap();
    // A watch's event ids count its events from 0.
    assert_eq!((ev.id.as_deref(), ev.kind.as_str()), (Some("0"), "change"));
    c.remember(&Remember {
        thread: "rs".into(),
        text: format!("{who} moved to Quito."),
        step_id: uniq("rs-w2"),
        entities: vec![who.clone()],
        ..Default::default()
    })
    .unwrap();
    // Resuming after event 0 gives the next one, not 0 again.
    let next = c.watch_events(&w.id, Some("0")).next().unwrap().unwrap();
    assert_eq!(next.id.as_deref(), Some("1"));
}

#[allow(deprecated)]
#[test]
fn native_aggregates_reads_writes_and_transactions() {
    let Some(c) = client() else { return };
    let s = uniq("s");
    let shelf = AggPath::new("Shelf").key([&s]);
    // ISBNs unique to this run (the index is unique across shelves); the first needs encoding.
    let (i1, i2, i3) = (format!("1 {}/x", &s[1..]), format!("2{}", &s[1..]), format!("3{}", &s[1..]));
    let w = c.agg_insert(&shelf, json!({"label": "Rust books", "count": 0}), None).unwrap();
    assert_eq!(w.path, shelf.as_str());
    assert_eq!(c.agg_insert(&shelf, json!({"label": "again", "count": 0}), None).unwrap_err().status(), Some(409));
    // Keys that need encoding; a decimal given as a JSON number is read without rounding.
    let book = shelf.clone().child("Book").key([&i1]);
    c.agg_insert(&book, json!({"title": "Encoded", "price": 12.5}), None).unwrap();
    c.agg_insert(&shelf.clone().child("Book").key([&i2]), json!({"title": "First", "price": "7"}), None).unwrap();
    let n = c.agg_get(&book, None).unwrap();
    assert_eq!((n.key["isbn"].as_str(), n.fields["price"].as_str(), n.fields["title"].as_str()), (Some(i1.as_str()), Some("12.50"), Some("Encoded")));
    // Listing in key order.
    let p = c.agg_list(&shelf.clone().child("Book"), &PageOpts::default(), None).unwrap();
    assert_eq!(p.nodes.iter().map(|n| n.key["isbn"].as_str().unwrap()).collect::<Vec<_>>(), [i1.as_str(), i2.as_str()]);
    let p1 = c.agg_list(&shelf.clone().child("Book"), &PageOpts { limit: Some(1), ..Default::default() }, None).unwrap();
    let p2 = c.agg_list(&shelf.clone().child("Book"), &PageOpts { limit: Some(1), after: p1.next.clone(), ..Default::default() }, None).unwrap();
    assert_eq!((p1.nodes.len(), p2.nodes.len(), p2.nodes[0].key["isbn"].as_str()), (1, 1, Some(i2.as_str())));
    // A full page has a `next`; the page after the last node is empty and has none.
    let p3 = c.agg_list(&shelf.clone().child("Book"), &PageOpts { limit: Some(1), after: p2.next.clone(), ..Default::default() }, None).unwrap();
    assert_eq!((p3.nodes.len(), p3.next.as_deref()), (0, None));
    // Twins of an ordered type: first and last.
    let log = shelf.clone().child("Log");
    c.agg_insert(&log, json!({"note": "b"}), None).unwrap();
    c.agg_insert(&log, json!({"note": "a"}), Some((&Position::First, ""))).unwrap();
    let notes = c.agg_list(&log, &PageOpts::default(), None).unwrap();
    assert_eq!(notes.nodes.iter().map(|n| n.fields["note"].as_str().unwrap()).collect::<Vec<_>>(), ["a", "b"]);
    assert_eq!(c.agg_get(&shelf.clone().child("Log").ordinal(&Twin::At(1)), None).unwrap().fields["note"], "b");
    // Update, then read as of the version before it.
    let before = c.agg_get(&shelf, None).unwrap().version.unwrap();
    c.agg_update(&shelf, json!({"count": 2})).unwrap();
    assert_eq!(c.agg_get(&shelf, None).unwrap().fields["count"], 2);
    assert_eq!(c.agg_get(&shelf, Some(before)).unwrap().fields["count"], 0);
    // A field the grant does not cover is refused.
    assert_eq!(c.agg_update(&book, json!({"title": "x"})).unwrap_err().status(), Some(403));
    // The subtree.
    let t = c.agg_tree(&shelf, None).unwrap();
    assert_eq!((t["children"]["Book"].as_array().unwrap().len(), t["children"]["Log"].as_array().unwrap().len()), (2, 2), "{t}");
    // A transaction: all or none. The precondition on a node changed since `before` fails
    // it (412) and nothing of it is written.
    let book3 = shelf.clone().child("Book").key([&i3]);
    let e = c
        .txn(&[
            TxnOp::Insert { path: book3.clone(), fields: json!({"title": "Third", "price": "1"}), position: None },
            TxnOp::Unchanged { path: shelf.clone(), since: before },
        ])
        .unwrap_err();
    assert_eq!(e.status(), Some(412), "{e}");
    assert_eq!(c.agg_get(&book3, None).unwrap_err().status(), Some(404));
    let now = c.agg_get(&shelf, None).unwrap().version.unwrap();
    let r = c
        .txn(&[
            TxnOp::Unchanged { path: shelf.clone(), since: now },
            TxnOp::Insert { path: book3.clone(), fields: json!({"title": "Third", "price": "1"}), position: None },
            TxnOp::Put { path: shelf.clone(), fields: json!({"label": "Rust books", "count": 3}) },
            TxnOp::Delete { path: shelf.clone().child("Book").key(["missing"]), if_exists: true },
        ])
        .unwrap();
    assert_eq!(r.results.len(), 4);
    assert_eq!(c.agg_get(&shelf, None).unwrap().fields["count"], 3);
    // Lookup through the unique index, and search.
    let l = c.lookup("book_by_isbn", &[&i3], None).unwrap();
    assert_eq!(l.results.len(), 1);
    assert_eq!(l.results[0].record, shelf.as_str());
    // Find by the field: the server chooses book_by_isbn (OliviaDB/oliviadb#114); a field with
    // no index is refused 422, not scanned.
    let f = c.find("Shelf/Book", &["isbn"], &[&i3], None).unwrap();
    assert_eq!(f.index, "book_by_isbn");
    assert_eq!(f.results.len(), 1);
    assert_eq!(f.results[0].path, book3.as_str());
    assert_eq!(c.find("Shelf/Book", &["price"], &["1"], None).unwrap_err().status(), Some(422));
    assert!(matches!(c.find("Shelf/Book", &["isbn", "title"], &["x"], None), Err(oliviadb::Error::Config(_))));
    let hits = c.search("Shelf", "Rust books", None, Some(5)).unwrap();
    assert!(hits.results.iter().any(|h| h["path"].as_str() == Some(shelf.as_str())), "{hits:?}");
    // Delete the shelf and its subtree: the shelf, three books, two notes.
    assert_eq!(c.agg_delete(&shelf).unwrap().deleted, 6);
    assert_eq!(c.agg_get(&shelf, None).unwrap_err().status(), Some(404));
}

#[test]
fn change_stream_batch_and_events_with_resume() {
    let Some(c) = client() else { return };
    let start = c.changes(&["Shelf/*"], &Since::Now, None).unwrap().position;
    let s = uniq("c");
    let shelf = AggPath::new("Shelf").key([&s]);
    c.agg_insert(&shelf, json!({"label": "one", "count": 1}), None).unwrap();
    c.agg_update(&shelf, json!({"count": 2})).unwrap();
    c.agg_update(&shelf, json!({"count": 3})).unwrap();
    // The batch after `start` holds the three changes of this shelf (other tests write
    // other shelves at the same time: filter by path).
    let mine = |v: &Vec<serde_json::Value>| v.iter().filter(|r| r["path"].as_str() == Some(shelf.as_str())).cloned().collect::<Vec<_>>();
    let b = c.changes(&["Shelf/*"], &Since::Position(start.clone()), None).unwrap();
    let recs = mine(&b.changes);
    assert_eq!(recs.iter().map(|r| r["op"].as_str().unwrap()).collect::<Vec<_>>(), ["insert", "replace", "replace"], "{recs:?}");
    assert_eq!((recs[0]["after"]["count"].clone(), recs[2]["before"]["count"].clone(), recs[2]["after"]["count"].clone()), (json!(1), json!(2), json!(3)));
    let typed: oliviadb::typed::Change<serde_json::Value, serde_json::Value> = serde_json::from_value(recs[1].clone()).unwrap();
    assert_eq!(typed.op, oliviadb::typed::Op::Replace);
    // As events: the same records, ids the positions; a stream cut after the first of
    // them resumes with the next one.
    let mut st = c.change_stream(&["Shelf/*"], &Since::Position(start.clone()));
    let mut got = vec![];
    while got.is_empty() {
        let e = st.next().unwrap().unwrap();
        let r: serde_json::Value = e.json().unwrap();
        assert_eq!(e.id.as_deref(), r["position"].as_str());
        if r["path"].as_str() == Some(shelf.as_str()) {
            got.push(r);
        }
    }
    st.disconnect();
    while got.len() < 3 {
        let r: serde_json::Value = st.next().unwrap().unwrap().json().unwrap();
        if r["path"].as_str() == Some(shelf.as_str()) {
            got.push(r);
        }
    }
    assert_eq!(got.iter().map(|r| r["key"].clone()).collect::<Vec<_>>(), recs.iter().map(|r| r["key"].clone()).collect::<Vec<_>>());
    // A change after the stream opened arrives too.
    c.agg_delete(&shelf).unwrap();
    loop {
        let r: serde_json::Value = st.next().unwrap().unwrap().json().unwrap();
        if r["path"].as_str() == Some(shelf.as_str()) {
            assert_eq!(r["op"], "delete");
            break;
        }
    }
}

#[test]
fn state_pages_read_more_than_a_page_through_cursors() {
    // More items and namespaces than a page holds (1000, spec server-limits.md 9): every one
    // read once by following `next` as `after`.
    let Some(c) = client() else { return };
    let root = uniq("rs-pages");
    let n = 2500;
    for i in 0..n {
        let p = |ns: Vec<String>| StatePut {
            namespace: ns,
            key: format!("k{i:05}"),
            value: json!({"i": i, "kind": "x"}),
            index: Some(vec![]),
            ..Default::default()
        };
        c.state_put(&p(vec![root.clone(), "items".into()])).unwrap();
        c.state_put(&p(vec![root.clone(), "ns".into(), format!("n{i:05}")])).unwrap();
    }
    let want: Vec<String> = (0..n).map(|i| format!("k{i:05}")).collect();
    let (mut keys, mut after) = (vec![], None::<String>);
    loop {
        let p = c.state_list_page(&[&root, "items"], after.as_deref(), Some(1000), false).unwrap();
        keys.extend(p.items.iter().map(|i| i["key"].as_str().unwrap().to_string()));
        match p.next {
            Some(nx) => after = Some(nx),
            None => break,
        }
    }
    assert_eq!(keys, want);
    let (mut names, mut after) = (vec![], None::<String>);
    loop {
        let p = c.state_namespaces_page(&[&root, "ns"], None, Some(1000), after.as_deref()).unwrap();
        names.extend(p.items);
        match p.next {
            Some(nx) => after = Some(nx),
            None => break,
        }
    }
    assert_eq!(names, (0..n).map(|i| vec![root.clone(), "ns".into(), format!("n{i:05}")]).collect::<Vec<_>>());
    let s = StateSearch { namespace_prefix: vec![root.clone(), "items".into()], limit: Some(1000), ..Default::default() };
    let (mut hits, mut after) = (vec![], None::<String>);
    loop {
        let p = c.state_search_page(&s, after.as_deref()).unwrap();
        hits.extend(p.items.iter().map(|i| i["key"].as_str().unwrap().to_string()));
        match p.next {
            Some(nx) => after = Some(nx),
            None => break,
        }
    }
    hits.sort();
    assert_eq!(hits, want);
    // The bounds hold, and a cursor of another request is refused.
    let e = c.state_namespaces(&[&root], None, Some(100_000)).unwrap_err();
    assert!(e.to_string().contains("422"), "{e}");
    let first = c.state_list_page(&[&root, "items"], None, Some(10), false).unwrap().next.unwrap();
    let e = c.state_search_page(&s, Some(&first)).unwrap_err();
    assert!(e.to_string().contains("422"), "{e}");
}

/// FIND (OliviaDB/oliviadb#114) on the async native client against a live server: the same hit as
/// the blocking client and the HTTP client, 422 for a field with no index, never a scan.
#[cfg(feature = "async-tls")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_native_find_is_answered_by_the_servers_index() {
    let Some(c) = client() else { return };
    let (Some(addr), Some(key)) = (env("OLIVIADB_NATIVE_ADDR"), env("OLIVIADB_API_KEY")) else { return };
    let s = uniq("a");
    let shelf = AggPath::new("Shelf").key([&s]);
    let isbn = format!("9{}", &s[1..]);
    c.agg_insert(&shelf, json!({"label": "Async", "count": 1}), None).unwrap();
    let book = shelf.clone().child("Book").key([&isbn]);
    c.agg_insert(&book, json!({"title": "Found", "price": "2"}), None).unwrap();
    let tls = oliviadb::native::TlsOptions { ca_file: env("OLIVIADB_CA_FILE").map(Into::into), server_name: None };
    let n = oliviadb::native::AsyncNative::connect_tls(&addr, &tls, "token", &key).await.unwrap();
    let (st, v) = n.find("Shelf/Book", &["isbn"], &[&isbn], &[]).await.unwrap();
    assert_eq!(st, 200);
    assert_eq!(v["index"], "book_by_isbn");
    assert_eq!(v["results"][0]["path"], book.as_str());
    let e = n.find("Shelf/Book", &["price"], &["2"], &[]).await.unwrap_err();
    assert_eq!(e.status(), Some(422), "{e}");
    assert!(matches!(n.find("Shelf/Book", &[], &[], &[]).await, Err(oliviadb::Error::Config(_))));
}

#[test]
fn state_delete_of_one_visibility() {
    let Some(c) = client() else { return };
    let ns = format!("rs-visibility-{}-{}", std::process::id(), std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos());
    for (visibility, of) in [("private", "me"), ("tenant", "all")] {
        let put =
            StatePut { namespace: vec![ns.clone()], key: "k".into(), value: json!({ "of": of }), visibility: Some(visibility.into()), ..Default::default() };
        c.state_put(&put).unwrap();
    }
    assert_eq!(c.state_delete_visible(&[ns.as_str()], "k", "tenant").unwrap(), 1);
    assert_eq!(c.state_get(&[ns.as_str()], "k").unwrap().unwrap()["value"], json!({"of": "me"}));
}
