// SPDX-License-Identifier: Apache-2.0
//! The version 2 handle against a server this test starts (`OLIVIADB_SERVER_BIN`); skipped without it.
//! Every SDK runs the same scenarios against the same schema (`tests/fixtures/v2.olv`). Expected answers
//! are those of spec `native-protocol.md` 4.10 and 4.11.

use oliviadb::dsl::Cmp;
#[allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb interop alongside v2
use oliviadb::dsl::Db as Typed;
use oliviadb::dsl::{month, AnyModel, CanFilter, CanList, CanWatch, ChangeStream, CollPath, Conn, Field, Model, NewNode, Path, Raw, Where};
use oliviadb::v2::db::{Condition, Db, Fields, Guards, IdempotencyKey, NodeKey};
use oliviadb::v2::{Version, WireError};
use oliviadb::{Client, Refusal};
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::process::{Child, Command};

struct Server {
    dir: PathBuf,
    child: Child,
    url: String,
    native: String,
    bin: String,
}

impl Server {
    /// Kills the server and starts it again on the same ports and data.
    fn restart(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.child = start(&self.bin, &self.dir, &self.url).unwrap();
    }
}

/// Start the server of `dir` and wait until it says it listens. A TCP connect proves less: the
/// port may be another process's, taken between our choice of it and the server's bind. `Err` is
/// what a server that ended instead wrote.
fn start(bin: &str, dir: &std::path::Path, url: &str) -> Result<Child, String> {
    let log = dir.join("server.log");
    let out = std::fs::File::create(&log).unwrap();
    let mut child = Command::new(bin).args(["--config", "config.json"]).current_dir(dir).stderr(out).spawn().unwrap();
    let ready = format!("listening on {}", url.trim_start_matches("http://"));
    let t = std::time::Instant::now();
    loop {
        let said = std::fs::read_to_string(&log).unwrap_or_default();
        if said.contains(&ready) {
            return Ok(child);
        }
        if let Some(status) = child.try_wait().unwrap() {
            return Err(format!("the server ended ({status}):\n{said}"));
        }
        assert!(t.elapsed().as_secs() < 60, "the server did not listen:\n{said}");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // a failed test says whether its server was still running, and what it wrote
        if std::thread::panicking() {
            let log = std::fs::read_to_string(self.dir.join("server.log")).unwrap_or_default();
            eprintln!("server ended: {:?}; its log:\n{log}", self.child.try_wait());
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn server(tag: &str) -> Option<Server> {
    let Ok(bin) = std::env::var("OLIVIADB_SERVER_BIN") else {
        assert!(std::env::var("OLIVIADB_REQUIRE_SPAWN").as_deref() != Ok("1"), "OLIVIADB_REQUIRE_SPAWN=1 but OLIVIADB_SERVER_BIN is not set");
        eprintln!("OLIVIADB_SERVER_BIN is not set: v2_live tests are NOT run");
        return None;
    };
    let dir = std::env::temp_dir().join(format!("oliviadb-v2-live-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v2.olv"), dir.join("v2.olv")).unwrap();
    let mut tries = 0;
    // other ports when one was taken between the choice and the server's bind
    let (url, native, child) = loop {
        tries += 1;
        let free = || std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (port, native) = (free(), format!("127.0.0.1:{}", free()));
        // A stream paused for half a second is ended (`stream-paused`), so a scenario meets it.
        let config = json!({"listen": format!("127.0.0.1:{port}"), "native_listen": native, "native_limits": {"credit_timeout_ms": 500},
            "dir": "data", "schema": "v2.olv", "api_keys": [
            // SHA-256 of "sdk-key"
            {"sha256": "cc677751b8441e282621773a9be4622b11cd5bcffce54caabdd19f60e07d556c", "tenant": "sdk", "principal": "sdk-agent", "scopes": ["read", "write"]}]});
        std::fs::write(dir.join("config.json"), config.to_string()).unwrap();
        let url = format!("http://127.0.0.1:{port}");
        match start(&bin, &dir, &url) {
            Ok(child) => break (url, native, child),
            Err(e) if tries < 3 && e.contains("Address already in use") => eprintln!("{e}"),
            Err(e) => panic!("{e}"),
        }
    };
    let s = Server { dir, child, url, native, bin };
    Some(s)
}

fn db(s: &Server) -> Db {
    Db::new(Conn::from(Client::builder([s.url.clone()]).api_key("sdk-key").build().unwrap()))
}

struct Shelf(String);
impl NodeKey for Shelf {
    fn tpath(&self) -> &'static str {
        "Shelf"
    }
    fn to_wire(&self) -> Value {
        json!({ "id": self.0 })
    }
}
impl oliviadb::v2::db::CanInsert for Shelf {}
impl oliviadb::v2::db::CanUpdate for Shelf {}
impl oliviadb::v2::db::CanDelete for Shelf {}
impl oliviadb::v2::db::Draft for Draft {
    type Key = Shelf;
}
impl oliviadb::v2::db::Patch for Draft {
    type Key = Shelf;
}
impl oliviadb::v2::db::Draft for Nick {
    type Key = Shelf;
}
#[derive(Default)]
struct Draft {
    label: Option<&'static str>,
    count: Option<i32>,
    opened: Option<&'static str>,
}
impl Fields for Draft {
    fn to_fields(&self) -> Result<Map<String, Value>, WireError> {
        let mut m = Map::new();
        if let Some(l) = self.label {
            m.insert("label".into(), l.into());
        }
        if let Some(c) = self.count {
            m.insert("count".into(), c.into());
        }
        if let Some(d) = self.opened {
            m.insert("opened".into(), d.into());
        }
        Ok(m)
    }
}
fn cond(name: Option<&str>, field: &str, c: Value) -> Condition {
    let mut m = Map::new();
    m.insert(field.into(), c);
    Condition { name: name.map(String::from), cond: m }
}
fn draft(label: &'static str, count: i32) -> Draft {
    Draft { label: Some(label), count: Some(count), opened: None }
}
fn count(c: i32) -> Draft {
    Draft { label: None, count: Some(c), opened: None }
}
fn node(node: &Value) -> Result<(String, i64), WireError> {
    Ok((node["fields"]["label"].as_str().unwrap_or("").into(), node["fields"]["count"].as_i64().unwrap_or(-1)))
}

struct Mark(String);
impl NodeKey for Mark {
    fn tpath(&self) -> &'static str {
        "Shelf/Mark"
    }
    fn to_wire(&self) -> Value {
        json!({ "id": self.0 })
    }
}
impl oliviadb::v2::db::CanInsert for Mark {}
struct MarkDraft;
impl Fields for MarkDraft {
    fn to_fields(&self) -> Result<Map<String, Value>, WireError> {
        Ok(Map::from_iter([("label".to_string(), "m".into())]))
    }
}
impl oliviadb::v2::db::Draft for MarkDraft {
    type Key = Mark;
}

/// Spec `sdk-dsl.md` 3: a child added after `read` does not refuse the commit;
/// `unchanged_since_aggregate` does.
#[test]
fn read_guards_the_node_and_not_what_is_under_it() {
    let Some(s) = server("under") else { return };
    let db = db(&s);
    let k = Shelf("s9".into());
    db.transaction(|t| t.insert(&draft("a", 1), (&k,))).unwrap();
    let under = |id: &str| {
        db.transaction(|t| t.insert(&MarkDraft, (&k, &Mark(id.into())))).unwrap();
    };

    db.transaction(|t| {
        t.read(node, &[&k])?;
        under("m1");
        Ok(())
    })
    .unwrap();

    let e = db
        .transaction(|t| {
            let v = t.peek(node, &[&k])?;
            t.unchanged_since_aggregate(&[&k], v.version)?;
            under("m2");
            Ok(())
        })
        .unwrap_err();
    assert!(matches!(e.refusal(), Some(Refusal::Stale { .. })), "{e:?}");
}

/// Scenario "conditions" (OliviaDB/oliviadb#321).
#[test]
fn a_refused_condition_is_the_condition_that_was_given() {
    let Some(s) = server("cond") else { return };
    let db = db(&s);
    let k = Shelf("s1".into());
    let first: Version = db.transaction(|t| t.insert(&draft("a", 1), (&k,))).unwrap().version;

    let open = cond(Some("open"), "label", json!("zzz"));
    let other = cond(Some("other"), "label", json!("a"));
    let guards = Guards { where_: vec![other.clone(), open.clone()], ..Default::default() };
    let e = db.transaction(|t| t.update(&count(2), (&k,), &guards)).unwrap_err();
    assert!(e.failed(&open) && !e.failed(&other), "{e:?}");
    assert!(matches!(e.refusal(), Some(Refusal::Condition { name: Some("open"), phase: Some("where"), .. })), "{e:?}");

    // a condition with no name is found the same way; `after` is checked on the written values
    let small = cond(None, "count", json!({ "le": 5 }));
    let guards = Guards { after: vec![small.clone()], ..Default::default() };
    let e = db.transaction(|t| t.update(&count(9), (&k,), &guards)).unwrap_err();
    assert!(e.failed(&small), "{e:?}");
    assert!(matches!(e.refusal(), Some(Refusal::Condition { name: None, phase: Some("after"), .. })), "{e:?}");
    assert_eq!(db.get(node, &[&k]).unwrap(), ("a".to_string(), 1), "a refused write changes nothing");

    // if_version: the node changed since `first`
    db.transaction(|t| t.update(&count(2), (&k,), &Guards::default())).unwrap();
    let e = db.transaction(|t| t.update(&count(3), (&k,), &Guards { if_version: Some(first), ..Default::default() })).unwrap_err();
    assert!(matches!(e.refusal(), Some(Refusal::Stale { .. })), "{e:?}");
    assert!(!e.failed(&open));
}

/// Scenario "keys" (OliviaDB/oliviadb#322).
#[test]
fn a_repeated_key_answers_the_stored_result() {
    let Some(s) = server("keys") else { return };
    let db = db(&s);
    #[derive(Debug)]
    enum Op {
        Post,
    }
    let key = IdempotencyKey::new(Op::Post, "r1");
    assert_eq!(&*key, "post:r1");
    let k = Shelf("s2".into());
    let send = |label: &'static str| {
        db.transaction(|t| {
            t.insert(&draft(label, 1), (&k,))?;
            t.idempotency_key(&key)
        })
    };
    let a = send("a").unwrap();
    assert_eq!(a.replayed, Some(false));
    let b = send("a").unwrap();
    assert_eq!((b.replayed, b.version), (Some(true), a.version));
    let e = send("b").unwrap_err();
    assert!(matches!(e.refusal(), Some(Refusal::IdempotencyConflict)), "{e:?}");
}

