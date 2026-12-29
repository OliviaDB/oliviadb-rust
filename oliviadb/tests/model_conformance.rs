// SPDX-License-Identifier: Apache-2.0
//! `conformance/model-operations.json` of the specification (spec sdk-model.md 12), run on model
//! structs against a server: each case's steps are done with the model, and the requests it sends are
//! compared with the case's. The copy's hash is pinned in check.sh.
#![cfg(all(feature = "derive", feature = "http"))]

mod model_support;

use model_support::ModelServer;
use oliviadb::dsl::Conn;
use oliviadb::model::{Address, Children, Decimal, EntityDb, Loaded, RefusalKind, Tx, TxnOptions, Version};
use oliviadb::schema::{Index, Schema};
use oliviadb::{Client, Error, Result, Transport};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(oliviadb::Node, Clone, Debug)]
#[olv(aggregate, model)]
#[allow(dead_code)]
struct Customer {
    #[olv(key, ty = "string(32)")]
    id: String,
    #[olv(field, ty = "string(80)")]
    name: String,
    #[olv(field, ty = "string(120)")]
    email: String,
    #[olv(field, ty = "decimal(12,2)")]
    balance: Decimal,
    #[olv(children)]
    orders: Children<Order>,
    #[olv(version)]
    version: Version,
}

#[derive(oliviadb::Node, Clone, Debug)]
#[olv(child, parent = Customer, unique, model)]
struct Order {
    #[olv(key, ty = "string(36)")]
    number: String,
    #[olv(field, ty = "string(80)")]
    item: String,
    #[olv(field, ty = "decimal(12,2)")]
    total: Decimal,
}

fn shop() -> Schema {
    Schema::new("shop", 1).node::<Customer>().node::<Order>().index(Index::new::<Customer>("customer_by_email", &["email"]).unique())
}

/// As the specification's runner compares an answer: `V1`, `V2` stand for versions.
fn differs(want: &Value, got: &Value, versions: &mut HashMap<String, Value>, at: &str) -> Option<String> {
    match want {
        Value::String(w) if w.len() > 1 && w.starts_with('V') && w[1..].bytes().all(|b| b.is_ascii_digit()) => {
            let bound = versions.entry(w.clone()).or_insert_with(|| got.clone());
            (bound != got).then(|| format!("{at}: {got}, not {w}"))
        }
        Value::Array(w) => match got.as_array() {
            Some(g) if g.len() == w.len() => w.iter().zip(g).enumerate().find_map(|(i, (w, g))| differs(w, g, versions, &format!("{at}[{i}]"))),
            _ => Some(format!("{at}: {got}")),
        },
        Value::Object(w) => w.iter().find_map(|(name, w)| match got.get(name) {
            Some(g) => differs(w, g, versions, &format!("{at}.{name}")),
            None => Some(format!("{at}.{name}: absent")),
        }),
        _ => (want != got).then(|| format!("{at}: {got}, not {want}")),
    }
}

fn bind(v: &Value, versions: &HashMap<String, Value>) -> Value {
    match v {
        Value::Array(a) => Value::Array(a.iter().map(|x| bind(x, versions)).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(n, x)| (n.clone(), bind(x, versions))).collect()),
        Value::String(s) => versions.get(s).cloned().unwrap_or_else(|| v.clone()),
        _ => v.clone(),
    }
}

/// One case: its requests, and where the model stands in them.
#[derive(Default)]
struct Case {
    requests: Vec<Value>,
    at: usize,
    drop_answer: bool,
    versions: HashMap<String, Value>,
    keys: HashMap<String, String>,
}

struct Shared {
    writer: Client,
    reader: Client,
    case: Mutex<Option<Case>>,
    /// What the recorder found wrong (a panic inside a transport would hide the case).
    wrong: Mutex<Vec<String>>,
}

