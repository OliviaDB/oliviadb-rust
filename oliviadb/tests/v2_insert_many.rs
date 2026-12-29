// SPDX-License-Identifier: Apache-2.0
//! `v2::Db::insert_many` (spec sdk-dsl.md 3.9) against a server: a repeat under an idempotency key after the
//! connection is lost behind each transaction in turn stores every row once.
#![cfg(feature = "http")]

mod load_support;
mod model_support;

use load_support::*;
use model_support::ModelServer;
use oliviadb::dsl::Conn;
use oliviadb::v2::db::Db;
use oliviadb::v2::{InsertOptions, InsertedMany, PartState};
use oliviadb::{Client, Result, Transport};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Loses the answer of the `at`-th transaction, which the server has done, and every request after it.
struct Cut {
    server: Client,
    at: usize,
    seen: AtomicUsize,
}
impl Transport for Cut {
    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        let lost = || Err(oliviadb::Error::Io("the answer is lost".into()));
        if self.seen.load(Ordering::SeqCst) >= self.at {
            return lost();
        }
        let answer = self.server.send(method, path, body)?;
        if path == "/v1/txn" && self.seen.fetch_add(1, Ordering::SeqCst) + 1 == self.at {
            return lost();
        }
        Ok(answer)
    }
}

fn db(server: &ModelServer) -> Db {
    Db::new(server.client("k-rw"))
}

fn stored(server: &ModelServer, root: &str, child: &str) -> usize {
    let (status, text) = Transport::send(&server.client("k-rw"), "GET", &format!("/v1/aggregates/Customer/{root}?fetch={child}"), None).unwrap();
    assert_eq!(status, 200, "{text}");
    serde_json::from_str::<Value>(&text).unwrap()["children"][child].as_array().map_or(0, Vec::len)
}

/// `n` accounts of each customer: the keys and the drafts, which the rows borrow from.
fn keys(customers: &[&str], n: usize) -> Vec<(Customer, Account, i64)> {
    customers.iter().flat_map(|c| (0..n).map(|i| (Customer((*c).into()), Account(format!("a{i}")), i as i64))).collect()
}

fn rows(keys: &[(Customer, Account, i64)]) -> Vec<(NewAccount, (&Customer, &Account))> {
    keys.iter().map(|(c, a, n)| (NewAccount(*n), (c, a))).collect()
}

fn keyed(chunk: usize, key: &str) -> InsertOptions {
    InsertOptions { chunk, idempotency_key: Some(key.into()), ..InsertOptions::default() }
}

fn states(answers: &[InsertedMany]) -> Vec<PartState> {
    answers.iter().flat_map(|a| a.transactions.iter().map(|p| p.state)).collect()
}

fn load(db: &Db, child: &str, at: usize, ids: &[String]) -> Vec<InsertedMany> {
    if child == "Entry" {
        let drafts: Vec<NewEntry> = (0..5).map(NewEntry).collect();
        return ids.iter().map(|id| db.insert_many_auto(&drafts, &ENTRY, &[&Customer(id.clone())], &keyed(3, &format!("{child}{at}{id}"))).unwrap()).collect();
    }
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    let keys = keys(&ids, 5);
    vec![db.insert_many(&rows(&keys), &keyed(3, &format!("{child}{at}"))).unwrap()]
}

#[test]
fn a_repeat_stores_every_row_once() {
    let Some(bin) = model_support::server_bin() else { return };
    let server = ModelServer::start(&bin, "load-cut", SCHEMA);
    for child in ["Account", "Entry"] {
        for at in 1..=6 {
            let ids: Vec<String> = (0..3).map(|r| format!("{}{at}-{r}", &child[..1])).collect();
            for id in &ids {
                db(&server).insert(&NewCustomer, (&Customer(id.clone()),)).unwrap();
            }
            let lossy = Db::new(Conn::Http(Box::new(Cut { server: server.client("k-rw"), at, seen: AtomicUsize::new(0) })));
            let first = states(&load(&lossy, child, at, &ids));
            assert!(first.contains(&PartState::Unknown), "{child} {at} {first:?}");
            let again = load(&db(&server), child, at, &ids);
            assert!(again.iter().all(InsertedMany::all_inserted), "{child} {at}: {again:?}");
            assert_eq!(states(&again)[..at], vec![PartState::Replayed; at], "{child} {at}");
            assert!(!states(&again).contains(&PartState::Refused));
            for id in &ids {
                assert_eq!(stored(&server, id, child), 5, "{id}");
            }
        }
    }
}

#[test]
fn other_rows_under_the_key_are_a_conflict_and_without_a_key_the_rows_are_split() {
    let Some(bin) = model_support::server_bin() else { return };
    let server = ModelServer::start(&bin, "load-conflict", SCHEMA);
    let db = db(&server);
    for id in ["O1", "S1", "S2"] {
        db.insert(&NewCustomer, (&Customer(id.into()),)).unwrap();
    }
    let four = keys(&["O1"], 4);
    let rows_of_o1 = rows(&four);
    assert!(db.insert_many(&rows_of_o1, &keyed(2, "other")).unwrap().all_inserted());
    let more: Vec<_> = four.iter().map(|(c, a, n)| (NewAccount(n + 1), (c, a))).collect();
    for answer in [db.insert_many(&more, &keyed(2, "other")).unwrap(), db.insert_many(&rows_of_o1, &keyed(3, "other")).unwrap()] {
        assert_eq!(answer.transactions[0].state, PartState::Refused);
        let e = answer.transactions[0].error.as_ref().unwrap();
        assert_eq!(e.status(), Some(409), "{e}");
        assert!(e.problem().unwrap().kind.ends_with("idempotency-conflict"), "{e}");
        assert_eq!(answer.inserted(), 0);
    }
    assert_eq!(stored(&server, "O1", "Account"), 4);
    let pair = keys(&["S1", "S2"], 1);
    let two = db.insert_many(&rows(&pair), &InsertOptions::default()).unwrap();
    let parts: Vec<_> = two.transactions.iter().map(|p| (p.first, p.last, p.state)).collect();
    assert_eq!(parts, [(0, 0, PartState::Committed), (1, 1, PartState::Committed)]);
    assert!(db.insert_many(&rows_of_o1, &keyed(2, &"k".repeat(254))).is_err());
}

#[test]
fn a_transaction_too_large_stops_a_keyed_load_and_says_how_to_go_on() {
    let Some(bin) = model_support::server_bin() else { return };
    let server = ModelServer::start_with(&bin, "load-large", SCHEMA, "app", json!({"txn_limits": {"max_bytes": 4000}}));
    let db = db(&server);
    db.insert(&NewCustomer, (&Customer("B1".into()),)).unwrap();
    let many = keys(&["B1"], 400);
    let rows = rows(&many);
    let answer = db.insert_many(&rows, &keyed(1000, "big")).unwrap();
    assert_eq!(answer.inserted(), 0);
    let advice = answer.advice.unwrap();
    assert!(advice.contains("0 rows are committed") && advice.contains("a chunk under 400"), "{advice}");
    assert!(db.insert_many(&rows, &InsertOptions { chunk: 1000, ..InsertOptions::default() }).unwrap().all_inserted());
}
