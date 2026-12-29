// SPDX-License-Identifier: Apache-2.0
//! `*_if_version`: write only if the node was not written since a version the caller read earlier
//! (the `ETag` of a former request). The expected values follow from `native-protocol.md` 4.11 and
//! from the writes each test makes.
#![cfg(all(feature = "derive", feature = "http"))]

mod model_support;

use model_support::{server_bin, ModelServer};
use oliviadb::model::{Address, EntityDb, Loaded, TxnOptions, Version};
use oliviadb::native::Native;
use oliviadb::schema::{Profile, Schema};
use oliviadb::{Error, Result};

#[derive(oliviadb::Node, Debug, Clone)]
#[olv(aggregate, model)]
struct Member {
    #[olv(key, ty = "string(40)")]
    id: String,
    #[olv(field, ty = "string(20)")]
    name: String,
}

fn schema() -> Schema {
    let mut profile = Profile::new("app").service("app");
    for line in ["idempotency keep 1d", "txn scope cross max 8 records", "get Member/{id}", "insert Member", "update Member/{id}", "delete Member/{id}"] {
        profile = profile.line(line);
    }
    Schema::new("ifv", 1).node::<Member>().profile(profile)
}

#[derive(Debug, Clone, Copy)]
enum How {
    Save,
    Update,
    Delete,
    DeleteLoaded,
}
const EVERY: [How; 4] = [How::Save, How::Update, How::Delete, How::DeleteLoaded];

struct World<'a> {
    db: &'a EntityDb,
    id: String,
    at: Address<Member>,
    /// What a first request shows and hands out as its `ETag`.
    etag: Version,
}

impl<'a> World<'a> {
    fn new(db: &'a EntityDb, id: String) -> Self {
        let at = db.reference::<Member>(id.as_str());
        db.insert(&Member { id: id.clone(), name: "Ada".into() }).unwrap();
        let shown = db.repository::<Member>().get(&at).unwrap().version().unwrap().to_string();
        World { db, id, at, etag: Version::parse(&shown).unwrap() }
    }
    fn load(&self) -> Loaded<Member> {
        self.db.repository::<Member>().get(&self.at).unwrap()
    }
    fn other_writes_the_node(&self) {
        let mut member = self.load();
        member.name.push('!');
        self.db.save(&mut member).unwrap();
    }
    fn write(&self, how: How, since: Version) -> Result<()> {
        let db = self.db;
        match how {
            How::Save => {
                let mut member = self.load();
                member.name = "Grace".into();
                db.save_if_version(&mut member, since).map(drop)
            }
            How::Update => {
                let member = self.load();
                db.update_if_version(&member, &Member { id: self.id.clone(), name: "Grace".into() }, since).map(drop)
            }
            How::Delete => db.delete_if_version(&self.at, since).map(drop),
            How::DeleteLoaded => db.delete_if_version(&self.load(), since).map(drop),
        }
    }
    fn rename(&self, since: Version, runs: &mut u32, between: &dyn Fn()) -> Result<()> {
        self.db.run_txn(|tx| {
            *runs += 1;
            let mut member = tx.get(&self.at)?;
            if *runs == 1 {
                between();
            }
            member.name = "Grace".into();
            tx.save_if_version(&member, since)?;
            Ok::<(), Error>(())
        })
    }
}

fn concurrent(outcome: Result<()>) -> u16 {
    match outcome {
        Err(Error::ConcurrentUpdate(p)) => p.status,
        other => panic!("not a concurrent update: {other:?}"),
    }
}

#[test]
fn a_write_with_the_version_an_earlier_read_showed() {
    let Some(bin) = server_bin() else { return };
    let server = ModelServer::start(&bin, "ifv", &schema().olv().unwrap());
    every_case(&EntityDb::open(server.client("k-rw"), &schema()).unwrap());
}

#[test]
fn over_the_native_protocol() {
    let Some(bin) = server_bin() else { return };
    let server = ModelServer::start(&bin, "ifv-native", &schema().olv().unwrap());
    every_case(&EntityDb::open(Native::connect_tcp(&server.native, "token", "k-rw").unwrap(), &schema()).unwrap());
}