impl Shared {
    fn answered(&self, case: &mut Case, want: &Value, status: u16, got: &str) {
        let body: Value = serde_json::from_str(got).unwrap_or(Value::Null);
        if u64::from(status) != want["answer"]["status"].as_u64().unwrap() {
            self.wrong.lock().unwrap().push(format!("{} {}: status {status} {got}", want["method"], want["path"]));
        }
        if let Some(d) = differs(&want["answer"]["body"], &body, &mut case.versions, "answer") {
            self.wrong.lock().unwrap().push(format!("{} {}: {d}", want["method"], want["path"]));
        }
    }

    fn others(&self, case: &mut Case) {
        while case.at < case.requests.len() && case.requests[case.at]["other"] == true {
            let want = case.requests[case.at].clone();
            case.at += 1;
            let client = if want["key_scopes"] == "read" { &self.reader } else { &self.writer };
            let body = (!want["body"].is_null()).then(|| bind(&want["body"], &case.versions).to_string());
            let (method, path) = (want["method"].as_str().unwrap(), want["path"].as_str().unwrap());
            let (status, got) = match want["header_key"].as_str() {
                Some(k) => client.send_keyed(method, path, body.as_deref(), &case.keys[k]).unwrap(),
                None => client.send(method, path, body.as_deref()).unwrap(),
            };
            self.answered(case, &want, status, &got);
        }
    }

    fn exchange(&self, method: &str, path: &str, body: Option<&str>, header: Option<&str>, again: bool) -> Result<(u16, String)> {
        let send = |client: &Client| match header {
            Some(k) => client.send_keyed(method, path, body, k),
            None if again => client.send_idempotent(method, path, body),
            None => client.send(method, path, body),
        };
        let mut guard = self.case.lock().unwrap();
        let Some(case) = guard.as_mut() else { return send(&self.writer) };
        self.others(case);
        let Some(want) = case.requests.get(case.at).cloned() else {
            self.wrong.lock().unwrap().push(format!("a request more than the case has: {method} {path}"));
            return send(&self.writer);
        };
        case.at += 1;
        let mut sent: Value = body.map_or(Value::Null, |b| serde_json::from_str(b).unwrap());
        let key = sent.as_object_mut().and_then(|o| o.remove("idempotency_key")).and_then(|k| k.as_str().map(String::from)).or(header.map(String::from));
        let expected = bind(&want["body"], &case.versions);
        // The case of a single insert leaves out `returning`, which the SDK asks for (3.1).
        if !expected.is_null() && expected.get("returning").is_none() {
            if let Some(o) = sent.as_object_mut() {
                o.remove("returning");
            }
        }
        if (method, path, &sent) != (want["method"].as_str().unwrap(), want["path"].as_str().unwrap(), &expected) {
            self.wrong.lock().unwrap().push(format!("sent {method} {path} {sent}\n  case {} {} {expected}", want["method"], want["path"]));
        }
        for (member, got) in [("key", key.as_deref()), ("header_key", header)] {
            let Some(name) = want[member].as_str() else { continue };
            match got {
                None => self.wrong.lock().unwrap().push(format!("{method} {path}: no key is sent ({member})")),
                Some(got) => {
                    if case.keys.entry(name.to_string()).or_insert_with(|| got.to_string()) != got {
                        self.wrong.lock().unwrap().push(format!("{method} {path}: not the same key"));
                    }
                }
            }
        }
        let (status, text) = send(if want["key_scopes"] == "read" { &self.reader } else { &self.writer })?;
        if status < 300 {
            self.answered(case, &want, want["answer"]["status"].as_u64().unwrap() as u16, &text);
        } else {
            self.answered(case, &want, status, &text);
        }
        if std::mem::take(&mut case.drop_answer) {
            return Ok((504, json!({"type": "outcome-unknown", "status": 504, "detail": "the answer was dropped"}).to_string()));
        }
        Ok((status, text))
    }
}

struct Recording(Arc<Shared>);

