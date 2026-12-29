// SPDX-License-Identifier: Apache-2.0
//! The application's structs as the model (spec sdk-model.md), against a server: a ledger (#626), lost
//! answers, two writers, listings and refusals. Expected values follow from the writes made here and from
//! the sections of the specification named at each test.
#![cfg(all(feature = "derive", feature = "http"))]

mod model_support;

use model_support::ModelServer;
use oliviadb::dsl::Conn;
use oliviadb::model::{Address, Children, Decimal, EntityDb, Outcome, Ref, RefusalKind, Snapshot, Tx, TxnOptions, Version};
use oliviadb::schema::{Index, Profile, Schema};
use oliviadb::v2::Cursor;
use oliviadb::{Client, Error, ErrorKind, Result, Transport};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[derive(oliviadb::Node, Debug)]
#[olv(aggregate, model)]
#[allow(dead_code)]
struct Customer {
    #[olv(key, ty = "string(32)")]
    id: String,
    #[olv(field, ty = "string(40)")]
    name: String,
    #[olv(field, ty = "string(64)")]
    email: String,
    #[olv(children)]
    accounts: Children<Account>,
}

#[derive(oliviadb::Node, Debug, Clone)]
#[olv(child, parent = Customer, unique, model, condition(funds = "after balance >= 0"))]
struct Account {
    #[olv(key, ty = "string(12)")]
    number: String,
    #[olv(field, ty = "decimal(12,2)")]
    balance: Decimal,
    #[olv(field, ty = "string(8)")]
    status: String,
    #[olv(field, ty = "string(20)")]
    note: Option<String>,
    #[olv(children)]
    postings: Children<Posting>,
    #[olv(version)]
    version: Version,
}

#[derive(oliviadb::Node, Debug)]
#[olv(child, parent = Account, unique, model)]
struct Posting {
    #[olv(key, ty = "string(36)")]
    r#ref: String,
    #[olv(field, ty = "decimal(12,2)")]
    amount: Decimal,
}

#[derive(oliviadb::Node, Debug)]
#[olv(aggregate, model)]
struct Card {
    #[olv(key, ty = "string(16)")]
    id: String,
    #[olv(field, ty = "ref Customer/Account")]
    account: Ref<Account>,
}

#[derive(oliviadb::Node, Debug)]
#[olv(projection = Account)]
struct Balance {
    #[olv(field)]
    balance: Decimal,
}

fn bank() -> Schema {
    let mut app = Profile::new("app").service("app");
    for line in [
        "consistency strong, as_of allowed",
        "idempotency keep 1d",
        "txn scope cross max 8 records",
        "get Customer/{id}/**",
        "list Customer limit 100",
        "list Customer/{id}/Account limit 100",
        "list Customer/{id}/Account/{number}/Posting limit 100",
        "insert Customer",
        "insert Customer/{id}/Account",
        "insert Customer/{id}/Account/{number}/Posting",
        "update Customer/{id}",
        "update Customer/{id}/Account/{number}",
        "delete Customer/{id}",
        "lookup customer_by_email -> Customer",
        "lookup account_by_status -> Customer",
        "get Card/{id}",
        "insert Card",
    ] {
        app = app.line(line);
    }
    Schema::new("bank", 1)
        .node::<Customer>()
        .node::<Account>()
        .node::<Posting>()
        .node::<Card>()
        .index(Index::new::<Customer>("customer_by_email", &["email"]).unique())
        .index(Index::new::<Account>("account_by_status", &["status", "balance"]))
        .profile(app)
}

fn dec(s: &str) -> Decimal {
    Decimal::parse(s).unwrap()
}

/// The server does what was sent and the answer is lost, `lose` times.
#[derive(Default)]
struct Faults {
    lose: AtomicUsize,
    refuse_as_of: AtomicBool,
    keys: Mutex<Vec<String>>,
    lost: Mutex<Vec<String>>,
}
struct Dropping(Client, Arc<Faults>);