/// The `*_async` names on tokio.
#[cfg(feature = "async")]
#[test]
fn on_tokio() {
    use oliviadb::dsl::AsyncConn;
    use oliviadb::native::AsyncNative;
    let Some(bin) = server_bin() else { return };
    let server = ModelServer::start(&bin, "ifv-tokio", &schema().olv().unwrap());
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async move {
        let native = AsyncNative::connect_tcp(&server.native, "token", "k-rw").await.unwrap();
        let db = EntityDb::open_async(AsyncConn::new(native), &schema()).await.unwrap();
        let at = db.reference::<Member>("a1");
        db.insert_async(&Member { id: "a1".into(), name: "Ada".into() }).await.unwrap();
        let repository = db.repository::<Member>();
        let etag = repository.get_async(&at).await.unwrap().version().unwrap();
        let mut member = repository.get_async(&at).await.unwrap();
        member.name = "Grace".into();
        db.save_if_version_async(&mut member, etag).await.unwrap();
        let stale = |outcome: Result<()>| assert!(matches!(outcome, Err(Error::ConcurrentUpdate(_))), "{outcome:?}");
        let mut member = repository.get_async(&at).await.unwrap();
        member.name = "Lin".into();
        stale(db.save_if_version_async(&mut member, etag).await.map(drop));
        stale(db.update_if_version_async(&member, &Member { id: "a1".into(), name: "Lin".into() }, etag).await.map(drop));
        stale(db.delete_if_version_async(&at, etag).await.map(drop));
        let now = repository.get_async(&at).await.unwrap().version().unwrap();
        db.delete_if_version_async(&at, now).await.unwrap();
    });
}

fn every_case(db: &EntityDb) {
    let mut n = 0;
    let mut world = || {
        n += 1;
        World::new(db, format!("m{n}"))
    };

    for how in EVERY {
        // A write of another node does not refuse.
        let w = world();
        world();
        w.write(how, w.etag).unwrap_or_else(|e| panic!("{how:?}: {e}"));

        // A write of the node in between does.
        let w = world();
        w.other_writes_the_node();
        assert_eq!(concurrent(w.write(how, w.etag)), 412, "{how:?}");
        assert_eq!(w.load().name, "Ada!");

        // A version older than the server keeps is refused.
        let w = world();
        assert_eq!(concurrent(w.write(how, Version::parse("1").unwrap())), 410, "{how:?}");
        assert_eq!(w.load().name, "Ada");

        // Deleted and made again.
        let w = world();
        db.delete(&w.at).unwrap();
        db.insert(&Member { id: w.id.clone(), name: "Ada".into() }).unwrap();
        assert_eq!(concurrent(w.write(how, w.etag)), 412, "{how:?}");
    }

    // A save that changes nothing is checked too.
    let w = world();
    db.save_if_version(&mut w.load(), w.etag).unwrap();
    w.other_writes_the_node();
    concurrent(db.save_if_version(&mut w.load(), w.etag).map(drop));

    // A retried transaction keeps the caller's version.
    let w = world();
    let other = world();
    let mut runs = 0;
    db.run_txn(|tx| {
        runs += 1;
        tx.get(&other.at)?;
        let mut member = tx.get(&w.at)?;
        if runs == 1 {
            // A node the run read, not the one the version guards.
            other.other_writes_the_node();
        }
        member.name = "Grace".into();
        tx.save_if_version(&member, w.etag)?;
        Ok::<(), Error>(())
    })
    .unwrap();
    assert_eq!((runs, w.load().name.as_str()), (2, "Grace"));

    // A run the version refuses is not repeated.
    let w = world();
    w.other_writes_the_node();
    let mut runs = 0;
    concurrent(w.rename(w.etag, &mut runs, &|| {}));
    assert_eq!(runs, 1);
    // Written while the first run was under way: the second run reads it and is still refused.
    let since = w.load().version().unwrap();
    runs = 0;
    concurrent(w.rename(since, &mut runs, &|| w.other_writes_the_node()));
    assert_eq!((runs, w.load().name.as_str()), (2, "Ada!!"));

    // A transaction that only checks, and a delete in one.
    let w = world();
    let check = |since: Version| {
        db.run_txn(|tx| {
            let member = tx.get(&w.at)?;
            tx.save_if_version(&member, since)?;
            Ok::<(), Error>(())
        })
    };
    check(w.etag).unwrap();
    w.other_writes_the_node();
    concurrent(check(w.etag));
    let remove = |since: Version| {
        db.run_txn(|tx| {
            tx.delete_if_version(&w.at, since)?;
            Ok::<(), Error>(())
        })
    };
    concurrent(remove(w.etag));
    remove(w.load().version().unwrap()).unwrap();

    // The same key again is already committed.
    let w = world();
    let mut runs = 0;
    let mut keyed = || {
        db.run_txn_with(TxnOptions::new().key("same"), |tx| {
            runs += 1;
            let mut member = tx.get(&w.at)?;
            member.name = "Grace".into();
            tx.save_if_version(&member, w.etag)?;
            Ok::<(), Error>(())
        })
    };
    keyed().unwrap();
    assert!(matches!(keyed(), Err(Error::AlreadyCommitted { .. })));
    assert_eq!(runs, 1);

    // Two saves of one object in one transaction.
    let w = world();
    let twice = db.run_txn(|tx| {
        let mut member = tx.get(&w.at)?;
        member.name = "Grace".into();
        tx.save_if_version(&member, w.etag)?;
        tx.save_if_version(&member, w.etag)?;
        Ok::<(), Error>(())
    });
    assert!(matches!(twice, Err(Error::DuplicateWrite(_))), "{twice:?}");
    assert_eq!(w.load().name, "Ada");
}
