// SPDX-License-Identifier: Apache-2.0
//! The `tracing` feature (OliviaDB/oliviadb#111): `trace::tracing_hook()` writes one event per
//! request on target `oliviadb` (DEBUG, WARN when it failed) with the path as a template, not the
//! record's key.
#![cfg(feature = "tracing")]

use oliviadb::trace::{tracing_hook, tracing_reconnect_hook, tracing_retry_hook, Protocol, ReconnectEvent, RequestEvent, RetryEvent};
use oliviadb::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Metadata, Subscriber};

type Logged = (Level, String, Vec<(String, String)>);

#[derive(Default)]
struct Seen(Mutex<Vec<Logged>>);

struct Collect(Arc<Seen>);

struct Fields(Vec<(String, String)>);
impl Visit for Fields {
    fn record_debug(&mut self, f: &Field, v: &dyn std::fmt::Debug) {
        self.0.push((f.name().to_string(), format!("{v:?}")));
    }
}

impl Subscriber for Collect {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
    fn event(&self, e: &Event<'_>) {
        let mut f = Fields(vec![]);
        e.record(&mut f);
        self.0 .0.lock().unwrap().push((*e.metadata().level(), e.metadata().target().to_string(), f.0));
    }
}

fn field<'a>(f: &'a [(String, String)], k: &str) -> &'a str {
    f.iter().find(|(n, _)| n == k).map(|(_, v)| v.trim_matches('"')).unwrap_or_else(|| panic!("no field {k} in {f:?}"))
}

#[test]
fn requests_retries_and_reconnects_are_tracing_events_without_keys() {
    let seen = Arc::new(Seen::default());
    tracing::subscriber::with_default(Collect(seen.clone()), || {
        let (req, retry, rec) = (tracing_hook(), tracing_retry_hook(), tracing_reconnect_hook());
        req(&RequestEvent {
            protocol: Protocol::Http,
            method: "GET",
            path: "/v1/aggregates/Customer/C-1042",
            status: 200,
            duration: Duration::from_millis(3),
            traceparent: None,
            error: None,
        });
        let e = Error::io("lost");
        req(&RequestEvent {
            protocol: Protocol::Native,
            method: "TXN",
            path: "/Customer/C-1042",
            status: 0,
            duration: Duration::from_millis(9),
            traceparent: Some("00-a-b-01"),
            error: Some(&e),
        });
        retry(&RetryEvent {
            protocol: Protocol::Http,
            method: "GET",
            path: "/v1/aggregates/Customer/C-1042",
            attempt: 2,
            error: &e,
            wait: Duration::from_millis(200),
        });
        rec(&ReconnectEvent { failures: 1, error: None });
    });
    let ev = seen.0.lock().unwrap().clone();
    assert_eq!(ev.len(), 4);
    assert!(ev.iter().all(|(_, target, _)| target == "oliviadb"));
    assert_eq!(ev[0].0, Level::DEBUG);
    assert_eq!(field(&ev[0].2, "path"), "/v1/aggregates/Customer/{key}", "the template: no key in the event");
    assert_eq!((field(&ev[0].2, "status"), field(&ev[0].2, "method")), ("200", "GET"));
    assert_eq!(ev[1].0, Level::WARN);
    assert_eq!(field(&ev[1].2, "outcome_unknown"), "true");
    assert_eq!(field(&ev[1].2, "traceparent"), "00-a-b-01");
    assert_eq!(field(&ev[2].2, "attempt"), "2");
    assert!(!ev.iter().any(|(_, _, f)| f.iter().any(|(_, v)| v.contains("C-1042"))), "a key leaked: {ev:?}");
    assert_eq!(ev[3].0, Level::INFO);
}
