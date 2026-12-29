// SPDX-License-Identifier: Apache-2.0
//! Variants in the class model (spec sdk-model.md 1.5, OliviaDB/oliviadb#634): the cases of a `variant on` are
//! the variants of an enum in the struct. The expected values are the specification's.
#![cfg(all(feature = "derive", feature = "http"))]

mod model_support;

use model_support::{server_bin, ModelServer};
use oliviadb::dsl::Conn;
use oliviadb::model::{Date, EntityDb};
use oliviadb::schema::{Index, Profile, Schema};
use oliviadb::{Error, Result, Transport};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

#[derive(oliviadb::Variant, Debug, Clone, PartialEq)]
enum PartyKind {
    #[olv(code = "P")]
    Person {
        #[olv(field)]
        born: Date,
        #[olv(field, ty = "string(20)")]
        nick: String,
    },
    #[olv(code = "C")]
    Company {
        #[olv(field, ty = "string(20)")]
        reg_no: String,
    },
    #[olv(code = "T")]
    Trust {
        #[olv(field, ty = "string(20)")]
        reg_no: String,
    },
    #[olv(unknown)]
    Unknown(String),
}

#[derive(oliviadb::Node, Debug, Clone)]
#[olv(aggregate, model)]
struct Party {
    #[olv(key, ty = "string(32)")]
    id: String,
    #[olv(field, ty = "string(80)")]
    name: String,
    #[olv(variant)]
    kind: PartyKind,
}

fn parties() -> Schema {
    let mut profile = Profile::new("app").service("app");
    for line in [
        "consistency strong, as_of allowed",
        "idempotency keep 1d",
        "txn scope cross max 8 records",
        "get Party/{id}/**",
        "list Party limit 100",
        "insert Party",
        "update Party/{id}",
        "delete Party/{id}",
        "lookup party_by_name -> Party",
        "lookup party_by_reg -> Party",
    ] {
        profile = profile.line(line);
    }
    Schema::new("parties", 1)
        .node::<Party>()
        .index(Index::new::<Party>("party_by_name", &["name"]))
        .index(Index::new::<Party>("party_by_reg", &["reg_no"]).unique())
        .profile(profile)
}

fn born(text: &str) -> Date {
    text.parse().unwrap()
}

fn person(id: &str, name: &str) -> Party {
    Party { id: id.into(), name: name.into(), kind: PartyKind::Person { born: born("1990-01-02"), nick: "ann".into() } }
}

/// The writes that are sent, in the shape of the conformance file.
#[derive(Clone)]
struct Recording {
    real: Arc<oliviadb::Client>,
    sent: Arc<Mutex<Vec<Value>>>,
}

impl Recording {
    fn record(&self, method: &str, path: &str, body: Option<&str>) {
        if method == "GET" {
            return;
        }
        let mut request = json!({"method": method, "path": path});
        if let Some(b) = body {
            let mut b: Value = serde_json::from_str(b).unwrap();
            b.as_object_mut().unwrap().remove("idempotency_key");
            request["body"] = b;
        }
        self.sent.lock().unwrap().push(request);
    }
}

impl Transport for Recording {
    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        self.record(method, path, body);
        self.real.send(method, path, body)
    }
    fn send_keyed(&self, method: &str, path: &str, body: Option<&str>, key: &str) -> Result<(u16, String)> {
        self.record(method, path, body);
        self.real.send_keyed(method, path, body, key)
    }
}

fn open(server: &ModelServer) -> (EntityDb, Recording) {
    let wire = Recording { real: Arc::new(server.client("k-rw")), sent: Arc::default() };
    let db = EntityDb::open(Conn::Http(Box::new(wire.clone())), &parties()).unwrap();
    (db, wire)
}

fn stored(wire: &Recording, id: &str) -> Value {
    let (_, text) = wire.real.send("GET", &format!("/v1/aggregates/Party/{id}"), None).unwrap();
    serde_json::from_str::<Value>(&text).unwrap()["fields"].take()
}

#[test]
fn the_conformance_case() {
    let doc: Value = serde_json::from_str(include_str!("conformance/model-variants.json")).unwrap();
    assert_eq!(doc["version"], 1);
    assert_eq!(parties().olv().unwrap(), doc["schema"].as_str().unwrap());
    let Some(bin) = server_bin() else { return };
    let server = ModelServer::start(&bin, "variants-conformance", &parties().olv().unwrap());
    let (db, wire) = open(&server);
    db.insert(&person("p1", "Ada")).unwrap();
    let mut loaded = db.repository::<Party>().get(&db.reference::<Party>("p1")).unwrap();
    let version = loaded.version().unwrap().to_string();
    loaded.kind = PartyKind::Company { reg_no: "R1".into() };
    db.save(&mut loaded).unwrap();
    let mut expected = vec![];
    for case in doc["cases"].as_array().unwrap() {
        for r in case["requests"].as_array().unwrap() {
            let mut r = r.clone();
            if let Some(ops) = r["body"].get_mut("ops").and_then(Value::as_array_mut) {
                for op in ops.iter_mut().filter(|op| op["since"] == "$v") {
                    op["since"] = json!(version);
                }
            }
            expected.push(r);
        }
    }
    assert_eq!(*wire.sent.lock().unwrap(), expected);
    assert_eq!(stored(&wire, "p1"), doc["cases"][1]["stored"]);
}

