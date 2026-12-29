// SPDX-License-Identifier: Apache-2.0
//! OliviaDB/oliviadb#557 through the typed code, on the server of tools/test-server.sh: a model whose
//! `path` is the path of another record (the same key under another parent) is not written to that
//! record, by a single request, a batch or a transaction; a copy that keeps the path still writes.

#![allow(deprecated)] // tests API 1 generated client

use sdk_sdk::*;

fn main() {
    let url = std::env::var("OLIVIADB_URL").unwrap();
    let mut b = oliviadb::Client::builder([url]).api_key(&std::env::var("OLIVIADB_KEY").unwrap());
    if let Ok(ca) = std::env::var("OLIVIADB_CA_FILE") {
        if !ca.is_empty() {
            b = b.ca_file(ca).unwrap();
        }
    }
    let db = Db::new(b.build().unwrap());
    let tag = std::env::var("OLIVIADB_TAG").unwrap();
    let (a_id, v_id) = (format!("{}a", &tag[..tag.len() - 1]), format!("{}v", &tag[..tag.len() - 1]));
    for id in [&a_id, &v_id] {
        db.insert(Org::all(), NewOrg { id: id.clone(), name: id.clone() }).send().unwrap();
        db.insert(Org::key(id).depts(), NewDept { code: "D1".into(), title: id.clone() }).send().unwrap();
    }
    let a = db.get(Org::key(&a_id).dept("D1")).send().unwrap();
    let v = db.get(Org::key(&v_id).dept("D1")).send().unwrap();
    let titles = || {
        let t = |id: &String| db.get(Org::key(id).dept("D1")).send().unwrap().title;
        (t(&a_id), t(&v_id))
    };
    let untouched = (a_id.clone(), v_id.clone());
    let set = |x: &str| DeptPatch::new().set_title(x.to_string());
    let refused = |e: Error| {
        let text = e.to_string();
        assert!(matches!(e, Error::Config(_)) && text.contains("Org::key(..).dept(..)") && text.contains("nothing was sent"), "{text}");
    };
    // A's model with V's path; a model the program built (as one mapped to its own type and back is).
    let swapped = Dept { path: v.path.clone(), ..a.clone() };
    let built = Dept { code: a.code.clone(), title: a.title.clone(), path: a.path.clone(), sdk_origin: Default::default() };
    let changed_key = Dept { code: "D2".into(), ..a.clone() };
    for wrong in [&swapped, &built, &changed_key] {
        refused(wrong.try_node().unwrap_err());
        let h = wrong.node().unwrap();
        assert!(!h.path().as_str().contains(&v_id) && !h.0.as_str().contains(&a_id), "{}", h.path());
        refused(db.update(wrong.node().unwrap(), set("x")).send().unwrap_err());
        refused(db.delete(wrong.node().unwrap()).send().unwrap_err());
        refused(db.get(wrong.node().unwrap()).send().unwrap_err());
        refused(db.get_many([Org::key(&a_id).dept("D1"), wrong.node().unwrap()]).send().unwrap_err());
        refused(db
            .txn(|t| {
                t.update(Org::key(&a_id).dept("D1"), set("y"))?;
                t.update(wrong.node().unwrap(), set("x"))
            })
            .unwrap_err());
        // The step's error is ignored: the transaction still fails, the step is not dropped.
        refused(db
            .txn(|t| {
                t.update(Org::key(&a_id).dept("D1"), set("y"))?;
                let _ = t.delete(wrong.node().unwrap());
                Ok(())
            })
            .unwrap_err());
        assert_eq!(titles(), untouched);
    }
    // Handles made from a refused one.
    let org_a = db.get(Org::key(&a_id)).send().unwrap();
    let org_v = db.get(Org::key(&v_id)).send().unwrap();
    let wrong = Org { path: org_v.path.clone(), ..org_a };
    let org = |e: Error| assert!(e.to_string().contains("Org::key(..)"), "{e}");
    org(db.update(wrong.node().unwrap().dept("D1"), set("x")).send().unwrap_err());
    org(db.list(wrong.node().unwrap().depts()).send().unwrap_err());
    org(db.list(wrong.node().unwrap().depts()).count().unwrap_err());
    org(db.insert(wrong.node().unwrap().depts(), NewDept { code: "D3".into(), title: "x".into() }).send().unwrap_err());
    org(db.watch(wrong.node().unwrap()).send().unwrap_err());
    assert_eq!(titles(), untouched);
    assert_eq!(db.list(Org::key(&v_id).depts()).send().unwrap().nodes.len(), 1);
    // A path that was never read: `None`, as before.
    assert!(Dept { path: None, ..a.clone() }.node().is_none());
    // A copy that changes another field keeps what it was read with.
    let copy = Dept { title: "other".into(), ..a.clone() };
    db.update(copy.try_node().unwrap(), set("copy")).send().unwrap();
    assert_eq!(titles().0, "copy");
    db.txn(|t| t.update(a.node().unwrap(), set("own"))).unwrap();
    assert_eq!(titles(), ("own".to_string(), v_id.clone()));
    assert!(!format!("{a:?}").contains("origin"), "{a:?}");
    assert_eq!(a, Dept { sdk_origin: Default::default(), ..a.clone() });
}