/// Scenario "as_of" (OliviaDB/oliviadb#325; spec native-protocol.md 4.10).
#[test]
fn a_read_as_of_a_version_or_a_moment_shows_the_state_then() {
    let Some(s) = server("asof") else { return };
    let db = db(&s);
    let k = Shelf("s3".into());
    let v1 = db.transaction(|t| t.insert(&draft("a", 1), (&k,))).unwrap().version;
    // a moment after the first commit and before the second: the server's clock is this machine's
    std::thread::sleep(std::time::Duration::from_millis(20));
    let between = std::time::SystemTime::now();
    std::thread::sleep(std::time::Duration::from_millis(20));
    db.transaction(|t| t.update(&count(2), (&k,), &Guards::default())).unwrap();
    assert_eq!(db.get_as_of(node, &[&k], v1).unwrap().1, 1);
    assert_eq!(db.get_as_of(node, &[&k], between).unwrap().1, 1);
    assert_eq!(db.get_as_of(node, &[&k], std::time::SystemTime::now()).unwrap().1, 2, "as of now: the newest");
    assert_eq!(db.get(node, &[&k]).unwrap().1, 2);
}

struct Shelves;
struct AnyShelf;
impl Model for AnyShelf {
    const TYPE: &'static str = "Shelf";
    const LAYOUT: &'static str = "sha256:00";
    const FIELDS: &'static [(u32, &'static str, &'static str)] = &[];
    fn decode(_: &Raw) -> oliviadb::Result<Self> {
        Ok(AnyShelf)
    }
    fn to_fields(&self) -> Map<String, Value> {
        Map::new()
    }
}
impl AnyModel for AnyShelf {
    fn from_any(_: &Raw) -> oliviadb::Result<Self> {
        Ok(AnyShelf)
    }
}
struct NewShelf;
impl NewNode for NewShelf {
    fn level(&self) -> Option<String> {
        None
    }
    fn fields(&self) -> Map<String, Value> {
        Map::new()
    }
}
impl CollPath for Shelves {
    type Model = AnyShelf;
    type New = NewShelf;
    fn path(&self) -> Path {
        Path::root("Shelf")
    }
}
impl CanList for Shelves {}
impl CanWatch for Shelves {
    type Change = AnyShelf;
    fn watch_path(&self) -> Path {
        Path::root("Shelf")
    }
}
impl CanFilter for Shelves {
    type Where = Where;
}