impl Transport for Recording {
    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        self.0.exchange(method, path, body, None, false)
    }
    fn send_idempotent(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        self.0.exchange(method, path, body, None, true)
    }
    fn send_keyed(&self, method: &str, path: &str, body: Option<&str>, key: &str) -> Result<(u16, String)> {
        self.0.exchange(method, path, body, Some(key), true)
    }
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap()
}

fn decimal(v: &Value) -> Decimal {
    Decimal::parse(text(v)).unwrap()
}

fn customer(db: &EntityDb, s: &Value) -> Address<Customer> {
    db.reference(text(&s["ref"][1]))
}

fn set(c: &mut Customer, field: &str, value: &Value) {
    assert_eq!(field, "name", "a field the runner does not set");
    c.name = text(value).to_string();
}

type Names = HashMap<String, Loaded<Customer>>;

fn raised(expected: &str, e: &Error) -> bool {
    match expected {
        "ConcurrentUpdate" => matches!(e, Error::ConcurrentUpdate(_)),
        "DuplicateCustomer" => matches!(e, Error::Refused(r) if r.kind == RefusalKind::AlreadyExists),
        _ => false,
    }
}

fn steps(db: &EntityDb, shared: &Shared, mut tx: Option<&mut Tx>, list: &Value, names: &mut Names) -> Result<()> {
    for s in list.as_array().unwrap() {
        let r = step(db, shared, tx.as_deref_mut(), s, names);
        match s["raises"].as_str() {
            Some(want) => match r {
                Err(e) if raised(want, &e) => {}
                other => panic!("expected {want}, got {other:?}"),
            },
            None => r?,
        }
    }
    Ok(())
}

fn step(db: &EntityDb, shared: &Shared, tx: Option<&mut Tx>, s: &Value, names: &mut Names) -> Result<()> {
    let what = text(&s["do"]);
    let root = || -> Address<Customer> { db.reference(text(&s["key"][0])) };
    match what {
        "get" | "find" if s["type"] == "Order" => {
            let at = customer(db, s).child::<Order>(text(&s["key"][0]));
            let tx = tx.expect("an Order is read in a transaction");
            assert!(tx.find(&at)?.is_none());
        }
        "get" | "find" => {
            let at = if s["ref"].is_null() { root() } else { customer(db, s) };
            let fetch = !s["fetch"].is_null();
            let got = match (tx, what) {
                (Some(tx), "find") => tx.find(&at)?,
                (Some(tx), _) if fetch => Some(tx.get_with(&at, &[Customer::ORDERS])?),
                (Some(tx), _) => Some(tx.get(&at)?),
                (None, "find") => db.repository::<Customer>().find(&at)?,
                (None, _) => Some(db.repository::<Customer>().get(&at)?),
            };
            if let Some(got) = got {
                names.insert(text(&s["as"]).to_string(), got);
            }
        }
        "set" => set(names.get_mut(text(&s["on"])).unwrap(), text(&s["field"]), &s["value"]),
        "copy" => {
            let mut copy = names[text(&s["from"])].clone();
            set(&mut copy, text(&s["field"]), &s["value"]);
            names.insert(text(&s["as"]).to_string(), copy);
        }
        "save" | "save_by_field" => {
            let value = names.get_mut(text(&s["on"])).unwrap();
            match (tx, what) {
                (Some(tx), "save") => drop(tx.save(value)?),
                (Some(tx), _) => drop(tx.save_by_field(value)?),
                (None, "save") => drop(db.save(value)?),
                (None, _) => drop(db.save_by_field(value)?),
            }
        }
        "update" => {
            let (before, after) = (&names[text(&s["before"])], &names[text(&s["after"])]);
            match tx {
                Some(tx) => drop(tx.update(before, after)?),
                None => drop(db.update(before, after)?),
            }
        }
        "check" => {
            let at = customer(db, s);
            tx.unwrap().check(&at, Customer::BALANCE.ge(decimal(&s["where"]["balance"]["ge"])))?;
        }
        "increment" => {
            let at = customer(db, s);
            tx.unwrap().increment(&at, Customer::BALANCE, decimal(&s["by"]))?;
        }
        "insert" => {
            let v = &s["value"];
            let c = Customer {
                id: text(&v["id"]).into(),
                name: text(&v["name"]).into(),
                email: text(&v["email"]).into(),
                balance: decimal(&v["balance"]),
                orders: Default::default(),
                version: Default::default(),
            };
            match tx {
                Some(tx) => drop(tx.insert(&c)?),
                None => drop(db.insert(&c)?),
            }
        }
        "insert_under" => {
            let v = &s["value"];
            let o = Order { number: text(&v["number"]).into(), item: text(&v["item"]).into(), total: decimal(&v["total"]) };
            let at = customer(db, s);
            match tx {
                Some(tx) => drop(tx.insert_under(&at, &o)?),
                None => drop(db.insert_under(&at, &o)?),
            }
        }
        "run_txn" => {
            if s["drop_first_answer"] == true {
                shared.case.lock().unwrap().as_mut().unwrap().drop_answer = true;
            }
            let mut options = TxnOptions::new();
            if let Some(n) = s["max_attempts"].as_u64() {
                options = options.max_attempts(n as usize);
            }
            db.run_txn_with(options, |tx| -> Result<()> { steps(db, shared, Some(tx), &s["steps"], names) })?;
        }
        "txn_result" => {
            let key = shared.case.lock().unwrap().as_ref().unwrap().keys[text(&s["key"])].clone();
            assert!(db.txn_result(&key)?.is_some(), "no stored result");
        }
        other => panic!("a step the runner does not know: {other}"),
    }
    Ok(())
}

