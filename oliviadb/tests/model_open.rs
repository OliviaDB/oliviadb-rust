// SPDX-License-Identifier: Apache-2.0
//! What a handle does with a struct under a profile (spec sdk-model.md 1.2, 1.4, 1.5): the cases of
//! `conformance/model-open.json`, and against a server. Rust opens with a schema, so a struct is checked
//! when the handle first uses it.
#![cfg(all(feature = "derive", feature = "http"))]

mod model_support;

use model_support::ModelServer;
use oliviadb::dsl::Conn;
use oliviadb::model::{Entity, EntityDb, Root};
use oliviadb::schema::Schema;
use oliviadb::{Error, Result, Transport};
use serde_json::{json, Value};

macro_rules! class {
    ($name:ident { $($more:tt)* }) => {
        #[derive(oliviadb::Node, Debug)]
        #[olv(aggregate, model, name = "Customer")]
        #[allow(dead_code)]
        struct $name {
            #[olv(key, ty = "string(4)")]
            id: String,
            #[olv(field, ty = "string(20)")]
            name: String,
            $($more)*
        }
    };
}
class!(Whole {
    #[olv(field, ty = "string(11)")]
    ssn: Option<String>,
    #[olv(field, ty = "string(16)")]
    phone: Option<String>,
    #[olv(field, ty = "string(4)")]
    region: Option<String>,
});
class!(Narrow {
    #[olv(field, ty = "string(11)")]
    ssn: Option<String>,
});
class!(Nicknamed {
    #[olv(field, ty = "string(11)")]
    ssn: Option<String>,
    #[olv(field, ty = "string(20)")]
    nickname: Option<String>,
});

#[derive(oliviadb::Node, Debug)]
#[olv(projection = Whole)]
#[allow(dead_code)]
struct Named {
    #[olv(key)]
    id: String,
    #[olv(field)]
    name: String,
    #[olv(field)]
    region: Option<String>,
}

#[derive(oliviadb::Node, Debug)]
#[olv(projection = Whole)]
#[allow(dead_code)]
struct Phoned {
    #[olv(key)]
    id: String,
    #[olv(field)]
    name: String,
    #[olv(field)]
    phone: Option<String>,
    #[olv(field)]
    region: Option<String>,
}

/// A server that answers what the handle asks, with the case's data catalog, and one node.
struct Fake {
    entry: Value,
    says_fields: bool,
    node: Value,
}

impl Transport for Fake {
    fn send(&self, _: &str, path: &str, _: Option<&str>) -> Result<(u16, String)> {
        let answer = if path == "/v1/capabilities" {
            let mut features = vec!["txn.returning", "read.fetch", "txn.idempotency-lookup"];
            if self.says_fields {
                features.push("catalog.fields");
            }
            json!({"features": features})
        } else if path == "/v1/data/catalog" {
            json!({"schema": {"name": "bank", "version": 1}, "aggregates": [{"name": "Customer", "types": [self.entry]}]})
        } else if path.starts_with("/v1/layouts/") {
            return Ok((404, json!({"type": "https://olivia-db.com/problems/not-found"}).to_string()));
        } else {
            self.node.clone()
        };
        Ok((200, answer.to_string()))
    }
}

type Got = std::result::Result<Value, Error>;

/// Reads `C1` as `T` through a handle of the schema of `W`, and shows the fields it gave.
fn read<W: Entity + oliviadb::schema::Described, T: Entity>(fake: Fake, show: impl Fn(&T) -> Value) -> Got
where
    T::Source: Root,
    <T as Entity>::Key: From<String>,
{
    let schema = Schema::new("bank", 1).node::<W>();
    let db = EntityDb::open(Conn::Http(Box::new(fake)), &schema)?;
    let at = db.reference::<T>("C1".to_string());
    let got = db.repository::<T>().get(&at)?;
    Ok(show(&got))
}

fn document() -> Value {
    serde_json::from_str(include_str!("conformance/model-open.json")).unwrap()
}