#[test]
fn each_node_is_read_as_its_case_and_a_change_of_case_removes_the_old() {
    let Some(bin) = server_bin() else { return };
    let server = ModelServer::start(&bin, "variants-cases", &parties().olv().unwrap());
    let (db, wire) = open(&server);
    let repo = db.repository::<Party>();
    db.insert(&person("p", "Ada")).unwrap();
    db.insert(&Party { id: "o".into(), name: "Ada".into(), kind: PartyKind::Trust { reg_no: "T-1".into() } }).unwrap();
    let p = repo.get(&db.reference::<Party>("p")).unwrap();
    let mut o = repo.get(&db.reference::<Party>("o")).unwrap();
    assert!(matches!(p.kind, PartyKind::Person { .. }));
    assert_eq!(o.kind, PartyKind::Trust { reg_no: "T-1".into() });
    let listed: Vec<String> = repo.list_by(Party::NAME, "Ada").unwrap().iter().map(|x| x.unwrap().id.clone()).collect();
    assert_eq!(listed, ["o", "p"]);
    let people: Vec<String> = repo.list().where_(Party::KIND.eq("person")).iter().map(|x| x.unwrap().id.clone()).collect();
    assert_eq!(people, ["p"]);
    assert_eq!(repo.find_by(PartyKind::REG_NO, "T-1").unwrap().unwrap().id, "o");

    o.kind = PartyKind::Trust { reg_no: "T-2".into() };
    db.save(&mut o).unwrap();
    assert_eq!(stored(&wire, "o"), json!({"name": "Ada", "kind": "trust", "reg_no": "T-2"}));
    // Company shares the field with trust: the change of case sends it though its value is the same.
    o.kind = PartyKind::Company { reg_no: "T-2".into() };
    db.save(&mut o).unwrap();
    assert_eq!(stored(&wire, "o"), json!({"name": "Ada", "kind": "company", "reg_no": "T-2"}));
    o.kind = PartyKind::Person { born: born("2000-05-06"), nick: "bo".into() };
    db.save(&mut o).unwrap();
    assert_eq!(stored(&wire, "o"), json!({"name": "Ada", "kind": "person", "born": "2000-05-06", "nick": "bo"}));
    assert!(repo.find_by(PartyKind::REG_NO, "T-2").unwrap().is_none());
    assert!(matches!(o.kind, PartyKind::Person { .. }));

    db.run_txn(|tx| -> Result<()> {
        let mut x = tx.get(&tx.reference::<Party>("o"))?;
        x.kind = PartyKind::Company { reg_no: "C-9".into() };
        x.name = "renamed".into();
        tx.save(&x)?;
        Ok(())
    })
    .unwrap();
    assert_eq!(stored(&wire, "o"), json!({"name": "renamed", "kind": "company", "reg_no": "C-9"}));
}

#[test]
fn a_case_the_struct_does_not_know() {
    let Some(bin) = server_bin() else { return };
    let newer = parties()
        .olv()
        .unwrap()
        .replace("trust = \"T\" }", "trust = \"T\", fund = \"F\" }")
        .replace("    company, trust {", "    fund {\n      isin: string(12)\n    }\n    company, trust {");
    let server = ModelServer::start(&bin, "variants-newer", &newer);
    let (db, wire) = open(&server);
    let body = json!({"fields": {"name": "Fund", "kind": "fund", "isin": "X"}}).to_string();
    assert_eq!(wire.real.send("POST", "/v1/aggregates/Party/f1", Some(&body)).unwrap().0, 201);
    let mut fund = db.repository::<Party>().get(&db.reference::<Party>("f1")).unwrap();
    assert_eq!(fund.kind, PartyKind::Unknown("fund".into()));
    fund.name = "Fund 2".into();
    db.save(&mut fund).unwrap();
    assert_eq!(stored(&wire, "f1"), json!({"name": "Fund 2", "kind": "fund", "isin": "X"}));
    let made = Party { id: "f2".into(), name: "n".into(), kind: PartyKind::Unknown("fund".into()) };
    assert!(matches!(db.insert(&made), Err(Error::Config(_))));
    fund.kind = PartyKind::Company { reg_no: "R".into() };
    assert!(matches!(db.save(&mut fund), Err(Error::Config(_))));
}

#[test]
fn a_hidden_discriminator_or_case_field_is_refused_at_first_use() {
    let Some(bin) = server_bin() else { return };
    for hidden in ["kind", "nick"] {
        let shown: Vec<&str> = ["name", "kind", "born", "nick", "reg_no"].into_iter().filter(|x| *x != hidden).collect();
        let grant = format!("get Party/{{id}} fields({})", shown.join(", "));
        let narrow = Schema::new("parties", 1).node::<Party>().profile(Profile::new("app").service("app").line(&grant));
        let server = ModelServer::start(&bin, &format!("variants-hidden-{hidden}"), &narrow.olv().unwrap());
        let db = EntityDb::open(server.client("k-rw"), &parties()).unwrap();
        let refused = db.repository::<Party>().find(&db.reference::<Party>("p")).unwrap_err();
        assert!(matches!(&refused, Error::SchemaMismatch(m) if m.contains(hidden)), "{refused}");
    }
}