/// Scenario "group_by" (OliviaDB/oliviadb#324; spec native-protocol.md 4.6 and 4.7).
#[test]
#[allow(deprecated)] // tests API 1 dsl::Db group_by alongside v2
fn a_listing_is_grouped_by_fields_and_dates_in_one_walk() {
    let Some(s) = server("group") else { return };
    let v2 = db(&s);
    for (id, label, n, opened) in [("g1", "a", 1, "2026-01-10"), ("g2", "a", 2, "2026-01-20"), ("g3", "b", 4, "2026-02-01"), ("g4", "b", 8, "2026-03-01")] {
        let mut d = draft(label, n);
        d.opened = Some(opened);
        v2.transaction(|t| t.insert(&d, (&Shelf(id.into()),))).unwrap();
    }
    let typed = Typed::new(Conn::from(Client::builder([s.url.clone()]).api_key("sdk-key").build().unwrap()));
    let count: Field<AnyShelf, i64> = Field::new("count");
    let opened: Field<AnyShelf, String> = Field::new("opened");
    let show = |g: Vec<oliviadb::dsl::Group<i128>>, key: &str| {
        g.into_iter().map(|g| (g.key[key].as_str().unwrap().to_string(), g.count, g.sum.unwrap())).collect::<Vec<_>>()
    };
    let want = vec![("a".to_string(), 2, 3), ("b".to_string(), 2, 12)];
    // a page of one node: the groups of the pages are merged
    assert_eq!(show(typed.list(Shelves).group_sum(&["label"], count).unwrap(), "label"), want);
    assert_eq!(show(typed.list(Shelves).limit(1).group_sum(&["label"], count).unwrap(), "label"), want);
    let by_month = typed.list(Shelves).group_sum(&[&month(opened)], count).unwrap();
    let want = vec![("2026-01-01".to_string(), 2, 3), ("2026-02-01".to_string(), 1, 4), ("2026-03-01".to_string(), 1, 8)];
    assert_eq!(show(by_month, "month(opened)"), want);
    // two comparisons of one field are a range: 2 <= count < 8
    let range = Where::default().with("count", Cmp::Ge, &2i64).with("count", Cmp::Lt, &8i64);
    let got = typed.list(Shelves).where_(range).group_sum(&["label"], count).unwrap();
    assert_eq!(show(got, "label"), vec![("a".to_string(), 1, 2), ("b".to_string(), 1, 4)]);
}