#[test]
fn the_specification_model_operations() {
    let Some(bin) = model_support::server_bin() else { return };
    let doc: Value = serde_json::from_str(include_str!("conformance/model-operations.json")).unwrap();
    let server = ModelServer::start(&bin, "conformance", text(&doc["schema"]));
    let emitted = shop().olv().unwrap();
    for line in ["balance: decimal(12,2)", "child Order [number: string(36)] unique {", "item: string(80)"] {
        assert!(emitted.contains(line), "{line} in {emitted}");
    }
    let (writer, reader) = (server.client("k-rw"), server.client("k-read"));
    let cases = doc["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 15);
    let mut failed = vec![];
    for c in cases {
        for id in ["C1", "C2", "C3"] {
            let (status, body) = writer.send("DELETE", &format!("/v1/aggregates/Customer/{id}"), None).unwrap();
            assert!(status < 300 || status == 404, "{body}");
        }
        for s in doc["seed"].as_array().unwrap() {
            let (status, body) = writer.send(text(&s["method"]), text(&s["path"]), Some(&s["body"].to_string())).unwrap();
            assert!(status < 300, "{body}");
        }
        let shared = Arc::new(Shared { writer: writer.clone(), reader: reader.clone(), case: Mutex::new(None), wrong: Mutex::default() });
        let name = text(&c["name"]);
        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let conn = Conn::Http(Box::new(Recording(shared.clone())));
            let db = EntityDb::open(conn, &shop()).unwrap();
            *shared.case.lock().unwrap() = Some(Case { requests: c["requests"].as_array().unwrap().clone(), ..Case::default() });
            steps(&db, &shared, None, &c["steps"], &mut HashMap::new()).unwrap();
            let mut guard = shared.case.lock().unwrap();
            let case = guard.as_mut().unwrap();
            shared.others(case);
            assert_eq!(case.at, case.requests.len(), "requests the model did not send");
        }));
        let wrong = shared.wrong.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if run.is_err() || !wrong.is_empty() {
            failed.push(format!("{name}: {wrong:#?}"));
        }
    }
    assert!(failed.is_empty(), "{} of 15 cases failed:\n{}", failed.len(), failed.join("\n"));
}