#[test]
fn every_case_of_the_file() {
    let doc = document();
    assert_eq!(doc["version"], 1);
    let cases = doc["cases"].as_array().unwrap();
    assert!(cases.len() >= 6);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let declared: Vec<&str> = case["class"]["fields"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap()).collect();
        let projection = case["class"]["projection"].as_bool().unwrap_or(false);
        let mut entry = case["catalog"].clone();
        entry.as_object_mut().unwrap().remove("absent");
        entry["name"] = json!("Customer");
        entry["layout"] = json!("sha256:00");
        let says_fields = case["server"].as_bool().unwrap_or(true);
        let run = |mut node: Value| -> Got {
            node["key"] = json!({"id": "C1"});
            let fake = Fake { entry: entry.clone(), says_fields, node };
            if projection && declared.contains(&"phone") {
                read::<Whole, Phoned>(fake, |c| json!({"id": c.id, "name": c.name, "phone": c.phone, "region": c.region}))
            } else if projection {
                read::<Whole, Named>(fake, |c| json!({"id": c.id, "name": c.name, "region": c.region}))
            } else if declared.contains(&"nickname") {
                read::<Nicknamed, Nicknamed>(fake, |c| json!({"id": c.id, "name": c.name, "ssn": c.ssn, "nickname": c.nickname}))
            } else if declared.len() == 3 {
                read::<Narrow, Narrow>(fake, |c| json!({"id": c.id, "name": c.name, "ssn": c.ssn}))
            } else {
                read::<Whole, Whole>(fake, |c| json!({"id": c.id, "name": c.name, "ssn": c.ssn, "phone": c.phone, "region": c.region}))
            }
        };
        if case["open"]["result"] == "refused" {
            let refused = run(json!({"fields": {}, "key": {"id": "C1"}, "version": "1"})).unwrap_err().to_string();
            let named: Vec<&str> = case["open"]["fields"].as_array().unwrap().iter().map(|f| f.as_str().unwrap()).collect();
            for field in &declared {
                let said = refused.contains(&format!(".{field}: this key's profile does not show it, or the schema does not have it"));
                assert_eq!(said, named.contains(field), "{name}: {refused}");
            }
            continue;
        }
        for r in case["reads"].as_array().into_iter().flatten() {
            let mut node = r["answer"].clone();
            node["version"] = json!("1");
            let field = r["field"].as_str().unwrap();
            let got = run(node);
            match r["shows"].as_str().unwrap() {
                // A struct cannot say "not loaded": the read fails (1.2).
                "not_loaded" => {
                    let e = got.unwrap_err().to_string();
                    assert!(e.contains(field), "{name}: {e}");
                }
                "none" => assert_eq!(got.unwrap()[field], Value::Null, "{name}"),
                value => assert_eq!(got.unwrap()[field], value, "{name}"),
            }
        }
    }
}

// ---- against a server ----

/// The file's schema, the profile `service` given to the principal of the keys.
fn start(bin: &str, profile: &str) -> ModelServer {
    let schema = document()["schema"].as_str().unwrap().replace(&format!("service \"{profile}\""), "service \"app\"");
    ModelServer::start(bin, &format!("open-{profile}"), &schema)
}

fn whole_schema() -> Schema {
    Schema::new("bank", 1).node::<Whole>()
}

#[test]
fn a_hidden_optional_field_is_refused_and_a_projection_reads() {
    let Some(bin) = model_support::server_bin() else { return };
    let server = start(&bin, "teller");
    let conns: [Conn; 2] = [server.client("k-rw").into(), oliviadb::native::Native::connect_tcp(&server.native, "token", "k-rw").unwrap().into()];
    for conn in conns {
        let db = EntityDb::open(conn, &whole_schema()).unwrap();
        let refused = db.repository::<Whole>().find(&db.reference::<Whole>("C1".to_string())).unwrap_err().to_string();
        assert!(refused.contains("Whole.ssn: this key's profile"), "{refused}");
        assert!(db.repository::<Phoned>().find(&db.reference::<Phoned>("C1".to_string())).unwrap().is_none());
    }
}

#[test]
fn row_rules_are_named_in_not_found_and_a_writer_inserts() {
    let Some(bin) = model_support::server_bin() else { return };
    let server = start(&bin, "regional");
    let db = EntityDb::open(server.client("k-rw"), &whole_schema()).unwrap();
    let e = db.repository::<Whole>().get(&db.reference::<Whole>("C9".to_string())).unwrap_err().to_string();
    assert!(e.contains("row rules"), "{e}");
    let writer = start(&bin, "loader");
    let db = EntityDb::open(writer.client("k-rw"), &whole_schema()).unwrap();
    db.insert(&Whole { id: "C1".into(), name: "Ann".into(), ssn: None, phone: None, region: Some("eu".into()) }).unwrap();
}

#[test]
fn the_server_of_the_tests_starts_although_its_port_is_taken() {
    let Ok(bin) = std::env::var("OLIVIADB_SERVER_BIN") else { return };
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = taken.local_addr().unwrap().port();
    let mut first = true;
    let mut free = || {
        if std::mem::take(&mut first) {
            return busy;
        }
        std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
    };
    let server = ModelServer::start_on(&bin, "taken", "schema s version 1\n", "app", json!({}), &mut free);
    assert!(!server.url.ends_with(&format!(":{busy}")), "{}", server.url);
}