struct Nick(String);
impl Fields for Nick {
    fn to_fields(&self) -> Result<Map<String, Value>, WireError> {
        Ok(Map::from_iter([("label".to_string(), "l".into()), ("count".into(), 1.into()), ("nick".into(), self.0.as_str().into())]))
    }
}

/// Scenario "chars" (OliviaDB/oliviadb#647; spec schema.md 4.17): the server takes and refuses the texts that
/// `check_limits` takes and refuses (`src/dsl.rs`).
#[test]
fn the_server_counts_a_chars_limit_in_scalar_values() {
    let Some(s) = server("chars") else { return };
    let db = db(&s);
    let (smile, e, thumb) = ("\u{1F600}", "e\u{301}", "\u{1F44D}\u{1F3FD}");
    for (i, ok) in [smile.repeat(4), e.repeat(2), thumb.repeat(2), "abcd".into()].into_iter().enumerate() {
        db.transaction(|t| t.insert(&Nick(ok.clone()), (&Shelf(format!("n{i}")),))).unwrap();
    }
    for bad in [smile.repeat(5), e.repeat(2) + "e", "abcde".into()] {
        let x = db.transaction(|t| t.insert(&Nick(bad.clone()), (&Shelf("no".into()),))).unwrap_err();
        assert_eq!((x.status(), x.field()), (Some(422), Some("nick")), "{bad}: {x:?}");
    }
}

