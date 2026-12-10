// SPDX-License-Identifier: Apache-2.0
//! Proposals against a live server (tools/test-server.sh: OLIVIADB_PROPOSER_KEY, a key of the
//! agent profile `sdk-proposer`, and OLIVIADB_APPROVER_KEY, a key of the service profile
//! `sdk-approver`, which approves its proposals; schema tests/fixtures/sdk.olv). Expected
//! values follow from the profiles and the requests made (core `docs/ai-agents.md`,
//! `spec/schema.md` 6.4): a proposal changes nothing until approved; approval applies it;
//! a record changed since makes it stale (409); a rejection needs a reason.

use oliviadb::{AggPath, Client, Error, TxnOp};
use serde_json::json;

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

/// The proposer, the approver and the application's own client; `None` without a server or
/// without the proposal keys (a server run from an image has only the image's keys).
fn clients() -> Option<(Client, Client, Client)> {
    if env("OLIVIADB_SERVER_URL").is_none() {
        assert!(env("OLIVIADB_REQUIRE_SERVER").as_deref() != Some("1"), "OLIVIADB_REQUIRE_SERVER=1 but OLIVIADB_SERVER_URL is not set");
        eprintln!("OLIVIADB_SERVER_URL not set: the proposal tests are NOT run");
        return None;
    }
    let (Some(p), Some(a)) = (env("OLIVIADB_PROPOSER_KEY"), env("OLIVIADB_APPROVER_KEY")) else {
        eprintln!("OLIVIADB_PROPOSER_KEY and OLIVIADB_APPROVER_KEY not set: the proposal tests are NOT run");
        return None;
    };
    Some((client_with(&p), client_with(&a), client_with(&env("OLIVIADB_API_KEY").unwrap())))
}

fn uniq(tag: &str) -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros();
    format!("{tag}{:x}", t % 0xffff_ffff)
}

fn status(e: Error) -> (u16, String) {
    match e {
        Error::Api(p) => (p.status, p.kind.rsplit('/').next().unwrap_or("").to_string()),
        e => panic!("{e}"),
    }
}

#[test]
fn a_proposal_is_submitted_inspected_approved_rejected_and_goes_stale() {
    let Some((agent, approver, app)) = clients() else { return };
    let shelf = uniq("pr-");
    app.agg_insert(&AggPath::new("Shelf").key([&shelf]), json!({"label": "old", "count": 1}), None).unwrap();
    let update = |label: &str| TxnOp::Update { path: AggPath::new("Shelf").key([&shelf]), fields: json!({"label": label}) };
    let label = || app.agg_get(&AggPath::new("Shelf").key([&shelf]), None).unwrap().fields["label"].as_str().unwrap().to_string();
    // Submit: pending, nothing changed, visible to its approver, with the difference.
    let p = agent.proposal_submit("relabel", &[update("new")], None).unwrap();
    let id = p["id"].as_str().unwrap().to_string();
    assert_eq!((p["status"].as_str(), p["author"].as_str()), (Some("pending"), Some("sdk-proposer")), "{p}");
    assert_eq!(label(), "old");
    let g = approver.proposal(&id).unwrap();
    assert_eq!(
        (&g["ops"][0]["changes"]["label"]["from"], &g["ops"][0]["changes"]["label"]["to"], &g["applies"]),
        (&json!("old"), &json!("new"), &json!({"ok": true})),
        "{g}"
    );
    assert!(approver.proposals(None, Some(1000), None).unwrap()["proposals"].as_array().unwrap().iter().any(|x| x["id"] == id.as_str()));
    // The proposer does not approve; the application's own profile does not see it at all.
    assert_eq!(status(agent.proposal_approve(&id, None).unwrap_err()).0, 403);
    assert_eq!(status(app.proposal(&id).unwrap_err()).0, 404);
    // Approve: applied.
    let r = approver.proposal_approve(&id, Some("looks right")).unwrap();
    assert_eq!(r["status"], "approved", "{r}");
    assert_eq!(label(), "new");
    assert_eq!(agent.proposal(&id).unwrap()["decided_by"], "sdk-approver");
    // Reject needs a reason; a rejected proposal changes nothing.
    let p2 = agent.proposal_submit("again", &[update("rejected")], Some("1d")).unwrap();
    let id2 = p2["id"].as_str().unwrap();
    assert_eq!(status(approver.proposal_reject(id2, "").unwrap_err()).0, 422);
    assert_eq!(approver.proposal_reject(id2, "no").unwrap()["status"], "rejected");
    assert_eq!(label(), "new");
    // Stale: the record changed after the proposal read it.
    let p3 = agent.proposal_submit("stale", &[update("late")], None).unwrap();
    let id3 = p3["id"].as_str().unwrap();
    app.agg_update(&AggPath::new("Shelf").key([&shelf]), json!({"label": "meanwhile"})).unwrap();
    assert_eq!(status(approver.proposal_approve(id3, None).unwrap_err()), (409, "proposal-stale".into()));
    assert_eq!(label(), "meanwhile");
    assert_eq!(agent.proposal(id3).unwrap()["status"], "stale");
    // Withdraw.
    let p4 = agent.proposal_submit("oops", &[update("x")], None).unwrap();
    assert_eq!(agent.proposal_withdraw(p4["id"].as_str().unwrap(), Some("mistake")).unwrap()["status"], "withdrawn");
    // The same through the native protocol, when the server has it.
    if let Some(addr) = env("OLIVIADB_NATIVE_ADDR") {
        let key = env("OLIVIADB_PROPOSER_KEY").unwrap();
        let n = if env("OLIVIADB_NATIVE_TLS").as_deref() == Some("1") {
            let tls = oliviadb::native::TlsOptions { ca_file: env("OLIVIADB_CA_FILE").map(Into::into), server_name: None };
            oliviadb::native::Native::connect_tls(&addr, &tls, "token", &key).unwrap()
        } else {
            oliviadb::native::Native::connect_tcp(&addr, "token", &key).unwrap()
        };
        let (st, p) = n
            .proposal("POST", "", &[], &json!({"reason": "native", "ops": [{"op": "update", "path": format!("Shelf/{shelf}"), "fields": {"label": "n"}}]}))
            .unwrap();
        assert_eq!((st, p["status"].as_str()), (201, Some("pending")), "{p}");
        let nid = p["id"].as_str().unwrap();
        let (st, g) = n.proposal("GET", nid, &[], &json!(null)).unwrap();
        assert_eq!((st, g["id"].as_str()), (200, Some(nid)));
        let (st, w) = n.proposal("POST", &format!("{nid}/withdraw"), &[], &json!({})).unwrap();
        assert_eq!((st, w["status"].as_str()), (200, Some("withdrawn")));
    }
}