impl Dropping {
    fn pass(&self, method: &str, path: &str, body: Option<&str>, answer: Result<(u16, String)>) -> Result<(u16, String)> {
        let write = method != "GET" && !path.contains(":batchGet");
        if write && self.1.lose.load(Ordering::SeqCst) > 0 {
            answer?;
            self.1.lose.fetch_sub(1, Ordering::SeqCst);
            self.1.lost.lock().unwrap().push(body.unwrap_or("").to_string());
            return Ok((504, r#"{"type":"outcome-unknown","status":504,"detail":"the answer was lost"}"#.into()));
        }
        answer
    }
    fn forbidden(&self, path: &str) -> Option<(u16, String)> {
        (self.1.refuse_as_of.load(Ordering::SeqCst) && path.contains("as_of=")).then(|| {
            (403, r#"{"type":"https://olivia-db.com/problems/forbidden","status":403,"detail":"profile app does not allow reads as of a time"}"#.into())
        })
    }
    fn note_key(&self, body: Option<&str>, header: Option<&str>) {
        let inner = body.and_then(|b| serde_json::from_str::<serde_json::Value>(b).ok()).and_then(|b| b["idempotency_key"].as_str().map(String::from));
        if let Some(k) = header.map(String::from).or(inner) {
            self.1.keys.lock().unwrap().push(k);
        }
    }
}

impl Transport for Dropping {
    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        if let Some(no) = self.forbidden(path) {
            return Ok(no);
        }
        self.pass(method, path, body, self.0.send(method, path, body))
    }
    fn send_idempotent(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, String)> {
        self.note_key(body, None);
        self.pass(method, path, body, self.0.send_idempotent(method, path, body))
    }
    fn send_keyed(&self, method: &str, path: &str, body: Option<&str>, key: &str) -> Result<(u16, String)> {
        self.note_key(body, Some(key));
        self.pass(method, path, body, self.0.send_keyed(method, path, body, key))
    }
}

struct World {
    db: EntityDb,
    faults: Arc<Faults>,
    other: EntityDb,
    cid: String,
    a: Address<Account>,
    b: Address<Account>,
}

fn unique() -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    format!("c{:08}", N.fetch_add(1, Ordering::SeqCst))
}

fn customer(id: &str, email: &str) -> Customer {
    Customer { id: id.into(), name: "Ada".into(), email: email.into(), accounts: Default::default() }
}

fn account(number: &str, balance: &str) -> Account {
    Account { number: number.into(), balance: dec(balance), status: "open".into(), note: None, postings: Default::default(), version: Default::default() }
}

fn moved(tx: &mut Tx, at: &Address<Account>, amount: &str, name: &str) -> Result<()> {
    tx.increment(at, Account::BALANCE, dec(amount))?;
    tx.require(at, Account::FUNDS)?;
    tx.insert_under(at, &Posting { r#ref: name.into(), amount: dec(amount) })?;
    Ok(())
}

impl World {
    fn new(server: &ModelServer) -> World {
        let faults = Arc::new(Faults::default());
        let db = EntityDb::open(Conn::Http(Box::new(Dropping(server.client("k-rw"), faults.clone()))), &bank()).unwrap();
        let cid = unique();
        db.insert(&customer(&cid, &format!("{cid}@x"))).unwrap();
        let root = db.reference::<Customer>(cid.as_str());
        for (n, start) in [("1", "100"), ("2", "0")] {
            db.insert_under(&root, &account(n, start)).unwrap();
        }
        let (a, b) = (root.child::<Account>("1"), root.child::<Account>("2"));
        let other = EntityDb::open(server.client("k-rw"), &bank()).unwrap();
        World { db, faults, other, cid, a, b }
    }
    fn balance(&self, at: &Address<Account>) -> String {
        self.db.repository::<Account>().get(at).unwrap().balance.to_string()
    }
    fn deposit(&self, amount: &str, name: &str) -> Result<()> {
        self.db.run_txn(|tx| moved(tx, &self.a, amount, name))
    }
    fn posting_refs(&self) -> Vec<String> {
        self.db.repository::<Posting>().list_of(&self.a).iter().map(|p| p.unwrap().r#ref.clone()).collect()
    }
}

// sdk-model 3.1: the receipt, and the value refreshed in place.
fn save_refreshes(w: &World) {
    let repo = w.db.repository::<Account>();
    let mut a = repo.get(&w.a).unwrap();
    let before = a.version;
    a.note = Some("salary".into());
    let receipt = w.db.save(&mut a).unwrap();
    assert_eq!(receipt.outcome().unwrap(), Outcome::Updated);
    assert!(!receipt.replayed().unwrap());
    assert_eq!(Some(a.version), receipt.version().unwrap());
    assert_ne!(a.version, before);
    a.note = None;
    w.db.save(&mut a).unwrap(); // guarded by the version the first save left
    assert_eq!(repo.get(&w.a).unwrap().note, None);
    assert_eq!(w.db.save(&mut a).unwrap().outcome().unwrap(), Outcome::Unchanged);
}

// sdk-model 3.3 and 3.4.
fn two_writers(w: &World) {
    let repo = w.db.repository::<Account>();
    let (mut first, mut second) = (repo.get(&w.a).unwrap(), repo.get(&w.a).unwrap());
    first.note = Some("one".into());
    w.db.save(&mut first).unwrap();
    second.status = "frozen".into();
    assert!(matches!(w.db.save(&mut second), Err(Error::ConcurrentUpdate(_))));
    assert_eq!(repo.get(&w.a).unwrap().status, "open");
    w.db.save_by_field(&mut second).unwrap(); // another field: both hold
    let got = repo.get(&w.a).unwrap();
    assert_eq!((got.note.as_deref(), got.status.as_str()), (Some("one"), "frozen"));
    let mut a = repo.get(&w.a).unwrap();
    a.number = "9".into();
    assert!(matches!(w.db.save(&mut a), Err(Error::Config(e)) if e.contains("cannot be changed")));
    assert!(matches!(w.other.save(&mut a), Err(Error::StaleEntity(_))));
}

// sdk-model 2, 8.
fn references_fetch_and_listings(w: &World) {
    let accounts = w.db.repository::<Account>();
    w.db.insert(&Card { id: w.cid.clone(), account: Ref::from(&w.a) }).unwrap();
    let card = w.db.repository::<Card>().get(&w.db.reference::<Card>(w.cid.as_str())).unwrap();
    assert_eq!(card.account, Ref::from(&w.a));
    assert_eq!(accounts.get(&card.account).unwrap().balance.to_string(), "100.00");
    let root = w.db.reference::<Customer>(w.cid.as_str());
    let with = w.db.repository::<Customer>().get_with(&root, &[Customer::ACCOUNTS]).unwrap();
    let numbers: Vec<String> = with.accounts.iter().unwrap().map(|a| a.unwrap().number.clone()).collect();
    assert_eq!(numbers, ["1", "2"]);
    let bare = w.db.repository::<Customer>().get(&root).unwrap();
    assert!(matches!(bare.accounts.iter(), Err(Error::NotLoaded(_))));
    for n in 0..5 {
        w.deposit(&(n + 1).to_string(), &format!("r{n}")).unwrap();
    }
    let listing = w.db.repository::<Posting>().list_of(&w.a);
    assert_eq!(listing.clone().limit(2).page().unwrap().items.len(), 2);
    assert_eq!(w.posting_refs(), ["r0", "r1", "r2", "r3", "r4"]);
    let some = listing.clone().where_(Posting::AMOUNT.ge(dec("2")).and(Posting::AMOUNT.eq(dec("4")).not()));
    let refs = |l: oliviadb::model::Listing<Posting>| -> Vec<String> { l.iter().map(|p| p.unwrap().r#ref.clone()).collect() };
    assert_eq!(refs(some), ["r1", "r2", "r4"]);
    let first = listing.clone().limit(2).page().unwrap();
    assert_eq!((first.has_more, first.one_state), (true, true));
    w.deposit("1", "r9").unwrap();
    let cursor = first.cursor.clone().unwrap();
    let second = listing.clone().limit(2).after(cursor.clone()).page().unwrap();
    assert_eq!(second.items.iter().map(|p| p.r#ref.clone()).collect::<Vec<_>>(), ["r2", "r3"]);
    assert_eq!(refs(listing.clone().descending().limit(2)).first().map(String::as_str), Some("r9"));
    assert_eq!(refs(listing.clone().from("r1").to("r3")), ["r1", "r2", "r3"]);
    assert_eq!(refs(listing.clone().as_of(first.version)), ["r0", "r1", "r2", "r3", "r4"]);
    assert_eq!(refs(listing.clone().snapshot(Snapshot::Required).limit(2)).len(), 6);
    assert!(matches!(listing.clone().descending().after(cursor.clone()).page(), Err(Error::Config(e)) if e.contains("another listing")));
    // a profile without as_of: the later pages are current and say so
    w.faults.refuse_as_of.store(true, Ordering::SeqCst);
    let later = listing.clone().limit(2).after(cursor.clone()).page().unwrap();
    assert!(!later.one_state);
    assert!(listing.clone().snapshot(Snapshot::Required).after(cursor).page().is_err());
    assert!(listing.as_of(first.version).page().is_err());
    w.faults.refuse_as_of.store(false, Ordering::SeqCst);
}

/// A page cursor is of its listing: another parent, node, index, bound, order or condition refuses it, and so
/// does a text that was cut, changed or made up. Nothing is sent: the error is the client's.
fn a_cursor_is_of_its_listing(w: &World) {
    for n in 0..5 {
        w.deposit("1", &format!("c{n}")).unwrap();
    }
    let postings = w.db.repository::<Posting>();
    let listing = postings.list_of(&w.a);
    let cursor = listing.clone().limit(2).page().unwrap().cursor.unwrap();
    listing.clone().limit(3).after(Cursor::new(cursor.to_string())).page().unwrap();
    let accounts = w.db.repository::<Account>();
    let open = accounts.list_by((Account::STATUS, Account::BALANCE), ("open",)).unwrap();
    let of_index = open.clone().limit(1).page().unwrap().cursor.unwrap();
    open.clone().after(of_index.clone()).page().unwrap();
    let closed = accounts.list_by((Account::STATUS, Account::BALANCE), ("closed",)).unwrap();
    let refused = |e: Error| assert!(matches!(e, Error::Config(ref m) if m.contains("not a cursor of this listing")), "{e}");
    refused(postings.list_of(&w.b).after(cursor.clone()).page().err().unwrap());
    for l in [listing.clone().descending(), listing.clone().from("c1"), listing.clone().to("c3"), listing.clone().where_(Posting::AMOUNT.ge(dec("0")))] {
        refused(l.after(cursor.clone()).page().err().unwrap());
    }
    refused(listing.clone().after(of_index.clone()).page().err().unwrap());
    refused(open.after(cursor.clone()).page().err().unwrap());
    refused(closed.after(of_index).page().err().unwrap());
    let text = cursor.to_string();
    let mut made: Vec<String> = (0..text.len()).map(|i| text[..i].to_string()).collect();
    for (i, c) in text.char_indices() {
        made.push(format!("{}{}{}", &text[..i], if c == 'a' { 'b' } else { 'a' }, &text[i + 1..]));
    }
    made.extend([format!("{text}a"), "1:00".into(), "made up".into(), "ol1.WyIiLCIiXQ.0000000000000000".into()]);
    for m in made {
        let e = listing.clone().after(Cursor::new(m)).page().err().unwrap();
        assert_eq!(e.kind(), ErrorKind::InvalidRequest, "{e}");
        refused(e);
    }
}

// sdk-model 7, 8.
fn indexes(w: &World) {
    let customers = w.db.repository::<Customer>();
    let found = customers.find_by(Customer::EMAIL, format!("{}@x", w.cid)).unwrap().unwrap();
    assert_eq!(found.id, w.cid);
    assert!(customers.find_by(Customer::EMAIL, "nobody@x").unwrap().is_none());
    let accounts = w.db.repository::<Account>();
    let open = accounts.list_by((Account::STATUS, Account::BALANCE), ("open",)).unwrap();
    assert!(open.iter().any(|a| a.unwrap().number == "1"));
    let rich: Vec<_> = open.clone().from(dec("100")).iter().map(|a| a.unwrap()).collect();
    assert!(!rich.is_empty() && rich.iter().all(|a| a.balance >= dec("100")));
    assert_eq!(open.clone().where_(Account::BALANCE.gt(dec("1000000"))).iter().count(), 0);
    assert!(matches!(accounts.list_by(Account::NOTE, Some("x".to_string())), Err(Error::Config(e)) if e.contains("no index")));
    assert!(accounts.find_by((Account::STATUS, Account::BALANCE), ("open", dec("1"))).is_err());
    assert!(open.descending().page().is_err());
}

// sdk-model 6 (#630).
fn refusals(w: &World) {
    let accounts = w.db.repository::<Account>();
    let nine = w.db.reference::<Customer>(w.cid.as_str()).child::<Account>("9");
    assert!(matches!(accounts.get(&nine), Err(Error::Refused(r)) if r.kind == RefusalKind::NotFound && r.path.as_deref() == Some(nine.path())));
    assert!(accounts.find(&nine).unwrap().is_none());
    assert!(matches!(w.db.insert(&customer(&w.cid, "other@x")), Err(Error::Refused(r)) if r.kind == RefusalKind::AlreadyExists));
    assert!(matches!(w.db.insert(&customer(&unique(), &format!("{}@x", w.cid))),
        Err(Error::Refused(r)) if r.kind == RefusalKind::UniqueIndex && r.index.as_deref() == Some("customer_by_email")));
    let refused = w.db.run_txn(|tx| -> Result<()> {
        tx.check(&w.a, Account::BALANCE.ge(dec("1000")).not())?;
        tx.check(&w.a, Account::NOTE.is_absent())?;
        tx.check_named(&w.a, Account::BALANCE.ge(dec("1000")), "rich")?;
        Ok(())
    });
    assert!(matches!(refused, Err(Error::Refused(r))
        if r.kind == RefusalKind::Check && r.condition.as_deref() == Some("rich") && r.path.as_deref() == Some(w.a.path())));
}

// sdk-model 1, 5 (#626).
fn ledger(w: &World) {
    w.deposit("20", "d1").unwrap();
    w.deposit("-50", "w1").unwrap();
    w.db.run_txn(|tx| -> Result<()> {
        moved(tx, &w.a, "-70", "t1")?;
        moved(tx, &w.b, "70", "t1")
    })
    .unwrap();
    assert_eq!((w.balance(&w.a), w.balance(&w.b)), ("0.00".to_string(), "70.00".to_string()));
    let refused = w.deposit("-1", "w2");
    assert!(matches!(refused, Err(Error::Refused(r)) if r.kind == RefusalKind::Condition && r.condition.as_deref() == Some("funds")));
    let listed: Vec<(String, String)> =
        w.db.repository::<Posting>().list_of(&w.a).iter().map(|p| p.unwrap()).map(|p| (p.r#ref.clone(), p.amount.to_string())).collect();
    let want = [("d1", "20.00"), ("t1", "-70.00"), ("w1", "-50.00")];
    assert_eq!(listed, want.map(|(a, b)| (a.to_string(), b.to_string())));
    // close and move the balance, on the values read
    w.db.run_txn(|tx| -> Result<()> {
        let mut b = tx.get(&w.b)?;
        moved(tx, &w.a, &b.balance.to_string(), "close")?;
        b.balance = dec("0");
        b.status = "closed".into();
        tx.save(&b)?;
        Ok(())
    })
    .unwrap();
    let b = w.db.repository::<Account>().get(&w.b).unwrap();
    assert_eq!((w.balance(&w.a).as_str(), b.balance.to_string().as_str(), b.status.as_str()), ("70.00", "0.00", "closed"));
}

// sdk-model 5.1.
fn first_read_then_write(w: &World) {
    let r = w.db.run_txn(|tx| -> Result<()> {
        tx.increment(&w.a, Account::BALANCE, dec("1"))?;
        tx.get(&w.b)?;
        Ok(())
    });
    assert!(matches!(r, Err(Error::ReadAfterWrite(_))));
    let r = w.db.run_txn(|tx| -> Result<()> {
        let mut a = tx.get(&w.a)?;
        a.note = Some("x".into());
        tx.save(&a)?;
        a.note = Some("y".into());
        tx.save(&a)?;
        Ok(())
    });
    assert!(matches!(r, Err(Error::DuplicateWrite(_))));
    // a work that goes on after a failed operation does not commit
    let r = w.db.run_txn(|tx| -> Result<()> {
        tx.increment(&w.a, Account::BALANCE, dec("1"))?;
        assert!(tx.get(&w.b).is_err());
        Ok(())
    });
    assert!(r.is_err());
    assert_eq!(w.balance(&w.a), "100.00");
}

// sdk-model 5.4.
fn a_changed_dependency_runs_again(w: &World) {
    let mut runs = 0;
    w.db.run_txn(|tx| -> Result<()> {
        let a = tx.get(&w.a)?;
        runs += 1;
        if runs == 1 {
            w.deposit("1", "other")?;
        }
        tx.set(&w.b, Account::NOTE, Some(a.balance.to_string()))?;
        Ok(())
    })
    .unwrap();
    assert_eq!(runs, 2);
    assert_eq!(w.db.repository::<Account>().get(&w.b).unwrap().note.as_deref(), Some("101.00"));
}

// sdk-model 5.5.
fn a_lost_answer(w: &World) {
    w.faults.lose.store(1, Ordering::SeqCst);
    w.deposit("5", "l1").unwrap();
    assert_eq!(w.balance(&w.a), "105.00");
    w.faults.lose.store(1, Ordering::SeqCst); // the answer of an insert over the node's own route is lost
    let receipt = w.db.insert(&customer(&unique(), &format!("{}-2@x", w.cid))).unwrap();
    assert_eq!((receipt.outcome().unwrap(), receipt.replayed().unwrap()), (Outcome::Inserted, true));
    w.faults.keys.lock().unwrap().clear();
    w.db.insert(&customer(&unique(), &format!("{}-3@x", w.cid))).unwrap();
    let key = w.faults.keys.lock().unwrap()[0].clone();
    let stored = w.db.txn_result(&key).unwrap().unwrap();
    assert_eq!(stored.receipts.iter().map(|r| r.outcome().unwrap()).collect::<Vec<_>>(), [Outcome::Inserted]);
}

fn an_unknown_outcome(w: &World) {
    let mut a = w.db.repository::<Account>().get(&w.a).unwrap();
    a.note = Some("x".into());
    w.faults.lost.lock().unwrap().clear();
    w.faults.lose.store(4, Ordering::SeqCst);
    let Err(Error::OutcomeUnknown { key: Some(key), .. }) = w.db.save(&mut a) else { panic!("the outcome is unknown") };
    let lost = w.faults.lost.lock().unwrap().clone();
    assert!(lost.len() == 4 && lost.iter().all(|b| *b == lost[0]));
    assert!(matches!(w.db.save(&mut a), Err(Error::StaleEntity(_))));
    assert!(w.db.txn_result(&key).unwrap().is_some());
    assert!(w.db.txn_result("never-used").unwrap().is_none());
}

fn a_durable_key(w: &World) {
    let mut runs = 0;
    let key = unique();
    let mut work = |tx: &mut Tx| -> Result<()> {
        runs += 1;
        tx.increment(&w.a, Account::BALANCE, dec("-10"))?;
        Ok(())
    };
    w.db.run_txn_with(TxnOptions::new().key(&key), &mut work).unwrap();
    let again = w.db.run_txn_with(TxnOptions::new().key(&key), &mut work);
    let Err(Error::AlreadyCommitted { result, .. }) = again else { panic!("{again:?}") };
    let seen: Vec<_> = result.receipts.iter().map(|r| (r.outcome().unwrap(), r.replayed().unwrap(), r.address().path().to_string())).collect();
    assert_eq!(seen, [(Outcome::Updated, true, w.a.path().to_string())]);
    assert_eq!((runs, w.balance(&w.a).as_str()), (1, "90.00"));
}

// sdk-model 5.5: a require is stored as an update and keeps its receipt, in the order sent.
fn a_stored_result_has_writes_only(w: &World) {
    let key = unique();
    w.db.run_txn_with(TxnOptions::new().key(&key), |tx| -> Result<()> {
        tx.get(&w.b)?; // the SDK guards it with "unchanged"
        tx.check(&w.a, Account::BALANCE.ge(dec("0")))?;
        moved(tx, &w.a, "1", "s1")
    })
    .unwrap();
    let stored = w.db.txn_result(&key).unwrap().unwrap();
    let outcomes: Vec<_> = stored.receipts.iter().map(|r| r.outcome().unwrap()).collect();
    assert_eq!(outcomes, [Outcome::Updated, Outcome::Inserted, Outcome::Updated]);
}

// sdk-model 2: a projection reads some fields; writing it does not compile (the module's docs).
fn a_projection(w: &World) {
    let at = w.db.reference::<Customer>(w.cid.as_str()).child::<Balance>("1");
    let p = w.db.repository::<Balance>().get(&at).unwrap();
    assert_eq!(p.balance.to_string(), "100.00");
}

type Case = (&'static str, fn(&World));

#[test]
fn the_model_against_a_server() {
    let Some(bin) = model_support::server_bin() else { return };
    let server = ModelServer::start(&bin, "model", &bank().olv().unwrap());
    let cases: [Case; 14] = [
        ("save refreshes", save_refreshes),
        ("two writers", two_writers),
        ("references, fetch and listings", references_fetch_and_listings),
        ("a cursor is of its listing", a_cursor_is_of_its_listing),
        ("indexes", indexes),
        ("refusals", refusals),
        ("the ledger", ledger),
        ("first read, then write", first_read_then_write),
        ("a changed dependency", a_changed_dependency_runs_again),
        ("a lost answer", a_lost_answer),
        ("an unknown outcome", an_unknown_outcome),
        ("a durable key", a_durable_key),
        ("a stored result", a_stored_result_has_writes_only),
        ("a projection", a_projection),
    ];
    let mut failed = vec![];
    for (name, case) in cases {
        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| case(&World::new(&server))));
        if run.is_err() {
            failed.push(name);
        }
    }
    assert!(failed.is_empty(), "failed: {failed:?}");
}