fn label(node: &Value) -> Result<String, WireError> {
    Ok(node["fields"]["label"].as_str().unwrap_or("").to_string())
}

/// Scenario "reads": batch get, lookup, text search, vector search and the single writes (spec
/// native-protocol.md 4, 4.1; the operations of the network API the handle serves).
#[test]
fn the_handle_reads_by_batch_index_and_search_and_writes_one_node() {
    let Some(s) = server("reads") else { return };
    let db = db(&s);
    let keys: Vec<Shelf> = (1..=3).map(|i| Shelf(format!("r{i}"))).collect();
    for (k, (l, n)) in keys.iter().zip([("red apple", 1), ("green pear", 2), ("red pear", 3)]) {
        db.insert(&draft(l, n), (k,)).unwrap();
    }
    db.update(&count(9), (&keys[0],), &Guards::default()).unwrap();

    let gone = Shelf("none".into());
    let batch = db.get_many(node, &[&[&keys[0]], &[&gone], &[&keys[1]]]).unwrap();
    assert_eq!(batch.items[0].value.as_ref().unwrap(), &("red apple".to_string(), 9));
    assert_eq!(batch.items[1].value.as_ref().unwrap_err().status(), Some(404));
    assert_eq!(batch.items[2].path, "Shelf/r2");

    let hits = db.lookup(label, "shelf_by_label", &["red pear"]).unwrap();
    assert_eq!(hits.iter().map(|h| (h.path.as_str(), h.root.as_deref())).collect::<Vec<_>>(), [("Shelf/r3", Some("red pear"))]);

    let found = db.search(label, "Shelf", "apple", Some(5), None).unwrap();
    assert_eq!(found.iter().map(|h| h.value.as_str()).collect::<Vec<_>>(), ["red apple"]);

    // a vector index follows the writes: the answer is complete once it applied the last version
    let nearest = (0..200)
        .find_map(|_| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            db.vector_search(label, "shelf_text", "green pear", Some(1)).ok().filter(|h| !h.is_empty())
        })
        .expect("the vector index did not answer");
    assert_eq!(nearest[0].value, "green pear");

    db.delete((&keys[0],), &Guards::default()).unwrap();
    assert_eq!(db.get(node, &[&keys[0]]).unwrap_err().status(), Some(404));
}

