// SPDX-License-Identifier: Apache-2.0
//! `list(..).include(..)` (OliviaDB/oliviadb#116) against a stub transport that records the
//! requests: one listing and one batch read of the distinct targets at the listing's version
//! (spec `native-protocol.md` 4.4, `as_of`), not one read per node; a target that fails fails
//! alone and the page is returned.

#![allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb
use oliviadb::dsl::{CanGet, CanList, CollPath, Conn, Db, Model, NodePath, Path, Raw, Ref};
use oliviadb::{Error, Result, Transport};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

struct Owner {
    name: String,
}
impl Model for Owner {
    const TYPE: &'static str = "Owner";
    const LAYOUT: &'static str = "sha256:00";
    const FIELDS: &'static [(u32, &'static str, &'static str)] = &[];
    fn decode(r: &Raw) -> Result<Self> {
        Ok(Owner { name: r.v["fields"]["name"].as_str().unwrap_or("").into() })
    }
    fn to_fields(&self) -> Map<String, Value> {
        Map::new()
    }
}
struct Item {
    owner: Ref<Owner>,
}
impl Model for Item {
    const TYPE: &'static str = "Item";
    const LAYOUT: &'static str = "sha256:00";
    const FIELDS: &'static [(u32, &'static str, &'static str)] = &[];
    fn decode(r: &Raw) -> Result<Self> {
        Ok(Item { owner: Ref::new(r.v["fields"]["owner"].as_str().unwrap_or("")) })
    }
    fn to_fields(&self) -> Map<String, Value> {
        Map::new()
    }
}
struct NewItem;
impl oliviadb::dsl::NewNode for NewItem {
    fn level(&self) -> Option<String> {
        None
    }
    fn fields(&self) -> Map<String, Value> {
        Map::new()
    }
}
struct Items;
impl CollPath for Items {
    type Model = Item;
    type New = NewItem;
    fn path(&self) -> Path {
        Path::root("Item")
    }
}
impl CanList for Items {}
struct OwnerPath(String);
impl NodePath for OwnerPath {
    type Model = Owner;
    fn path(&self) -> Path {
        Path::root("Owner").level(&self.0)
    }
}
impl CanGet for OwnerPath {}
fn owner_of(r: &Ref<Owner>) -> OwnerPath {
    OwnerPath(r.text.clone())
}

type Log = Arc<Mutex<Vec<(String, String, Option<String>)>>>;
struct Stub(Log);
impl Transport for Stub {
    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        self.0.lock().unwrap().push((method.into(), path.into(), body.map(String::from)));
        let node = |t: &str, f: Value| json!({"type": t, "layout": "sha256:00", "fields": f});
        let answer = if path.contains(":batchGet") {
            json!({"version": 7, "results": [
                {"path": "Owner/o1", "status": 200, "node": node("Owner", json!({"name": "Ada"}))},
                {"path": "Owner/o2", "status": 404, "error": {"type": "not-found", "title": "gone", "status": 404}},
            ]})
        } else {
            json!({"version": 7, "next": null, "nodes": [
                node("Item", json!({"owner": "o1"})),
                node("Item", json!({"owner": "o1"})),
                node("Item", json!({"owner": ""})),
                node("Item", json!({"owner": "o2"})),
            ]})
        };
        Ok((200, answer.to_string()))
    }
}

#[test]
fn include_reads_the_distinct_targets_in_one_batch_at_the_listings_version() {
    let log = Arc::new(Mutex::new(vec![]));
    let db = Db::new(Conn::Http(Box::new(Stub(log.clone()))));
    let got = db.list(Items).include(|i: &Item| &i.owner, owner_of).send().unwrap();
    let log = log.lock().unwrap();
    assert_eq!(log.len(), 2, "one listing and one batch, not a read per item: {log:?}");
    assert_eq!(log[1].0, "POST");
    let body: Value = serde_json::from_str(log[1].2.as_deref().unwrap()).unwrap();
    assert_eq!(body["as_of"], "7", "the targets are read at the listing's version");
    assert_eq!(body["paths"], json!(["Owner/o1", "Owner/o2"]), "distinct, unset references left out");
    assert_eq!(got.page.nodes.len(), 4);
    assert_eq!(got.get(&got.page.nodes[0].owner).unwrap().name, "Ada");
    assert!(got.get(&got.page.nodes[3].owner).is_none());
    assert!(matches!(got.failed.get("o2"), Some(Error::Api(p)) if p.status == 404));
}
