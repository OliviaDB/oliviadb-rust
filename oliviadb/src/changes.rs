// SPDX-License-Identifier: Apache-2.0
//! Change streams (`GET /v1/changes`) and watches (`/v1/watches`): a batch, or a stream of
//! server-sent events that resumes by itself with `Last-Event-ID` after the connection
//! ends (a node stopped or lost the primary role: the stream continues on the node that
//! serves, from the last event delivered).
//!
//! Delivery is at least once: a consumer stores an event's id (the position) after it has
//! processed the record, and drops a change record whose `key` it has seen.

use crate::client::{Client, Req};
use crate::error::{Error, Problem, Result};
use crate::sse::{Event, Lines, Parser};
use crate::typed::{enc, Changes, Query};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::Read;

/// Where a change stream starts.
///
/// ```no_run
/// use oliviadb::{Client, Since};
///
/// # fn run(client: &Client) -> oliviadb::Result<()> {
/// let mut stream = client.change_stream(&["Customer"], &Since::Now);
/// if let Some(ev) = stream.next() {
///     let ev = ev?;
///     println!("{:?}", ev.id);
/// }
/// # Ok(()) }
/// ```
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
    /// Server-assigned watch identifier.
    pub id: String,
    /// Optional SSE stream URI returned by the server for this watch.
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
    /// An error that opening again cannot help ended the stream: nothing more comes.
    over: bool,
    /// The position the server fixed as the start (the `started` event), when it said.
    start: Option<String>,
}

/// How long [`Client::change_stream_started`] waits for the `started` event of a server that
/// may be too old to send one (it sends nothing until the first change).
pub const STARTED_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// A stream body read on a thread, so that the wait for the first event has a limit.
struct ChanReader {
    rx: std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>,
    cur: Vec<u8>,
    pos: usize,
}

impl Read for ChanReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.cur.len() {
            match self.rx.recv() {
                Ok(Ok(c)) => {
                    self.cur = c;
                    self.pos = 0;
                }
                Ok(Err(e)) => return Err(e),
                Err(_) => return Ok(0),
            }
        }
        let n = out.len().min(self.cur.len() - self.pos);
        out[..n].copy_from_slice(&self.cur[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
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
            over: false,
            start: None,
        }
    }

    /// The position the stream starts after, fixed by the server before it answered (the
    /// `started` event; see [`Client::change_stream_started`]). `None`: the server did not say.
    pub fn start_position(&self) -> Option<&str> {
        self.start.as_deref()
    }

    /// Whether the server confirmed the start.
    pub fn start_confirmed(&self) -> bool {
        self.start.is_some()
    }

    /// Opens the stream and waits up to `wait` for its first event; `started` is taken as the
    /// start position and not delivered.
    fn wait_started(&mut self, wait: std::time::Duration) -> Result<()> {
        let mut r = self.client.open_stream(&self.path, None)?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut b = [0u8; 8192];
            loop {
                match r.read(&mut b) {
                    Ok(0) => {
                        let _ = tx.send(Ok(vec![]));
                        break;
                    }
                    Ok(n) => {
                        if tx.send(Ok(b[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        break;
                    }
                }
            }
        });
        let deadline = std::time::Instant::now() + wait;
        loop {
            if let Some(e) = self.pending.front() {
                if e.kind == "started" {
                    let e = self.pending.pop_front().unwrap();
                    self.start = Some(e.json::<Value>()?["position"].as_str().unwrap_or_default().to_string());
                }
                break;
            }
            match rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
                Ok(Ok(c)) if !c.is_empty() => {
                    for l in self.lines.push(&c) {
                        if let Some(e) = self.parser.line(&l) {
                            self.pending.push_back(e);
                        }
                    }
                }
                _ => break,
            }
        }
        self.reader = Some(Box::new(ChanReader { rx, cur: vec![], pos: 0 }));
        Ok(())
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
        if self.over {
            return None;
        }
        let mut buf = [0u8; 8192];
        loop {
            if let Some(e) = self.pending.pop_front() {
                if e.kind == "started" {
                    // A resumed stream says it again; the start is the first one's.
                    continue;
                }
                if e.kind == "error" {
                    // The server ends the stream with its problem (a drain at SIGTERM, a lost
                    // credential): it is not a change. A retryable one is resumed like a dropped
                    // connection, after the last event.
                    self.reader = None;
                    self.pending.clear();
                    let status = e.json::<Value>().ok().and_then(|v| v["status"].as_u64()).unwrap_or(503);
                    let error = Error::Api(Problem::from_response(status as u16, &e.data));
                    if error.retryable() {
                        continue;
                    }
                    // Not to be resumed: the stream is over.
                    self.over = true;
                    return Some(Err(error));
                }
                self.reconnects = 0;
                return Some(Ok(e));
            }
            if self.reader.is_none() {
                if self.max_reconnects.is_some_and(|m| self.reconnects > m) {
                    self.reconnects = 0;
                    return Some(Err(Error::io(format!("{}: the stream ended {} times without an event", self.path, self.max_reconnects.unwrap_or(0) + 1))));
                }
                // A fresh connection: what was buffered of the old one is not an event.
                self.lines = Lines::default();
                // Before the first event, the start the server fixed: not a later "now".
                let last = self.parser.last_id().map(String::from).or_else(|| self.start.clone().filter(|p| !p.is_empty()));
                self.parser = Parser::new(last.clone());
                match self.client.open_stream(&self.path, last.as_deref()) {
                    Ok(r) => self.reader = Some(r),
                    Err(e) => {
                        self.over = !e.retryable() && !matches!(e, Error::Io(_));
                        return Some(Err(e));
                    }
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

    /// As [`Client::change_stream`], and returns when the server has fixed the stream's start
    /// (its `started` event), so a write made after this returns is on the stream; the start is
    /// [`EventStream::start_position`]. A server that sends no `started` event (older than the
    /// acknowledgement) sends nothing until the first change: after [`STARTED_WAIT`] the stream is
    /// returned with the start unconfirmed ([`EventStream::start_confirmed`] is false), as
    /// `change_stream` is. See [`Client::change_stream_started_within`] for another wait.
    pub fn change_stream_started(&self, paths: &[&str], from: &Since) -> Result<EventStream> {
        self.change_stream_started_within(paths, from, STARTED_WAIT)
    }

    /// As [`Client::change_stream_started`] with the wait for the `started` event given.
    pub fn change_stream_started_within(&self, paths: &[&str], from: &Since, wait: std::time::Duration) -> Result<EventStream> {
        let mut s = self.change_stream(paths, from);
        s.wait_started(wait)?;
        Ok(s)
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