// ---- change streams (spec sdk-dsl.md 8; OliviaDB/oliviadb#333, #354). Every SDK runs these. ----

fn key_of(i: usize) -> String {
    format!("c{i:03}")
}

fn put(db: &Db, i: usize) {
    db.insert(&draft("x", i as i32), (&Shelf(key_of(i)),)).unwrap();
}

/// The next `n` changes' paths.
fn take(s: &mut ChangeStream<AnyShelf>, n: usize, slow: bool) -> Vec<String> {
    (0..n)
        .map(|_| {
            if slow {
                std::thread::sleep(std::time::Duration::from_millis(3));
            }
            s.next().expect("the stream goes on").expect("a change").path
        })
        .collect()
}

fn paths(r: std::ops::Range<usize>) -> Vec<String> {
    r.map(|i| format!("Shelf/{}", key_of(i))).collect()
}

fn conns(s: &Server) -> [(&'static str, Conn); 2] {
    let addr = s.native.clone();
    let native = oliviadb::native::Native::reconnecting(move || oliviadb::native::Native::connect_tcp(&addr, "token", "sdk-key")).unwrap();
    [("http", Conn::from(Client::builder([s.url.clone()]).api_key("sdk-key").build().unwrap())), ("native", Conn::from(native))]
}

/// A slow reader of a fast writer gets every change once, in order; the position reopens after the
/// last one taken; a pause longer than the server waits is resumed; closed streams free their
/// slot.
#[test]
fn a_change_stream_loses_nothing_whatever_the_pace_of_its_reader() {
    for (name, _) in [("http", 0), ("native", 1)] {
        let Some(s) = server(&format!("watch-{name}")) else { return };
        let writer = db(&s);
        let conn = conns(&s).into_iter().find(|c| c.0 == name).unwrap().1;
        let reader = Db::new(conn);
        let open = |from: &str| reader.changes(Shelves).from(from).buffer(4).poll(std::time::Duration::from_millis(20)).stream().unwrap();

        // A write made after the call returned is on the stream.
        let mut st = open("now");
        (0..30).for_each(|i| put(&writer, i));
        assert_eq!(take(&mut st, 10, true), paths(0..10), "{name}");
        let at = st.position().unwrap().to_string();
        drop(st);
        let mut st = open(&at);
        assert_eq!(take(&mut st, 20, false), paths(10..30), "{name}");

        // Longer than credit_timeout_ms (500 ms) without taking: resumed by the SDK.
        (30..40).for_each(|i| put(&writer, i));
        assert_eq!(take(&mut st, 1, false), paths(30..31), "{name}");
        std::thread::sleep(std::time::Duration::from_millis(1500));
        assert_eq!(take(&mut st, 9, false), paths(31..40), "{name}");

        // The server is restarted under the stream.
        let mut s = s;
        s.restart();
        let writer = db(&s);
        (40..45).for_each(|i| put(&writer, i));
        assert_eq!(take(&mut st, 5, false), paths(40..45), "{name}");
        drop(st);

        // More opened and closed than a principal may hold open (8).
        for _ in 0..20 {
            drop(open("now"));
        }
    }
}

/// The same stream from async code: `AsyncDb::changes` over HTTP and over the native protocol on
/// tokio, and `Watch::stream_async`. Dropping it ends it.
#[cfg(feature = "async")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(deprecated)] // tests API 1 dsl::Db / aio::AsyncDb change stream alongside v2
async fn an_async_change_stream_is_the_same_stream() {
    let Some(s) = server("watch-async") else { return };
    let writer = std::sync::Arc::new(db(&s));
    let http = oliviadb::aio::AsyncDb::new(Typed::new(Conn::from(Client::builder([s.url.clone()]).api_key("sdk-key").build().unwrap())));
    let native = oliviadb::native::AsyncNative::connect_tcp(&s.native, "token", "sdk-key").await.unwrap();
    let native = oliviadb::aio::AsyncDb::native(native);
    for (round, a) in [http, native].into_iter().enumerate() {
        let from = {
            // A bounded stream from `now`: the start is fixed when the first item is asked for, so
            // take a position first.
            let w = writer.clone();
            tokio::task::spawn_blocking(move || {
                let s = w.changes(Shelves).stream().unwrap();
                s.position().unwrap().to_string()
            })
            .await
            .unwrap()
        };
        let w = writer.clone();
        tokio::task::spawn_blocking(move || (round * 10..round * 10 + 10).for_each(|i| put(&w, i))).await.unwrap();
        let mut st = a.changes(Shelves, &from);
        let mut got = vec![];
        while got.len() < 10 {
            got.push(st.next().await.expect("goes on").expect("a change").path);
        }
        assert_eq!(got, paths(round * 10..round * 10 + 10), "round {round}");
    }
}

struct Node;
impl oliviadb::dsl::Model for Node {
    const TYPE: &'static str = "Shelf";
    const LAYOUT: &'static str = "";
    const FIELDS: &'static [(u32, &'static str, &'static str)] = &[];
    fn decode(_: &Raw) -> oliviadb::Result<Self> {
        Ok(Node)
    }
    fn to_fields(&self) -> Map<String, Value> {
        Map::new()
    }
}
struct ShelfAt(&'static str);
impl oliviadb::dsl::NodePath for ShelfAt {
    type Model = Node;
    fn path(&self) -> Path {
        Path::root("Shelf").key([self.0])
    }
}
impl oliviadb::dsl::CanGet for ShelfAt {}
impl oliviadb::dsl::CanDelete for ShelfAt {}

/// Spec `sdk-dsl.md` 3 and `schema.md` 6.4 against a server: a node read with `t.read` and changed
/// by someone else before the commit refuses it, the function runs again and commits; the key of a
/// committed transaction answers its stored result, another one nothing.
#[test]
#[allow(deprecated)] // tests API 1 dsl::Db transactions alongside v2
fn a_transaction_checks_what_it_read_and_its_key_is_asked_for_later() {
    let Some(s) = server("txn-read") else { return };
    let writer = db(&s);
    put(&writer, 1);
    put(&writer, 2);
    let typed = Typed::new(Conn::from(Client::builder([s.url.clone()]).api_key("sdk-key").build().unwrap()));
    assert!(typed.txn_result("once").unwrap().is_none());
    let mut runs = 0;
    let w = typed
        .txn_keyed("once", |t| {
            runs += 1;
            t.read(ShelfAt("c001"))?;
            if runs == 1 {
                writer.update(&draft("y", 9), (&Shelf("c001".into()),), &Guards::default()).unwrap();
            }
            t.delete(ShelfAt("c002"))
        })
        .unwrap();
    assert_eq!(runs, 2);
    let stored = typed.txn_result("once").unwrap().expect("the stored result");
    assert_eq!((stored.replayed, stored.version), (Some(true), w.version));
    // A write of one node takes a key too: the repeat answers the first result and writes nothing.
    let addr = s.native.clone();
    let native = oliviadb::native::Native::connect_tcp(&addr, "token", "sdk-key").unwrap();
    let http = Typed::new(Conn::from(Client::builder([s.url.clone()]).api_key("sdk-key").build().unwrap()));
    for (i, typed) in [(3, http), (4, Typed::new(Conn::from(native)))] {
        put(&writer, i);
        let id: &'static str = if i == 3 { "c003" } else { "c004" };
        let key = format!("del-{id}");
        let first = typed.delete(ShelfAt(id)).idempotency_key(key.as_str()).send().unwrap();
        assert_eq!(first.replayed, Some(false), "{id}");
        let again = typed.delete(ShelfAt(id)).idempotency_key(key.as_str()).send().unwrap();
        assert_eq!((again.replayed, again.version), (Some(true), first.version), "{id}");
    }
}
