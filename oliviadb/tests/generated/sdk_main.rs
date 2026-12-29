// SPDX-License-Identifier: Apache-2.0
//! The `sdk` profile of tests/fixtures/sdk.olv through its typed code (`oliviadb schema client`,
//! the `oliviadb::dsl` runtime of this SDK), against the server of tools/test-server.sh.
//! Expected values follow from the writes made here and the API's documented forms (decimals at
//! their scale, twins in insertion order, listings in key order).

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
    let id = std::env::var("OLIVIADB_TAG").unwrap();
    let dec = |s: &str| -> Decimal { s.parse().unwrap() };

    db.insert(Shelf::all(), NewShelf { id: id.clone(), label: "Typed".into(), count: 1 }).send().unwrap();
    let isbn = format!("9{}", &id[1..]);
    db.insert(Shelf::key(&id).books(), NewBook { isbn: isbn.clone(), title: "Generated".into(), price: dec("3.5") }).send().unwrap();
    db.insert(Shelf::key(&id).logs(), NewLog { note: "second".into() }).send().unwrap();
    db.insert(Shelf::key(&id).logs(), NewLog { note: "first".into() }).position(Position::First).send().unwrap();

    let (t, before) = db.get(Shelf::key(&id)).tree().send_versioned().unwrap();
    assert_eq!((t.id.as_str(), t.label.as_str(), t.count), (id.as_str(), "Typed", 1));
    assert_eq!(t.books.len(), 1);
    assert_eq!((t.books[0].isbn.as_str(), t.books[0].price.to_string()), (isbn.as_str(), "3.50".to_string()));
    assert_eq!(t.logs.iter().map(|n| n.note.as_str()).collect::<Vec<_>>(), ["first", "second"]);

    db.update(Shelf::key(&id), ShelfPatch::new().set_count(2)).send().unwrap();
    db.update(Shelf::key(&id).book(&isbn), BookPatch::new().set_price(dec("4"))).send().unwrap();
    let p = db.list(Shelf::key(&id).books()).send().unwrap();
    assert_eq!(p.nodes[0].price.to_string(), "4.00");
    assert_eq!(db.get(Shelf::key(&id)).tree().as_of(before).send().unwrap().count, 1);
    // get_many: one request, one outcome per path in the order asked; a missing path fails alone.
    let many = db.get_many([Shelf::key(&id), Shelf::key("no-such-shelf"), Shelf::key(&id)]).send().unwrap();
    assert_eq!(many.items.len(), 3);
    assert_eq!(many.items[0].node.as_ref().unwrap().count, 2);
    assert_eq!(many.items[1].path, "Shelf/no-such-shelf");
    assert_eq!(many.items[1].node.as_ref().unwrap_err().status(), Some(404));
    assert_eq!(many.items[2].node.as_ref().unwrap().count, 2);
    assert_eq!(many.found().len(), 2);
    let at = db.get_many([Shelf::key(&id)]).as_of(before).send().unwrap();
    assert_eq!(at.items[0].node.as_ref().unwrap().count, 1, "as_of reads every path at that version");

    // #42: a unique lookup keeps the path of the node found, and the record's root.
    let hit = db.lookup(Index::book_by_isbn(&isbn)).send().unwrap().unwrap();
    assert_eq!(hit.path, format!("Shelf/{id}/Book/{isbn}"));
    assert_eq!(hit.root.map(|s| s.id), Some(id.clone()));

    // #32: a model read carries its path; node() addresses it (here a child listed from a tree).
    let book = db.list(Shelf::key(&id).books()).send().unwrap().nodes.remove(0);
    assert_eq!(book.path.as_ref().map(|p| p.as_str()), Some(format!("Shelf/{id}/Book/{isbn}").as_str()));
    db.update(book.node().unwrap(), BookPatch::new().set_price(dec("4"))).send().unwrap();

    // #34: the profile's limit (100) is what a listing without limit asks for; above it is refused
    // before sending.
    assert!(db.list(Shelf::all()).limit(101).send().unwrap_err().to_string().contains("nothing was sent"));
    assert!(db.list(Shelf::all()).send().is_ok());

    // #311: a wildcard below the root is named by a pattern, which is not a key encoded as `%2A`.
    assert_eq!(format!("{:?}", Shelf::any().books().any()), "BookPattern(Path(\"Shelf/*/Book/*\"))");
    assert_eq!(format!("{:?}", Shelf::key("a b").books().any()), "BookPattern(Path(\"Shelf/a%20b/Book/*\"))");

    // This shelf's changes from the stream (from the start of history), as models.
    let ch = db.watch(Shelf::any()).from("start").limit(1000).send().unwrap();
    let mine: Vec<_> = ch.changes.iter().filter(|c| c.path == format!("Shelf/{id}")).collect();
    assert_eq!(mine.iter().map(|c| c.op).collect::<Vec<_>>(), [Op::Insert, Op::Replace]);
    let Some(ShelfChange::Shelf(after)) = &mine[1].after else { panic!("{:?}", mine[1]) };
    assert_eq!(after.count, 2);

    // Two shelves in one transaction (the profile's `txn scope cross`, spec/schema.md 6.2):
    // both written, or neither.
    let other = format!("{}z", &id[..id.len() - 1]);
    db.insert(Shelf::all(), NewShelf { id: other.clone(), label: "Other".into(), count: 10 }).send().unwrap();
    db.txn(|t| {
        t.update(Shelf::key(&id), ShelfPatch::new().set_count(3))?;
        t.update(Shelf::key(&other), ShelfPatch::new().set_count(11))
    })
    .unwrap();
    assert_eq!((db.get(Shelf::key(&id)).send().unwrap().count, db.get(Shelf::key(&other)).send().unwrap().count), (3, 11));
    // The second shelf has no such book (404): the first shelf's change is not made either.
    let e = db
        .txn(|t| {
            t.update(Shelf::key(&id), ShelfPatch::new().set_count(4))?;
            t.update(Shelf::key(&other).book("0000000000000"), BookPatch::new().set_price(dec("1")))
        })
        .unwrap_err();
    assert_eq!(e.status(), Some(404));
    assert_eq!(db.get(Shelf::key(&id)).send().unwrap().count, 3);
    db.delete(Shelf::key(&other)).send().unwrap();

    // #87: a check on field values (not retried), and a bound `add` as the key of a later insert.
    db.txn(|t| t.check(Shelf::key(&id), |w| w.label("Typed".into()))).unwrap();
    let e = db.txn(|t| t.check(Shelf::key(&id), |w| w.count_cmp(Cmp::Ge, 1000))).unwrap_err();
    assert_eq!((e.status(), e.kind()), (Some(412), oliviadb::ErrorKind::PreconditionFailed));
    let mut seq = None;
    let w = db
        .txn(|t| {
            t.check(Shelf::key(&id), |w| w.label("Typed".into()))?;
            let b = t.update_as(Shelf::key(&id), ShelfPatch::new().add_count(1), "s", "count")?;
            t.insert_bound(Shelf::key(&id).entries(), &b, NewEntry { seq: 0, memo: "posted".into() })?;
            seq = Some(b);
            Ok(())
        })
        .unwrap();
    let n = w.value(seq.as_ref().unwrap()).unwrap().as_i64().unwrap();
    // #262: the field as its generated handle, sent as the same operation.
    let mut again = None;
    let w = db
        .txn(|t| {
            again = Some(t.update_as(Shelf::key(&id), ShelfPatch::new().add_count(1), "s", ShelfFields::count())?);
            t.update_as(Shelf::key(&id), ShelfPatch::new().add_count(-1), "back", ShelfFields::count())?;
            Ok(())
        })
        .unwrap();
    assert_eq!(w.value(again.as_ref().unwrap()).unwrap().as_i64(), Some(n + 1));
    assert_eq!(n, 4);
    assert_eq!(db.get(Shelf::key(&id).entry(n)).send().unwrap().memo, "posted");

    // #115: put inserts a node that is not there and updates one that is, and says which.
    let pid = format!("{id}-put");
    let w = db.put(Shelf::all(), NewShelf { id: pid.clone(), label: "P1".into(), count: 5 }).send().unwrap();
    assert_eq!(w.op(), Some("insert"));
    let w = db.put(Shelf::all(), NewShelf { id: pid.clone(), label: "P2".into(), count: 6 }).send().unwrap();
    assert_eq!(w.op(), Some("update"));
    let p = db.get(Shelf::key(&pid)).send().unwrap();
    assert_eq!((p.label.as_str(), p.count), ("P2", 6));
    let w = db.txn(|t| t.put(Shelf::all(), NewShelf { id: pid.clone(), label: "P3".into(), count: 7 })).unwrap();
    assert_eq!(w.ops, vec!["update".to_string()]);
    db.delete(Shelf::key(&pid)).send().unwrap();

    // #117: insert_many sends chunks of inserts, each one transaction (the sdk profile bounds a
    // transaction at 4 records), and tells each node's outcome.
    let many = |k: &str, n: usize| (0..n).map(|i| NewShelf { id: format!("{id}-{k}{i}"), label: "M".into(), count: i as i32 }).collect::<Vec<_>>();
    let r = db.insert_many(Shelf::all(), many("m", 10)).chunk(4).send().unwrap();
    assert!(r.all_inserted(), "{r:?}");
    assert_eq!(db.get(Shelf::key(format!("{id}-m9"))).send().unwrap().count, 9);
    // In order: the second chunk holds a node that is there, so it fails whole and the third is not sent.
    let mut again = many("n", 10);
    again[5] = NewShelf { id: format!("{id}-m3"), label: "dup".into(), count: 0 };
    let r = db.insert_many(Shelf::all(), again).chunk(4).send().unwrap();
    assert_eq!(r.inserted(), 4);
    assert!(matches!(r.items[4], oliviadb::dsl::ItemOutcome::Failed(_)), "{:?}", r.items[4]);
    assert!(matches!(r.items[8], oliviadb::dsl::ItemOutcome::NotSent));
    assert!(db.get(Shelf::key(format!("{id}-n6"))).send().is_err());
    // Concurrent: every chunk is attempted.
    let mut again = many("q", 10);
    again[5] = NewShelf { id: format!("{id}-m3"), label: "dup".into(), count: 0 };
    let r = db.insert_many(Shelf::all(), again).chunk(4).concurrency(3).send().unwrap();
    assert_eq!(r.inserted(), 6);
    assert!(matches!(r.items[5], oliviadb::dsl::ItemOutcome::Failed(_)));
    assert_eq!(db.get(Shelf::key(format!("{id}-q9"))).send().unwrap().count, 9);

    // #104: the iterator reads every page, as one snapshot (an entry inserted after the first
    // page is not in it), and ends after the last.
    for seq in 10..15 {
        db.insert(Shelf::key(&id).entries(), NewEntry { seq, memo: "m".into() }).send().unwrap();
    }
    let mut it = db.list(Shelf::key(&id).entries()).limit(2).iter();
    let first = it.next().unwrap().unwrap();
    db.insert(Shelf::key(&id).entries(), NewEntry { seq: 99, memo: "late".into() }).send().unwrap();
    let rest: Vec<i64> = it.map(|e| e.unwrap().seq).collect();
    assert_eq!((first.seq, rest), (4, vec![10, 11, 12, 13, 14]));
    assert_eq!(db.list(Shelf::key(&id).entries()).limit(2).iter().count(), 7);

    // #118: pages() reads a page per step and each page's `next` is the checkpoint: a walk that
    // stops after two pages (a crash) goes on from the stored `next` and reads each entry once.
    let seqs = |p: &oliviadb::dsl::Page<Entry>| p.nodes.iter().map(|e| e.seq).collect::<Vec<_>>();
    let all: Vec<Vec<i64>> = db.list(Shelf::key(&id).entries()).limit(3).pages().map(|p| seqs(&p.unwrap())).collect();
    assert_eq!(all, vec![vec![4, 10, 11], vec![12, 13, 14], vec![99]]);
    let mut stored = None;
    let mut seen = vec![];
    for page in db.list(Shelf::key(&id).entries()).limit(3).pages().take(2) {
        let page = page.unwrap();
        seen.extend(seqs(&page));
        stored = page.cursor().map(|c| c.as_str().to_string());
    }
    assert_eq!(seen, vec![4, 10, 11, 12, 13, 14]);
    let token = stored.expect("the second page has a next");
    let mut rest = vec![];
    let mut last_next = Some(String::new());
    for page in db.list(Shelf::key(&id).entries()).limit(3).resume(&token).pages() {
        let page = page.unwrap();
        rest.extend(seqs(&page));
        last_next = page.cursor().map(|c| c.as_str().to_string());
    }
    assert_eq!((rest, last_next), (vec![99], None));

    // #114: where over a page of a listing, count, and ranges of an index (all pages followed).
    for (i, m) in ["a", "b", "c"].iter().enumerate() {
        db.insert(Shelf::key(&id).entries(), NewEntry { seq: 200 + i as i64, memo: format!("{id}:{m}") }).send().unwrap();
    }
    for (i, price) in ["1", "2", "3"].iter().enumerate() {
        db.insert(Shelf::key(&id).books(), NewBook { isbn: format!("{isbn}{i}"), title: format!("{id}-t"), price: dec(price) }).send().unwrap();
    }
    let ents = || db.list(Shelf::key(&id).entries());
    assert_eq!(ents().count().unwrap(), 10);
    assert_eq!(ents().where_(EntryWhere::default().memo("m".into())).count().unwrap(), 5);
    let page = ents().where_(EntryWhere::default().memo(format!("{id}:b"))).limit(100).send().unwrap();
    assert_eq!((page.nodes.len(), page.nodes[0].seq, page.cursor()), (1, 201, None));
    // limit is the nodes examined: a page of 2 holds the matches among them, and has a next.
    let page = ents().where_(EntryWhere::default().memo("m".into())).limit(2).send().unwrap();
    assert!(page.nodes.len() <= 2 && page.cursor().is_some());
    let books = db.list(Shelf::key(&id).books());
    assert_eq!(books.where_(BookWhere::default().price_cmp(Cmp::Ge, dec("3"))).count().unwrap(), 2);
    // OliviaDB/oliviadb#114: typed sum, min and max of a field over a listing (native-protocol.md
    // 4.7): exact, the pages combined at one version, none for no value. The expected values are
    // worked out from the nodes themselves (a plain listing), not from the aggregate.
    let all_books = db.list(Shelf::key(&id).books()).limit(100).send().unwrap().nodes;
    let cents: Vec<i128> = all_books.iter().map(|b| b.price.unscaled).collect();
    assert!(all_books.iter().all(|b| b.price.scale == 2) && cents.len() >= 3);
    let bk = || db.list(Shelf::key(&id).books());
    assert_eq!(bk().sum(BookFields::price()).unwrap(), Some(Decimal::checked_new(cents.iter().sum(), 2).unwrap()));
    assert_eq!(bk().min(BookFields::price()).unwrap(), Some(Decimal::checked_new(*cents.iter().min().unwrap(), 2).unwrap()));
    assert_eq!(bk().max(BookFields::price()).unwrap(), Some(Decimal::checked_new(*cents.iter().max().unwrap(), 2).unwrap()));
    // One node examined per request: every page is one request, and the total is the same.
    assert_eq!(bk().limit(1).sum(BookFields::price()).unwrap(), Some(Decimal::checked_new(cents.iter().sum(), 2).unwrap()));
    assert_eq!(bk().limit(1).max(BookFields::price()).unwrap(), Some(Decimal::checked_new(*cents.iter().max().unwrap(), 2).unwrap()));
    let titles: Vec<String> = all_books.iter().map(|b| b.title.clone()).collect();
    assert_eq!(bk().min(BookFields::title()).unwrap(), titles.iter().min().cloned());
    assert_eq!(bk().max(BookFields::title()).unwrap(), titles.iter().max().cloned());
    // Nothing matches: none, not zero.
    let none = bk().where_(BookWhere::default().price_cmp(Cmp::Ge, dec("9999")));
    assert_eq!(none.sum(BookFields::price()).unwrap(), None);
    // An integer field's sum is the wide integer.
    // A listing's `prefix` is the leading key PARTS (Shelf has one part, its id), not a string
    // prefix: `prefix(&id)` lists the shelf with exactly that key, though the shelves `{id}-m0..`
    // and `{id}z` (written above and below, whose ids start with the same text) exist. Were the
    // prefix ignored, the page would be full of other shelves; were it a string prefix, the
    // `{id}-m*` shelves would come too. The sum is worked out from that one shelf's own count.
    let shelves = db.list(Shelf::all()).prefix(&id).limit(100).send().unwrap().nodes;
    assert_eq!(shelves.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), [id.as_str()]);
    assert_eq!(db.list(Shelf::all()).prefix(&id).limit(100).sum(ShelfFields::count()).unwrap(), Some(shelves[0].count as i128));
    // The same shelf by the key of another shelf that shares the text: only that one.
    let m0 = format!("{id}-m0");
    let one = db.list(Shelf::all()).prefix(&m0).limit(100).send().unwrap().nodes;
    assert_eq!(one.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), [m0.as_str()]);
    // A key that does not exist lists nothing, though ids start with it as text.
    let stem = format!("{id}-m");
    assert!(db.list(Shelf::all()).prefix(&stem).limit(100).send().unwrap().nodes.is_empty());
    // A handle built by hand for a field the type lacks is the server's 422 (a masked field's is
    // 403: the core's tests/native_aggregate.rs; the generated code has no handle for either).
    let lacking: Field<Book, String> = Field::new("no_such_field");
    assert_eq!(bk().min(lacking).unwrap_err().status(), Some(422));

    let range = || Index::entry_by_memo_range();
    assert_eq!(db.lookup(range()).prefix(&format!("{id}:")).count().unwrap(), 3);
    let p = db.lookup(range()).prefix(&format!("{id}:")).limit(2).page().unwrap();
    assert_eq!((p.hits.len(), p.next.is_some()), (2, true));
    let p2 = db.lookup(range()).prefix(&format!("{id}:")).limit(2).after(Cursor::next(p.next.as_deref().unwrap())).page().unwrap();
    assert_eq!((p2.hits.len(), p2.next), (1, None));
    let one = db.lookup(range()).from(Cursor::parts(&[format!("{id}:a")])).to(Cursor::parts(&[format!("{id}:a")])).page().unwrap();
    assert_eq!(one.hits.len(), 1);
    let t = format!("{id}-t");
    let by = || db.lookup(Index::book_by_title_price_range(&t));
    assert_eq!(by().page().unwrap().hits.len(), 3);
    assert_eq!(by().from(Cursor::parts(&[dec("2")])).to(Cursor::parts(&[dec("3")])).count().unwrap(), 2);
    let hits = by().from(Cursor::parts(&[dec("2")])).page().unwrap().hits;
    assert_eq!(hits.iter().map(|h| h.root.as_ref().map(|s| s.id.clone())).collect::<Vec<_>>(), vec![Some(id.clone()); 2]);

    // A value above its field's limit is refused before it is sent, with the server's 422
    // (OliviaDB/oliviadb#120): label is string(40), counted in UTF-8 bytes (20 two-byte characters
    // fit, 21 do not).
    let ok = NewShelf { id: format!("{id}z"), label: "\u{e9}".repeat(20), count: 1 };
    ok.validate().unwrap();
    let too_long = NewShelf { id: format!("{id}z"), label: "\u{e9}".repeat(21), count: 1 };
    let e = db.insert(Shelf::all(), too_long).send().unwrap_err();
    assert_eq!((e.status(), e.field()), (Some(422), Some("label")), "{e}");
    assert_eq!(db.get(Shelf::key(format!("{id}z"))).send().unwrap_err().status(), Some(404), "nothing was written");
    let e = db.update(Shelf::key(&id), ShelfPatch::new().set_label("x".repeat(41))).send().unwrap_err();
    assert_eq!((e.status(), e.field()), (Some(422), Some("label")), "{e}");

    // Not found is an error with the status.
    assert_eq!(db.get(Shelf::key("nope-none")).tree().send().unwrap_err().status(), Some(404));
    db.delete(Shelf::key(&id)).send().unwrap();
    assert_eq!(db.get(Shelf::key(&id)).send().unwrap_err().status(), Some(404));

    // OliviaDB/oliviadb#114: a mask never leaks through an aggregate. The sdk profile redacts
    // Vault.secret (tests/fixtures/sdk.olv): a sum of one node would be its value, so the server
    // answers 403 for sum, min and max of it, while the unmasked field of the same listing is
    // summed. The generated code has no handle for a masked field, so the handle is made by hand.
    for (n, (amount, qty, secret)) in [("1.50", 2, "9.99"), ("2.25", 3, "0.01")].into_iter().enumerate() {
        db.insert(Vault::all(), NewVault { id: format!("{id}v{n}"), amount: dec(amount), qty, secret: dec(secret) }).send().unwrap();
    }
    let qty_sum = db.list(Vault::all()).limit(100).sum(VaultFields::qty()).unwrap().unwrap();
    assert!(qty_sum >= 5, "the unmasked field is summed: {qty_sum}");
    let secret = Field::<Vault, Decimal>::new("secret");
    let refused = |what: &str, e: oliviadb::Error| assert_eq!(e.status(), Some(403), "{what}: {e}");
    refused("sum", db.list(Vault::all()).limit(100).sum(secret).unwrap_err());
    refused("min", db.list(Vault::all()).limit(100).min(secret).unwrap_err());
    refused("max", db.list(Vault::all()).limit(100).max(secret).unwrap_err());
    refused("paged sum", db.list(Vault::all()).limit(1).sum(secret).unwrap_err());
    println!("generated client: ok");
}
