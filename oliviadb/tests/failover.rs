// SPDX-License-Identifier: Apache-2.0
//! The retry contract and node failover against stub nodes (plain HTTP/1.1 written here),
//! so that each answer of the contract can be given on purpose. The expected behaviour is
//! the network API's contract (core repository `docs/network-api.md`, "Errors" and
//! "High availability"; `oliviadb-api.openapi.json`, the problem schema's `retryable` and
//! `version`):
//! * `retryable: true` (429, 503, REMEMBER's 504) means not done: sent again, at once to the
//!   primary a 503 names (`oliviadb-primary`), else after `Retry-After`;
//! * a 504 `outcome-unknown` (`retryable: false`) and every other answer are not resent;
//! * the change stream resumes with `Last-Event-ID` (`id:` is the position).

use oliviadb::{AggPath, Client, Error, Since, Transport, Version};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
}

impl Seen {
    fn header(&self, k: &str) -> Option<&str> {
        self.headers.iter().find(|(h, _)| h == k).map(|(_, v)| v.as_str())
    }
}

enum Act {
    /// status, extra headers, body
    Answer(u16, Vec<(&'static str, String)>, String),
    /// Read the request, close without answering.
    Drop,
    /// An event stream: these chunks, then the connection closes.
    Events(Vec<String>),
}

type Handler = Box<dyn Fn(usize, &Seen) -> Act + Send + Sync>;

struct Stub {
    url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Stub {
    fn start(h: impl Fn(usize, &Seen) -> Act + Send + Sync + 'static) -> Stub {
        Stub::with_features("", h)
    }

    /// [`Stub::start`] of a server whose capabilities name `features` (a JSON list's content).
    fn with_features(features: &'static str, h: impl Fn(usize, &Seen) -> Act + Send + Sync + 'static) -> Stub {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(vec![]));
        let (s2, h): (_, Arc<Handler>) = (seen.clone(), Arc::new(Box::new(h)));
        std::thread::spawn(move || {
            for c in l.incoming() {
                let Ok(c) = c else { continue };
                let (s3, h2) = (s2.clone(), h.clone());
                std::thread::spawn(move || serve(c, features, &s3, &h2));
            }
        });
        Stub { url, seen }
    }

    fn count(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

fn serve(c: TcpStream, features: &str, seen: &Mutex<Vec<Seen>>, h: &Handler) {
    let mut r = BufReader::new(c.try_clone().unwrap());
    let mut w = c;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let mut it = line.split_whitespace();
        let (method, path) = (it.next().unwrap_or("").to_string(), it.next().unwrap_or("").to_string());
        let mut headers = vec![];
        let mut len = 0usize;
        loop {
            let mut l = String::new();
            r.read_line(&mut l).unwrap();
            let l = l.trim_end();
            if l.is_empty() {
                break;
            }
            let (k, v) = l.split_once(':').unwrap();
            let (k, v) = (k.trim().to_ascii_lowercase(), v.trim().to_string());
            if k == "content-length" {
                len = v.parse().unwrap();
            }
            headers.push((k, v));
        }
        let mut body = vec![0; len];
        r.read_exact(&mut body).unwrap();
        // Asked once before the first write (tests/txn_id.rs): not one of the requests counted.
        if path == "/v1/capabilities" {
            let b = format!(r#"{{"features":[{features}],"limits":{{}}}}"#);
            let _ = w.write_all(format!("HTTP/1.1 200 X\r\ncontent-length: {}\r\ncontent-type: application/json\r\n\r\n{b}", b.len()).as_bytes());
            continue;
        }
        let s = Seen { method, path, headers };
        let n = {
            let mut g = seen.lock().unwrap();
            g.push(s.clone());
            g.len() - 1
        };
        match h(n, &s) {
            Act::Answer(st, extra, b) => {
                let mut head = format!("HTTP/1.1 {st} X\r\ncontent-length: {}\r\ncontent-type: application/json\r\n", b.len());
                for (k, v) in extra {
                    head.push_str(&format!("{k}: {v}\r\n"));
                }
                let _ = w.write_all(format!("{head}\r\n{b}").as_bytes());
            }
            Act::Drop => return,
            Act::Events(chunks) => {
                let _ = w.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n");
                for c in chunks {
                    let _ = w.write_all(c.as_bytes());
                    let _ = w.flush();
                    std::thread::sleep(Duration::from_millis(20));
                }
                return;
            }
        }
    }
}

fn problem(status: u16, kind: &str, retryable: bool) -> String {
    format!(r#"{{"type":"https://olivia-db.com/problems/{kind}","title":"t","status":{status},"detail":"d","retryable":{retryable}}}"#)
}

fn ok_node() -> String {
    r#"{"path":"Shelf/s1","key":{"id":"s1"},"fields":{"label":"x"},"layout":"sha256:0","version":5}"#.into()
}

fn client(nodes: &[&str]) -> Client {
    Client::builder(nodes.iter().copied()).api_key("k").retries(2).retry_for(Duration::ZERO).max_retry_wait(Duration::from_millis(200)).build().unwrap()
}

/// A URL where nothing listens (a port bound and released).
fn dead_url() -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let a = l.local_addr().unwrap();
    drop(l);
    format!("http://{a}")
}

#[test]
fn a_standby_names_the_primary_and_the_request_goes_there() {
    let b = Stub::start(|_, _| Act::Answer(200, vec![], ok_node()));
    let bu = b.url.clone();
    let a = Stub::start(move |_, _| Act::Answer(503, vec![("retry-after", "1".into()), ("oliviadb-primary", bu.clone())], problem(503, "unavailable", true)));
    let c = client(&[&a.url, &b.url]);
    let t = std::time::Instant::now();
    let n = c.agg_get(&AggPath::new("Shelf").key(["s1"]), None).unwrap();
    assert_eq!((n.fields["label"].as_str(), n.version), (Some("x"), Some(Version(5))));
    assert_eq!((a.count(), b.count()), (1, 1));
    // Moving to the named primary does not wait for Retry-After.
    assert!(t.elapsed() < Duration::from_millis(900), "{:?}", t.elapsed());
    assert_eq!(c.current_node(), b.url);
    // The next request goes to the primary directly.
    c.agg_get(&AggPath::new("Shelf").key(["s1"]), None).unwrap();
    assert_eq!((a.count(), b.count()), (1, 2));
    assert_eq!(b.seen()[0].header("authorization"), Some("Token k"));
}

#[test]
fn a_node_that_is_down_is_passed_over() {
    let b = Stub::start(|_, _| Act::Answer(200, vec![], ok_node()));
    let c = client(&[&dead_url(), &b.url]);
    c.agg_get(&AggPath::new("Shelf").key(["s1"]), None).unwrap();
    assert_eq!(b.count(), 1);
    // A write that was not sent anywhere is safe to send to the next node too.
    let w = Stub::start(|_, _| Act::Answer(201, vec![], r#"{"path":"Shelf/s2","version":6}"#.into()));
    let c = client(&[&dead_url(), &w.url]);
    assert_eq!(c.agg_insert(&AggPath::new("Shelf").key(["s2"]), serde_json::json!({"label": "y"}), None).unwrap().version, Version(6));
}

#[test]
fn outcome_unknown_is_not_sent_again() {
    let a = Stub::start(|_, _| {
        Act::Answer(
            504,
            vec![],
            r#"{"type":"https://olivia-db.com/problems/outcome-unknown","title":"outcome unknown","status":504,"detail":"committed, not confirmed","retryable":false,"version":"9007199254740993"}"#.into(),
        )
    });
    let b = Stub::start(|_, _| Act::Answer(200, vec![], "{}".into()));
    let c = client(&[&a.url, &b.url]);
    let e = c.agg_update(&AggPath::new("Shelf").key(["s1"]), serde_json::json!({"count": 1})).unwrap_err();
    assert!(e.outcome_unknown() && !e.retryable(), "{e}");
    assert_eq!(e.status(), Some(504));
    // 2^53 + 1 as the server sends it beyond 2^53 - 1: a decimal string, exact.
    assert_eq!(e.problem().unwrap().version, Some(Version(9_007_199_254_740_993)));
    assert_eq!((a.count(), b.count()), (1, 0));
}

#[test]
fn other_refusals_are_not_sent_again() {
    for (st, kind) in [(409, "conflict"), (412, "not-yet-visible"), (422, "invalid-request"), (403, "forbidden"), (404, "not-found")] {
        let a = Stub::start(move |_, _| Act::Answer(st, vec![], problem(st, kind, false)));
        let c = client(&[&a.url]);
        let e = c.txn(&[]).unwrap_err();
        assert_eq!((e.status(), e.problem().unwrap().short_kind(), a.count()), (Some(st), kind, 1));
    }
}

#[test]
fn retryable_answers_are_sent_again_after_retry_after() {
    // 429 (quota), then done: the same node after Retry-After (0 here).
    let a = Stub::start(|n, _| {
        if n == 0 {
            Act::Answer(429, vec![("retry-after", "0".into())], problem(429, "too-many-requests", true))
        } else {
            Act::Answer(200, vec![], r#"{"results":[],"version":3,"attempts":1}"#.into())
        }
    });
    let c = client(&[&a.url]);
    assert_eq!(c.txn(&[]).unwrap().version, Version(3));
    assert_eq!(a.count(), 2);
    // REMEMBER's 504 is retryable (the step id makes it idempotent): sent again, with the
    // same Idempotency-Key.
    let r = Stub::start(|n, _| {
        if n == 0 {
            Act::Answer(504, vec![("retry-after", "0".into())], problem(504, "outcome-unknown", true))
        } else {
            Act::Answer(200, vec![], r#"{"wts":"9007199254740993"}"#.into())
        }
    });
    let c = client(&[&r.url]);
    let v = c.remember(&oliviadb::memory::Remember { thread: "t".into(), text: "x".into(), step_id: "s-1".into(), ..Default::default() }).unwrap();
    assert_eq!(v["wts"], "9007199254740993");
    let seen = r.seen();
    assert_eq!(seen.len(), 2);
    assert!(seen.iter().all(|s| s.header("idempotency-key") == Some("s-1")));
}

#[test]
fn retries_end_after_the_budget() {
    let a = Stub::start(|_, _| Act::Answer(503, vec![("retry-after", "0".into())], problem(503, "unavailable", true)));
    let b = Stub::start(|_, _| Act::Answer(503, vec![("retry-after", "0".into())], problem(503, "unavailable", true)));
    let c = client(&[&a.url, &b.url]);
    let e = c.agg_get(&AggPath::new("Shelf").key(["s1"]), None).unwrap_err();
    assert_eq!((e.status(), e.retryable()), (Some(503), true));
    // retries(2) per node, two nodes: the first try and four more.
    assert_eq!(a.count() + b.count(), 5);
}

#[test]
fn a_connection_lost_after_sending_a_write_is_outcome_unknown() {
    let a = Stub::start(|_, _| Act::Drop);
    let c = client(&[&a.url]);
    let e = c.agg_delete(&AggPath::new("Shelf").key(["s1"])).unwrap_err();
    assert!(matches!(e, Error::Io(_)) && e.outcome_unknown(), "{e:?}");
    assert_eq!(a.count(), 1);
    // A read is sent again.
    let r = Stub::start(|n, _| if n == 0 { Act::Drop } else { Act::Answer(200, vec![], ok_node()) });
    let c = client(&[&r.url]);
    c.agg_get(&AggPath::new("Shelf").key(["s1"]), None).unwrap();
    assert_eq!(r.count(), 2);
}

#[test]
fn the_change_stream_resumes_with_last_event_id_on_the_other_node() {
    // Node a streams two records and ends (it stopped serving); node b refuses a stream
    // without the position, then gives the record after it.
    let rec = |p: &str| format!("id: {p}\nevent: change\ndata: {{\"key\":\"k{p}\",\"position\":\"{p}\"}}\n\n");
    let (r1, r2, r3) = (rec("agg_1"), rec("agg_2"), rec("agg_3"));
    let b = Stub::start(move |_, s| match s.header("last-event-id") {
        Some("agg_2") => Act::Events(vec![": keep-alive\n\n".into(), r3.clone()]),
        _ => Act::Answer(400, vec![], problem(400, "bad", false)),
    });
    let bu = b.url.clone();
    let a = Stub::start(move |n, _| {
        if n == 0 {
            // Split inside a record: the client joins the chunks.
            let (x, y) = r2.split_at(9);
            Act::Events(vec![r1.clone(), x.to_string(), y.to_string()])
        } else {
            Act::Answer(503, vec![("oliviadb-primary", bu.clone())], problem(503, "unavailable", true))
        }
    });
    let c = client(&[&a.url, &b.url]);
    let mut s = c.change_stream(&["Shelf/*"], &Since::Start);
    let got: Vec<_> = (0..3).map(|_| s.next().unwrap().unwrap()).collect();
    assert_eq!(got.iter().map(|e| e.id.clone().unwrap()).collect::<Vec<_>>(), ["agg_1", "agg_2", "agg_3"]);
    assert_eq!(got[2].json::<serde_json::Value>().unwrap()["key"], "kagg_3");
    assert_eq!(s.last_event_id(), Some("agg_3"));
    let first = &a.seen()[0];
    assert_eq!((first.method.as_str(), first.path.as_str()), ("GET", "/v1/changes?path=Shelf%2F%2A&from=start"));
    assert_eq!(first.header("accept"), Some("text/event-stream"));
    assert_eq!(first.header("last-event-id"), None);
    assert_eq!(b.seen().last().unwrap().header("last-event-id"), Some("agg_2"));
}

#[test]
fn remember_with_a_step_id_is_sent_again_after_a_lost_connection_and_without_one_it_is_not() {
    // OliviaDB/oliviadb#39: after a request was sent and no answer came, only reads and
    // REMEMBER with a step id (the Idempotency-Key makes it replay, not write twice) are sent
    // again; every other write ends as outcome unknown.
    let r = Stub::start(|n, _| if n == 0 { Act::Drop } else { Act::Answer(200, vec![], r#"{"wts":"1"}"#.into()) });
    let c = client(&[&r.url]);
    let rem = |step: &str| oliviadb::memory::Remember { thread: "t".into(), text: "x".into(), step_id: step.into(), ..Default::default() };
    assert_eq!(c.remember(&rem("s-1")).unwrap()["wts"], "1");
    let seen = r.seen();
    assert_eq!(seen.len(), 2);
    assert!(seen.iter().all(|s| s.header("idempotency-key") == Some("s-1")));
    let r = Stub::start(|_, _| Act::Drop);
    let c = client(&[&r.url]);
    let e = c.remember(&rem("")).unwrap_err();
    assert!(e.outcome_unknown(), "{e:?}");
    assert_eq!(r.count(), 1);
    // The transaction and a patch are never sent again.
    let e = c.txn(&[]).unwrap_err();
    assert!(e.outcome_unknown() && matches!(e, Error::Io(_)), "{e:?}");
    assert_eq!(r.count(), 2);
}

#[test]
fn refusals_have_a_kind_and_their_problem_members() {
    // Issue 28's neighbours in the Java client: the cases a caller handles apart, and the members
    // the problem carries (index, existing, grant, limit, field, target).
    use oliviadb::ErrorKind;
    let body = |st: u16, kind: &str| {
        format!(
            r#"{{"type":"https://olivia-db.com/problems/{kind}","title":"t","status":{st},"detail":"d","retryable":false,"index":"by_name","existing":"Shelf/s1","grant":"g1","limit":50,"field":"label","target":"Customer/C1"}}"#
        )
    };
    for (st, kind, want) in [
        (404, "not-found", ErrorKind::NotFound),
        (409, "conflict", ErrorKind::Conflict),
        (412, "precondition-failed", ErrorKind::PreconditionFailed),
        (403, "forbidden", ErrorKind::Forbidden),
        (401, "unauthenticated", ErrorKind::Unauthenticated),
        (413, "txn-too-large", ErrorKind::TooLarge),
        (422, "invalid-request", ErrorKind::InvalidRequest),
        (504, "outcome-unknown", ErrorKind::OutcomeUnknown),
    ] {
        let b = body(st, kind);
        let a = Stub::start(move |_, _| Act::Answer(st, vec![], b.clone()));
        let c = client(&[&a.url]);
        let e = c.txn(&[]).unwrap_err();
        assert_eq!(e.kind(), want, "{st}");
        assert_eq!(
            (e.index(), e.existing(), e.grant(), e.limit(), e.field(), e.target()),
            (Some("by_name"), Some("Shelf/s1"), Some("g1"), Some(50), Some("label"), Some("Customer/C1")),
            "{st}"
        );
    }
    let a = Stub::start(|_, _| Act::Answer(404, vec![], problem(404, "not-found", false)));
    let e = client(&[&a.url]).txn(&[]).unwrap_err();
    assert!(e.is_not_found() && !e.is_conflict() && e.index().is_none() && e.limit().is_none());
    // The operation a refusal came from and why (spec native-protocol.md 4.11): `op_index`, `reason`.
    let a = Stub::start(|_, _| {
        Act::Answer(409, vec![], r#"{"type":"https://olivia-db.com/problems/conflict","status":409,"detail":"d","op_index":2,"reason":"unique-index"}"#.into())
    });
    let e = client(&[&a.url]).txn(&[]).unwrap_err();
    assert_eq!((e.op_index(), e.reason()), (Some(2), Some("unique-index")), "{e:?}");
    let a = Stub::start(|_, _| {
        Act::Answer(409, vec![], r#"{"type":"https://olivia-db.com/problems/conflict","status":409,"detail":"d","op_index":-1,"reason":7}"#.into())
    });
    let e = client(&[&a.url]).txn(&[]).unwrap_err();
    assert!(e.is_conflict() && e.op_index().is_none() && e.reason().is_none(), "{e:?}");
    // A member of another type does not make the problem unreadable.
    let a = Stub::start(|_, _| {
        Act::Answer(409, vec![], r#"{"type":"https://olivia-db.com/problems/conflict","status":409,"detail":"d","limit":{"x":1},"index":5}"#.into())
    });
    let e = client(&[&a.url]).txn(&[]).unwrap_err();
    assert!(e.is_conflict() && e.limit().is_none() && e.index().is_none(), "{e:?}");
    assert_eq!(e.problem().unwrap().detail, "d");
}

/// OliviaDB/oliviadb#158: the retry budget is a time as well as a count. A failover takes seconds
/// (5.7 s measured with the server's defaults): the node that is promoted answers 503 until then,
/// and a client with the default count (3 rounds) gave up before it did. Here the promotion
/// takes 2.5 s and the first node is down.
#[test]
fn the_retry_budget_covers_the_time_a_failover_takes() {
    let t0 = std::time::Instant::now();
    let promoted = Stub::start(move |_, _| {
        if t0.elapsed() < Duration::from_millis(2500) {
            Act::Answer(503, vec![("retry-after", "1".into())], problem(503, "unavailable", true))
        } else {
            Act::Answer(200, vec![], ok_node())
        }
    });
    let nodes = [dead_url(), promoted.url.clone()];
    // The count alone (1 round of the 2 nodes) gives up first.
    let count_only = Client::builder(nodes.iter().map(String::as_str)).api_key("k").retries(1).retry_for(Duration::ZERO).build().unwrap();
    assert!(count_only.agg_get(&AggPath::new("Shelf").key(["s1"]), None).is_err());
    // The default time budget goes on until the promoted node answers.
    let c = Client::builder(nodes.iter().map(String::as_str)).api_key("k").retries(1).build().unwrap();
    let n = c.agg_get(&AggPath::new("Shelf").key(["s1"]), None).unwrap();
    assert_eq!(n.version, Some(Version(5)));
    assert!(t0.elapsed() >= Duration::from_millis(2400), "{:?}", t0.elapsed());
}

// OliviaDB/oliviadb#111: `on_retry` hears each time the client sends a request again, with the
// attempt that failed, why, and the wait; the call itself is still one `on_request` event.
#[test]
fn the_retry_hook_hears_each_resend_and_the_request_hook_hears_one_call() {
    use std::sync::{Arc, Mutex};
    let a = Stub::start(|n, _| {
        if n < 2 {
            Act::Answer(503, vec![("retry-after", "0".into())], problem(503, "unavailable", true))
        } else {
            Act::Answer(200, vec![], r#"{"results":[],"version":3,"attempts":1}"#.into())
        }
    });
    type Seen = Arc<Mutex<Vec<(usize, Option<u16>, String)>>>;
    let retries: Seen = Default::default();
    let calls: Arc<Mutex<usize>> = Default::default();
    let (r2, c2) = (retries.clone(), calls.clone());
    let c = Client::builder([a.url.as_str()])
        .api_key("k")
        .retries(5)
        .retry_for(Duration::ZERO)
        .max_retry_wait(Duration::from_millis(50))
        .on_retry(move |e| r2.lock().unwrap().push((e.attempt, e.error.status(), e.path.to_string())))
        .on_request(move |_| *c2.lock().unwrap() += 1)
        .build()
        .unwrap();
    assert_eq!(c.txn(&[]).unwrap().version, Version(3));
    assert_eq!(a.count(), 3);
    let r = retries.lock().unwrap().clone();
    assert_eq!(r.iter().map(|x| (x.0, x.1)).collect::<Vec<_>>(), [(1, Some(503)), (2, Some(503))]);
    assert!(r.iter().all(|x| x.2.contains("/v1/txn")), "{r:?}");
    assert_eq!(*calls.lock().unwrap(), 1, "the retries of one call are one request event");
}

// OliviaDB/oliviadb#319: a 429's `Retry-After` is whole seconds, at least 1; `retry-after-ms` is the
// exact wait (network-api.md, "Problem documents"), which the client sleeps.
#[test]
fn a_429_waits_the_exact_retry_after_ms() {
    use std::sync::{Arc, Mutex};
    let a = Stub::start(|n, _| {
        if n < 2 {
            Act::Answer(429, vec![("retry-after", "1".into()), ("retry-after-ms", "30".into())], problem(429, "rate-limited", true))
        } else {
            Act::Answer(200, vec![], r#"{"results":[],"version":3,"attempts":1}"#.into())
        }
    });
    let waits: Arc<Mutex<Vec<Duration>>> = Default::default();
    let w2 = waits.clone();
    let c = Client::builder([a.url.as_str()])
        .api_key("k")
        .retries(5)
        .retry_for(Duration::ZERO)
        .max_retry_wait(Duration::from_millis(500))
        .on_retry(move |e| w2.lock().unwrap().push(e.wait))
        .build()
        .unwrap();
    let t0 = std::time::Instant::now();
    assert_eq!(c.txn(&[]).unwrap().version, Version(3));
    assert_eq!(*waits.lock().unwrap(), [Duration::from_millis(30), Duration::from_millis(30)]);
    assert!(t0.elapsed() < Duration::from_millis(450), "slept the Retry-After second");
}

/// The `POST` routes of the API description that change something.
const WRITES: &[&str] = &[
    "/v1/feedback/",
    "/v1/memories/",
    "/v3/memories/add/",
    "/mcp",
    "/v1/admin/aggregates/erase",
    "/v1/admin/aggregates:erase",
    "/v1/admin/bulk/load",
    "/v1/admin/confirmations/{nonce}",
    "/v1/admin/memory/aliases",
    "/v1/admin/memory/aliases/remove",
    "/v1/admin/memory/index/purge",
    "/v1/admin/reorg",
    "/v1/admin/subjects/erase",
    "/v1/admin/subjects:erase",
    "/v1/aggregates/{path}",
    "/v1/memory/attributes",
    "/v1/memory/consolidate",
    "/v1/memory/episodes/retract",
    "/v1/memory/facts",
    "/v1/memory/facts/retract",
    "/v1/memory/feedback",
    "/v1/memory/remember",
    "/v1/proposals",
    "/v1/proposals/{id}/approve",
    "/v1/proposals/{id}/reject",
    "/v1/proposals/{id}/withdraw",
    "/v1/state/append",
    "/v1/state/delete",
    "/v1/state/put",
    "/v1/state/update",
    "/v1/swarm/claim",
    "/v1/swarm/heartbeat",
    "/v1/swarm/release",
    "/v1/txn",
    "/v1/watches",
];

const READS: &[&str] = &[
    "/v1/admin/subjects/export",
    "/v1/aggregates:batch-get",
    "/v1/aggregates:batchGet",
    "/v1/data/recall",
    "/v1/memory/episodes/list",
    "/v1/memory/expand",
    "/v1/memory/export",
    "/v1/memory/facts/list",
    "/v1/memory/query",
    "/v1/memory/read",
    "/v1/memory/recall",
    "/v1/memory/search",
    "/v1/search/Customer",
    "/v1/state/get",
    "/v1/state/get_many",
    "/v1/state/list",
    "/v1/state/namespaces",
    "/v1/state/search",
    "/v1/vector-search/doc_vec",
];

/// `{name}` in a route template replaced with a value.
fn concrete(template: &str) -> String {
    template.split('/').map(|s| if s.starts_with('{') { "x" } else { s }).collect::<Vec<_>>().join("/")
}

#[test]
fn a_read_sent_as_post_that_got_no_answer_is_sent_again() {
    // OliviaDB/oliviadb#969: through the generic transport (the typed queries, generated
    // clients) a `POST` that only reads is sent again like a `GET`.
    for path in READS.iter().copied().chain(["/v1/memory/search?x=1"]) {
        let r = Stub::start(|n, _| if n == 0 { Act::Drop } else { Act::Answer(200, vec![], "{}".into()) });
        let c = client(&[&r.url]);
        let (status, _) = c.send("POST", path, Some("{}")).unwrap_or_else(|e| panic!("{path}: {e}"));
        assert_eq!((status, r.count()), (200, 2), "{path}");
        let down = Stub::start(|_, _| Act::Drop);
        let e = client(&[&down.url]).send("POST", path, Some("{}")).unwrap_err();
        assert!(!e.outcome_unknown() && e.retryable(), "{path}: {e:?}");
    }
    // A `GET` alike.
    let down = Stub::start(|_, _| Act::Drop);
    let e = client(&[&down.url]).send("GET", "/v1/openapi.json", None).unwrap_err();
    assert!(!e.outcome_unknown() && e.retryable(), "{e:?}");
    for template in WRITES {
        let path = concrete(template);
        let (a, b) = (Stub::start(|_, _| Act::Drop), Stub::start(|_, _| Act::Answer(200, vec![], "{}".into())));
        let e = client(&[&a.url, &b.url]).send("POST", &path, Some("{}")).unwrap_err();
        assert!(e.outcome_unknown(), "{path}: {e:?}");
        assert_eq!((a.count(), b.count()), (1, 0), "{path}");
    }
}

#[test]
fn every_post_route_of_the_server_is_a_read_or_a_write() {
    let (Ok(url), Ok(key)) = (std::env::var("OLIVIADB_SERVER_URL"), std::env::var("OLIVIADB_API_KEY")) else {
        assert!(std::env::var("OLIVIADB_REQUIRE_SERVER").as_deref() != Ok("1"), "OLIVIADB_REQUIRE_SERVER=1 but OLIVIADB_SERVER_URL is not set");
        eprintln!("skipped: no server (OLIVIADB_SERVER_URL)");
        return;
    };
    let mut b = Client::builder([url.as_str()]).api_key(&key);
    if let Ok(ca) = std::env::var("OLIVIADB_CA_FILE") {
        b = b.ca_file(ca).unwrap();
    }
    let c = b.build().unwrap();
    let (status, doc) = c.send("GET", "/v1/openapi.json", None).unwrap();
    assert_eq!(status, 200, "{doc}");
    let doc: serde_json::Value = serde_json::from_str(&doc).unwrap();
    for (template, item) in doc["paths"].as_object().unwrap() {
        if item.get("post").is_some() {
            let read = oliviadb::is_read("POST", &concrete(template));
            assert_ne!(read, WRITES.contains(&template.as_str()), "{template}: a read in is_read or a write here, never both");
        }
    }
}

#[test]
fn the_reads_of_api_2_are_sent_again() {
    // OliviaDB/oliviadb#969 for the typed reads of API 2 (get, batch get, lookup, find, outcome).
    use oliviadb::v2::db::{Db, NodeKey};
    use oliviadb::v2::{Find, WireError};
    struct Customer;
    impl NodeKey for Customer {
        fn tpath(&self) -> &'static str {
            "Customer"
        }
        fn to_wire(&self) -> serde_json::Value {
            serde_json::json!({"id": "1"})
        }
    }
    fn read(v: &serde_json::Value) -> Result<(), WireError> {
        v.as_object().map(|_| ()).ok_or_else(|| WireError("node".into()))
    }
    type Call = fn(&Db) -> Option<oliviadb::Error>;
    let calls: [(&str, Call); 6] = [
        ("get", |db| db.get(read, &[&Customer]).err()),
        ("get_versioned", |db| db.get_versioned(read, &[&Customer]).err()),
        ("get_many", |db| db.get_many(read, &[&[&Customer]]).err()),
        ("lookup", |db| db.lookup(read, "by_id", &["1"]).err()),
        ("find", |db| db.find(&Find::new("Customer", &["id"], vec!["1".into()], read), None, None).err()),
        ("outcome", |db| db.outcome("h").err()),
    ];
    for (name, call) in calls {
        let r = Stub::with_features(r#""txn.id""#, |n, _| if n == 0 { Act::Drop } else { Act::Answer(200, vec![], "{}".into()) });
        // The stand-in answer has no members of the real one: only how it was asked counts.
        let e = call(&Db::new(client(&[&r.url])));
        assert!(!e.is_some_and(|e| e.outcome_unknown()), "{name}");
        assert_eq!(r.count(), 2, "{name}");
    }
}

/// OliviaDB/oliviadb#1011.
#[test]
fn the_mem0_searches_and_listings_are_reads_and_the_adds_are_not() {
    for p in ["/v3/memories/search/", "/v2/memories/search/", "/v3/memories/?page=2", "/v2/memories/"] {
        assert!(oliviadb::is_read("POST", p), "{p}");
    }
    for p in ["/v3/memories/add/", "/v1/memories/"] {
        assert!(!oliviadb::is_read("POST", p), "{p}");
    }
}
