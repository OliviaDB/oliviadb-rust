// SPDX-License-Identifier: Apache-2.0
//! Value types and stored enum codes of the model (spec sdk-model.md 1.1), against a server: what goes
//! out is the stored form, what comes back is the application's type, and a stored value the type refuses
//! is refused naming the field.
#![cfg(all(feature = "derive", feature = "http"))]

mod model_support;

use model_support::ModelServer;
use oliviadb::model::EntityDb;
use oliviadb::schema::{Profile, Schema};
use oliviadb::Error;

#[derive(oliviadb::Value, Debug, PartialEq, Clone)]
struct Email(String);

#[derive(oliviadb::Value, Debug, PartialEq, Clone, Copy)]
enum Status {
    #[olv(code = "O")]
    Open,
    #[olv(code = "C")]
    Closed,
}

#[derive(oliviadb::Node, Debug)]
#[olv(aggregate, model)]
struct Person {
    #[olv(key, ty = "string(12)")]
    id: String,
    #[olv(field, ty = "string(60)")]
    email: Email,
    #[olv(field)]
    status: Status,
}

/// The same node, read with a narrower enum than the stored value.
mod narrow {
    #[derive(oliviadb::Value, Debug)]
    pub enum Status {
        #[olv(code = "O")]
        Open,
    }

    #[derive(oliviadb::Node, Debug)]
    #[olv(aggregate, model)]
    pub struct Person {
        #[olv(key, ty = "string(12)")]
        pub id: String,
        #[olv(field)]
        pub status: Status,
    }
}

fn people() -> Schema {
    let mut app = Profile::new("app").service("app");
    for line in ["idempotency keep 1d", "get Person/{id}/**", "insert Person", "update Person/{id}"] {
        app = app.line(line);
    }
    Schema::new("people", 1).node::<Person>().profile(app)
}

#[test]
fn value_types_and_enum_codes_go_to_the_server_and_come_back() {
    let Some(bin) = model_support::server_bin() else { return };
    let server = ModelServer::start(&bin, "values", &people().olv().unwrap());
    let db = EntityDb::open(server.client("k-rw"), &people()).unwrap();
    let at = db.reference::<Person>("p1");
    db.insert(&Person { id: "p1".into(), email: Email("a@x".into()), status: Status::Open }).unwrap();
    let mut got = db.repository::<Person>().get(&at).unwrap();
    assert_eq!((got.email.clone(), got.status), (Email("a@x".into()), Status::Open));
    got.status = Status::Closed;
    got.email = Email("b@x".into());
    db.save(&mut got).unwrap();
    let got = db.repository::<Person>().get(&at).unwrap();
    assert_eq!((got.email.clone(), got.status), (Email("b@x".into()), Status::Closed));

    let other = Schema::new("people", 1).node::<narrow::Person>();
    let old = EntityDb::open(server.client("k-rw"), &other).unwrap();
    let e = old.repository::<narrow::Person>().get(&old.reference::<narrow::Person>("p1"));
    match e {
        Err(Error::SchemaMismatch(m)) => assert!(m.contains("status"), "{m}"),
        other => panic!("not refused: {other:?}"),
    }
}
