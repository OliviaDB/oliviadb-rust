// SPDX-License-Identifier: Apache-2.0
//! The model over the native protocol, blocking and on tokio (spec sdk-model.md 1, 11): the same
//! names, `*_async` on tokio. There is no catalog route: a type is checked at its first decoded node.
#![cfg(all(feature = "derive", feature = "http"))]

mod model_support;

use model_support::ModelServer;
use oliviadb::model::{Children, Decimal, EntityDb};
use oliviadb::native::Native;
use oliviadb::schema::{Profile, Schema};
use oliviadb::{Error, Result};

#[derive(oliviadb::Node, Debug)]
#[olv(aggregate, model, condition(funds = "after balance >= 0"))]
struct Account {
    #[olv(key, ty = "string(12)")]
    number: String,
    #[olv(field, ty = "decimal(12,2)")]
    balance: Decimal,
    #[olv(children)]
    postings: Children<Posting>,
}

#[derive(oliviadb::Node, Debug)]
#[olv(child, parent = Account, unique, model)]
struct Posting {
    #[olv(key, ty = "string(36)")]
    name: String,
    #[olv(field, ty = "decimal(12,2)")]
    amount: Decimal,
}

/// The same node, with a field of another type than the deployed one.
mod wrong {
    #[derive(oliviadb::Node, Debug)]
    #[olv(aggregate, model)]
    pub struct Account {
        #[olv(key, ty = "string(12)")]
        pub number: String,
        #[olv(field, ty = "string(12)")]
        pub balance: String,
    }
}

fn bank() -> Schema {
    let mut app = Profile::new("app").service("app");
    for line in [
        "consistency strong",
        "idempotency keep 1d",
        "get Account/{number}/**",
        "list Account limit 100",
        "list Account/{number}/Posting limit 100",
        "insert Account",
        "insert Account/{number}/Posting",
        "update Account/{number}",
    ] {
        app = app.line(line);
    }
    Schema::new("bank", 1).node::<Account>().node::<Posting>().profile(app)
}

fn dec(s: &str) -> Decimal {
    Decimal::parse(s).unwrap()
}

fn account(number: &str) -> Account {
    Account { number: number.into(), balance: dec("10"), postings: Default::default() }
}

#[test]
fn over_the_native_protocol() {
    let Some(bin) = model_support::server_bin() else { return };
    let server = ModelServer::start(&bin, "native", &bank().olv().unwrap());
    let db = EntityDb::open(Native::connect_tcp(&server.native, "token", "k-rw").unwrap(), &bank()).unwrap();
    let at = db.reference::<Account>("A-1");
    db.insert(&account("A-1")).unwrap();
    db.run_txn(|tx| -> Result<()> {
        tx.increment(&at, Account::BALANCE, dec("-4"))?;
        tx.require(&at, Account::FUNDS)?;
        tx.insert_under(&at, &Posting { name: "p1".into(), amount: dec("-4") })?;
        Ok(())
    })
    .unwrap();
    let a = db.repository::<Account>().get_with(&at, &[Account::POSTINGS]).unwrap();
    assert_eq!(a.balance.to_string(), "6.00");
    assert_eq!(a.postings.iter().unwrap().map(|p| p.unwrap().amount.to_string()).collect::<Vec<_>>(), ["-4.00"]);
    assert_eq!(db.repository::<Account>().list().iter().count(), 1);
    let other = Schema::new("bank", 1).node::<wrong::Account>();
    let bad = EntityDb::open(Native::connect_tcp(&server.native, "token", "k-rw").unwrap(), &other).unwrap();
    let r = bad.repository::<wrong::Account>().get(&bad.reference::<wrong::Account>("A-1"));
    assert!(matches!(&r, Err(Error::SchemaMismatch(e)) if e.contains("balance")), "{r:?}");
}

#[cfg(feature = "async")]
#[test]
fn on_tokio() {
    use oliviadb::dsl::AsyncConn;
    use oliviadb::model::TxnOptions;
    use oliviadb::native::AsyncNative;
    let Some(bin) = model_support::server_bin() else { return };
    let server = ModelServer::start(&bin, "tokio", &bank().olv().unwrap());
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let address = server.native.clone();
    rt.block_on(async move {
        let n = AsyncNative::connect_tcp(&address, "token", "k-rw").await.unwrap();
        let db = EntityDb::open_async(AsyncConn::new(n), &bank()).await.unwrap();
        // the futures are Send: a server framework spawns them
        tokio::spawn(async move {
            let at = db.reference::<Account>("A-2");
            db.insert_async(&account("A-2")).await.unwrap();
            let mut a = db.repository::<Account>().get_async(&at).await.unwrap();
            a.balance = dec("20");
            db.save_async(&mut a).await.unwrap();
            db.run_txn_async(TxnOptions::new(), |mut tx| {
                let at = at.clone();
                async move {
                    let a = tx.get_async(&at).await?;
                    tx.insert_under(&at, &Posting { name: "p1".into(), amount: a.balance.clone() })?;
                    Ok::<_, Error>(())
                }
            })
            .await
            .unwrap();
            // OliviaDB/oliviadb#107: a handle kept beyond its run takes no more, also while the commit is
            // on its way. `join!` polls the run first; it gives way when it waits for the answer, and the
            // other branch then holds the handle of a run whose writes are already taken.
            let (tx_out, tx_in) = tokio::sync::oneshot::channel();
            let mut tx_out = Some(tx_out);
            let run = db.run_txn_async(TxnOptions::new(), |mut tx| {
                let at = at.clone();
                let out = tx_out.take();
                async move {
                    tx.insert_under(&at, &Posting { name: "p2".into(), amount: dec("1") })?;
                    if let Some(out) = out {
                        let _ = out.send(tx);
                    }
                    Ok::<_, Error>(())
                }
            });
            let late = async {
                let mut tx = tx_in.await.expect("the run gave its handle away");
                tx.insert_under(&at, &Posting { name: "late".into(), amount: dec("1") }).map(drop)
            };
            let (ran, late) = tokio::join!(run, late);
            ran.unwrap();
            assert_eq!(late.unwrap_err().to_string(), "configuration: this transaction has ended");
            let with = db.repository::<Account>().get_with_async(&at, &[Account::POSTINGS]).await.unwrap();
            assert!(with.postings.iter().is_ok());
            let page = db.repository::<Posting>().list_of(&at).page_async().await.unwrap();
            assert_eq!(page.items.iter().map(|p| p.amount.to_string()).collect::<Vec<_>>(), ["20.00", "1.00"]);
        })
        .await
        .unwrap();
    });
}
