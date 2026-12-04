// SPDX-License-Identifier: Apache-2.0
//! Change streams (`GET /v1/changes`) and watches (`/v1/watches`): a batch, or a stream of
//! server-sent events that resumes by itself with `Last-Event-ID` after the connection
//! ends (a node stopped or lost the primary role: the stream continues on the node that
//! serves, from the last event delivered).
//!
//! Delivery is at least once: a consumer stores an event's id (the position) after it has
//! processed the record, and drops a change record whose `key` it has seen.

use crate::client::{Client, Req};
use crate::error::{Error, Result};
use crate::sse::{Event, Lines, Parser};
use crate::typed::{enc, Changes, Query};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::Read;

/// Where a change stream starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Since {
    /// The oldest change kept.
    Start,
    /// Changes after now.
    Now,
    /// After this record's position.
    Position(String),
}

impl Since {
    fn text(&self) -> &str {
        match self {
            Since::Start => "start",
            Since::Now => "now",
            Since::Position(p) => p,
        }
    }
}

/// A created watch.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Watch {
    pub id: String,
    #[serde(default)]
    pub uri: Option<String>,
}

/// The events of a stream as they come (a blocking iterator). The connection is opened at
/// the first `next()`; when it ends, it is opened again (on whichever node serves) with
/// `Last-Event-ID` set to the id of the last event delivered. An `Err` item is a failure
/// that the client's retries could not get past; calling `next()` again tries again.
///
/// One thread reads it at a time (`next` takes `&mut self`); it is `Send`: move it to the thread
/// that consumes it.
pub struct EventStream {
    client: Client,
    path: String,
    parser: Parser,
    lines: Lines,
    pending: std::collections::VecDeque<Event>,
    reader: Option<Box<dyn Read + Send>>,
    /// Reconnections since the last event.
    reconnects: u32,
    /// Give up a resume after this many reconnections without an event; `None`: never.
    max_reconnects: Option<u32>,
}

impl EventStream {
    fn new(client: Client, path: String, last_event_id: Option<String>) -> EventStream {
        EventStream {
            client,
            path,
            parser: Parser::new(last_event_id),
            lines: Lines::default(),
            pending: Default::default(),
            reader: None,
            reconnects: 0,
            max_reconnects: Some(10),
        }
    }

    /// The id of the last event delivered (what a resume sends as `Last-Event-ID`).
    pub fn last_event_id(&self) -> Option<&str> {
        self.parser.last_id()
    }

    /// How many reconnections in a row without an event end the iteration with an error
    /// (default 10; `None`: keep trying).
    pub fn max_reconnects(mut self, n: Option<u32>) -> Self {
        self.max_reconnects = n;
        self
    }

    /// Close the connection now (the next `next()` resumes).
    pub fn disconnect(&mut self) {
        self.reader = None;
    }
}

impl Iterator for EventStream {
    type Item = Result<Event>;

    fn next(&mut self) -> Option<Result<Event>> {
        let mut buf = [0u8; 8192];
        loop {
            if let Some(e) = self.pending.pop_front() {
                self.reconnects = 0;
                return Some(Ok(e));
            }
            if self.reader.is_none() {
                if self.max_reconnects.is_some_and(|m| self.reconnects > m) {
                    self.reconnects = 0;
                    return Some(Err(Error::Io(format!("{}: the stream ended {} times without an event", self.path, self.max_reconnects.unwrap_or(0) + 1))));
                }
                // A fresh connection: what was buffered of the old one is not an event.
                self.lines = Lines::default();
                let last = self.parser.last_id().map(String::from);
                self.parser = Parser::new(last.clone());
                match self.client.open_stream(&self.path, last.as_deref()) {
                    Ok(r) => self.reader = Some(r),
                    Err(e) => return Some(Err(e)),
                }
                if self.reconnects > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(100 * u64::from(self.reconnects.min(20))));
                }
                self.reconnects += 1;
            }
            let n = match self.reader.as_mut().unwrap().read(&mut buf) {
                Ok(0) | Err(_) => {
                    self.reader = None;
                    continue;
                }
                Ok(n) => n,
            };
            for l in self.lines.push(&buf[..n]) {
                if let Some(e) = self.parser.line(&l) {
                    self.pending.push_back(e);
                }
            }
        }
    }
}

fn changes_path(paths: &[&str], from: &Since, limit: Option<u32>) -> String {
    let mut q = Query::default();
    for p in paths {
        q.add("path", p);
    }
    q.add("from", from.text());
    if let Some(l) = limit {
        q.add("limit", &l.to_string());
    }
    format!("/v1/changes{}", q.as_str())
}

impl Client {
    /// One batch of the change stream under the paths (layer-1 paths, native-aggregate
    /// paths with `*` for any key, or `MEMORY` alone): the records and the position to
    /// go on from. Records are JSON; for native aggregates
    /// `serde_json::from_value::<typed::Change<F, K>>` types them.
    pub fn changes(&self, paths: &[&str], from: &Since, limit: Option<u32>) -> Result<Changes<Value>> {
        self.call(Req::get(changes_path(paths, from, limit)))
    }

    /// The change stream as server-sent events: each event's `id` is the record's
    /// position, its data the record.
    pub fn change_stream(&self, paths: &[&str], from: &Since) -> EventStream {
        EventStream::new(self.clone(), changes_path(paths, from, None), None)
    }

    /// A watch on memory entities or layer-1 paths.
    pub fn watch(&self, entities: &[&str], paths: &[&str]) -> Result<Watch> {
        let mut b = json!({});
        if !entities.is_empty() {
            b["entities"] = json!(entities);
        }
        if !paths.is_empty() {
            b["paths"] = json!(paths);
        }
        self.call(Req::post("/v1/watches", &b, false))
    }

    /// What a watch has seen so far.
    pub fn watch_read(&self, id: &str) -> Result<Value> {
        self.call(Req::get(format!("/v1/watches/{}", enc(id))))
    }

    /// A watch's events as they come (`last_event_id`: resume after that event).
    pub fn watch_events(&self, id: &str, last_event_id: Option<&str>) -> EventStream {
        EventStream::new(self.clone(), format!("/v1/watches/{}/events", enc(id)), last_event_id.map(String::from))
    }
}
