// SPDX-License-Identifier: Apache-2.0
//! A committed write whose returned node cannot be read (an enum value the struct does not have) is not
//! a failure of the write: a caller who repeats would make the change twice.
#![cfg(all(feature = "derive", feature = "http"))]

mod model_support;

use model_support::ModelServer;
use oliviadb::model::{Decimal, EntityDb, Outcome, Receipt, TxnOptions};
use oliviadb::schema::{Profile, Schema};
use oliviadb::{Error, Result};

/// The application that knows every state, and whose schema the server has.
mod newer {
    use oliviadb::model::Decimal;

    #[derive(oliviadb::Value, Debug, Clone, Copy, PartialEq)]
    #[allow(clippy::upper_case_acronyms)]
    pub enum Status {
        ACTIVE,
        DORMANT,
    }

    #[derive(oliviadb::Node, Debug)]
    #[olv(aggregate, model)]
    pub struct Ledger {
        #[olv(key, ty = "string(12)")]
        pub id: String,
        #[olv(field, ty = "string(80)")]
        pub owner: String,
        #[olv(field, ty = "decimal(12,2)")]
        pub balance: Decimal,
        #[olv(field)]
        pub status: Status,
    }
}

/// An older build of the application: it has no `DORMANT`.
mod older {
    use oliviadb::model::Decimal;

    #[derive(oliviadb::Value, Debug, Clone, Copy, PartialEq)]
    #[allow(clippy::upper_case_acronyms)]
    pub enum Status {
        ACTIVE,
    }

    #[derive(oliviadb::Node, Debug)]
    #[olv(aggregate, model)]
    pub struct Ledger {
        #[olv(key, ty = "string(12)")]
        pub id: String,
        #[olv(field, ty = "string(80)")]
        pub owner: String,
        #[olv(field, ty = "decimal(12,2)")]
        pub balance: Decimal,
        #[olv(field)]
        pub status: Status,
    }
}

fn dec(s: &str) -> Decimal {
    Decimal::parse(s).unwrap()
}

struct World {
    _server: ModelServer,
    newer: EntityDb,
    older: EntityDb,
}

impl World {
    fn start(bin: &str, name: &str) -> World {
        let mut app = Profile::new("app").service("app");
        for line in ["consistency strong", "idempotency keep 1d", "txn scope cross max 8 records", "get Ledger/{id}", "insert Ledger", "update Ledger/{id}"] {
            app = app.line(line);
        }
        let schema = Schema::new("ledger", 1).node::<newer::Ledger>().profile(app);
        let server = ModelServer::start(bin, name, &schema.olv().unwrap());
        let newer = EntityDb::open(server.client("k-rw"), &Schema::new("ledger", 1).node::<newer::Ledger>()).unwrap();
        let older = EntityDb::open(server.client("k-rw"), &Schema::new("ledger", 1).node::<older::Ledger>()).unwrap();
        World { _server: server, newer, older }
    }

    fn account(&self, id: &str, status: newer::Status) {
        self.newer.insert(&newer::Ledger { id: id.into(), owner: "Ann".into(), balance: dec("100.00"), status }).unwrap();
    }

    fn balance(&self, id: &str) -> Decimal {
        self.newer.repository::<newer::Ledger>().get(&self.newer.reference::<newer::Ledger>(id)).unwrap().balance.clone()
    }

    fn sleeps(&self, id: &str) {
        let at = self.newer.reference::<newer::Ledger>(id);
        let mut a = self.newer.repository::<newer::Ledger>().get(&at).unwrap();
        a.status = newer::Status::DORMANT;
        self.newer.save(&mut a).unwrap();
    }
}

fn says<T: oliviadb::model::Entity>(receipt: &Receipt<T>) {
    let version = receipt.version().unwrap().expect("a version");
    // The error a read of the node gives: a member the enum lacks is a schema mismatch.
    let Err(Error::SchemaMismatch(text)) = receipt.value() else { panic!("the value was read") };
    let start = format!("the change is committed at version {version} and must not be repeated; its returned value cannot be read: ");
    assert!(text.starts_with(&start), "{text}");
}

#[test]
fn a_transaction_that_committed_returns_and_every_receipt_is_filled() {
    let Some(bin) = model_support::server_bin() else { return };
    let w = World::start(&bin, "committed-txn");
    w.account("A1", newer::Status::DORMANT);
    w.account("A2", newer::Status::ACTIVE);
    let first = w.older.reference::<older::Ledger>("A1");
    let second = w.older.reference::<older::Ledger>("A2");
    let (a, b) = w
        .older
        .run_txn(|tx| -> Result<_> {
            Ok((tx.increment(&first, older::Ledger::BALANCE, dec("-30.00"))?, tx.increment(&second, older::Ledger::BALANCE, dec("30.00"))?))
        })
        .unwrap();
    assert_eq!((w.balance("A1"), w.balance("A2")), (dec("70.00"), dec("130.00")));
    assert_eq!(a.outcome().unwrap(), Outcome::Updated);
    assert_eq!(b.outcome().unwrap(), Outcome::Updated);
    assert_eq!(a.version().unwrap(), b.version().unwrap());
    says(&a);
    assert_eq!(b.value().unwrap().expect("returned whole").balance, dec("130.00"));
}

#[test]
fn a_repeat_under_the_callers_key_answers_as_for_a_readable_one() {
    let Some(bin) = model_support::server_bin() else { return };
    let w = World::start(&bin, "committed-key");
    w.account("A1", newer::Status::DORMANT);
    let at = w.older.reference::<older::Ledger>("A1");
    let take = |tx: &mut oliviadb::model::Tx| -> Result<()> {
        tx.increment(&at, older::Ledger::BALANCE, dec("-30.00"))?;
        Ok(())
    };
    w.older.run_txn_with(TxnOptions::new().key("k-1"), take).unwrap();
    let Err(Error::AlreadyCommitted { result, .. }) = w.older.run_txn_with(TxnOptions::new().key("k-1"), take) else { panic!("not the stored result") };
    let Err(Error::SchemaMismatch(text)) = result.receipts[0].value_as::<older::Ledger>() else { panic!("the value was read") };
    assert!(text.starts_with("the change is committed"), "{text}");
    assert!(w.older.txn_result("k-1").unwrap().is_some());
    assert_eq!(w.balance("A1"), dec("70.00"));
}

#[test]
fn a_save_outside_a_transaction_returns_and_the_value_is_stale() {
    let Some(bin) = model_support::server_bin() else { return };
    let w = World::start(&bin, "committed-save");
    w.account("A1", newer::Status::ACTIVE);
    let at = w.older.reference::<older::Ledger>("A1");
    let mut loaded = w.older.repository::<older::Ledger>().get(&at).unwrap();
    // The newer application writes another field after the read: a save by field still applies.
    w.sleeps("A1");
    loaded.balance = dec("70.00");
    let receipt = w.older.save_by_field(&mut loaded).unwrap();
    assert_eq!(receipt.outcome().unwrap(), Outcome::Updated);
    says(&receipt);
    assert!(matches!(w.older.save_by_field(&mut loaded), Err(Error::StaleEntity(_))));
    assert_eq!(w.balance("A1"), dec("70.00"));
    // Reads are unchanged.
    assert!(matches!(w.older.repository::<older::Ledger>().get(&at), Err(Error::SchemaMismatch(_))));
}
