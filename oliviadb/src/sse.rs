// SPDX-License-Identifier: Apache-2.0
//! Server-sent events: the parser of the `text/event-stream` format as the HTML Living
//! Standard defines it ("Server-sent events", section 9.2.6 "Interpreting an event
//! stream", <https://html.spec.whatwg.org/multipage/server-sent-events.html>): lines end in
//! CR LF, LF or CR; a line starting with `:` is a comment; `field: value` with one
//! leading space of the value dropped; `data` lines are joined with LF; `id` sets the
//! last event id (kept across events; a value with NUL is ignored); a blank line
//! dispatches the event when it has data; `event` names its type (default `message`).

/// One event of a stream.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// The last event id when the event was dispatched (the stream's position): give it
    /// as `Last-Event-ID` to resume after this event.
    pub id: Option<String>,
    /// The event type (`change` for OliviaDB's streams).
    pub kind: String,
    /// The data lines joined.
    pub data: String,
}

impl Event {
    /// The data as JSON.
    pub fn json<T: serde::de::DeserializeOwned>(&self) -> crate::Result<T> {
        serde_json::from_str(&self.data).map_err(|e| crate::Error::Decode(format!("event {:?}: {e}", self.id)))
    }
}

/// The parser's state between lines.
///
/// ```
/// use oliviadb::sse::Parser;
/// let mut p = Parser::new(None);
/// assert!(p.line("id: 7").is_none());
/// assert!(p.line("data: hello").is_none());
/// let ev = p.line("").expect("event");
/// assert_eq!(ev.id.as_deref(), Some("7"));
/// assert_eq!(ev.data, "hello");
/// ```
#[derive(Debug, Default)]
pub struct Parser {
    last_id: Option<String>,
    kind: String,
    data: String,
    has_data: bool,
}

impl Parser {
    /// Creates a parser initialized with an optional `last_id` for stream resumption.
    pub fn new(last_id: Option<String>) -> Parser {
        Parser { last_id, ..Parser::default() }
    }

    /// Returns the most recently seen event id, if any.
    pub fn last_id(&self) -> Option<&str> {
        self.last_id.as_deref()
    }

    /// Feed one line (without its line end); an event when the line dispatches one.
    pub fn line(&mut self, line: &str) -> Option<Event> {
        if line.is_empty() {
            let kind = std::mem::take(&mut self.kind);
            let data = std::mem::take(&mut self.data);
            if !std::mem::take(&mut self.has_data) {
                return None;
            }
            return Some(Event { id: self.last_id.clone(), kind: if kind.is_empty() { "message".into() } else { kind }, data });
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = match line.find(':') {
            Some(i) => {
                let v = &line[i + 1..];
                (&line[..i], v.strip_prefix(' ').unwrap_or(v))
            }
            None => (line, ""),
        };
        match field {
            "event" => self.kind = value.to_string(),
            "data" => {
                if self.has_data {
                    self.data.push('\n');
                }
                self.data.push_str(value);
                self.has_data = true;
            }
            "id" if !value.contains('\0') => self.last_id = Some(value.to_string()),
            _ => {}
        }
        None
    }
}

/// Split a byte stream into lines ending in CR LF, LF or CR.
#[derive(Debug, Default)]
pub struct Lines {
    buf: Vec<u8>,
    cr: bool,
}

impl Lines {
    /// Add bytes; the complete lines in them.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut out = vec![];
        for &b in bytes {
            if self.cr {
                self.cr = false;
                if b == b'\n' {
                    continue;
                }
            }
            match b {
                b'\n' => out.push(String::from_utf8_lossy(&std::mem::take(&mut self.buf)).into_owned()),
                b'\r' => {
                    out.push(String::from_utf8_lossy(&std::mem::take(&mut self.buf)).into_owned());
                    self.cr = true;
                }
                _ => self.buf.push(b),
            }
        }
        out
    }
}

/// One fuzz input for the event-stream decoder (the cargo-fuzz target `sse` in `fuzz/`, and
/// the inputs the test suite replays): the bytes after the first are fed in two chunks, split
/// where the first byte says, through [`Lines`] and [`Parser`]; every event's data is read as
/// JSON. Never panics.
#[doc(hidden)]
pub fn fuzz_events(data: &[u8]) {
    let Some((&cut, rest)) = data.split_first() else { return };
    let cut = (cut as usize).min(rest.len());
    let mut l = Lines::default();
    let mut p = Parser::new(None);
    for chunk in [&rest[..cut], &rest[cut..]] {
        for line in l.push(chunk) {
            if let Some(e) = p.line(&line) {
                let _ = e.json::<serde_json::Value>();
            }
        }
    }
    let _ = p.last_id();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Vec<Event> {
        let mut l = Lines::default();
        let mut p = Parser::default();
        l.push(text.as_bytes()).iter().filter_map(|x| p.line(x)).collect()
    }

    #[test]
    fn the_standards_examples() {
        // The examples of section 9.2.6 of the HTML Living Standard.
        let e = parse("data: YHOO\ndata: +2\ndata: 10\n\n");
        assert_eq!(e.len(), 1);
        assert_eq!((e[0].data.as_str(), e[0].kind.as_str()), ("YHOO\n+2\n10", "message"));
        let e = parse(": test stream\n\ndata: first event\nid: 1\n\ndata:second event\nid\n\ndata:  third event\n\n");
        assert_eq!(
            e.iter().map(|x| (x.data.as_str(), x.id.as_deref())).collect::<Vec<_>>(),
            [("first event", Some("1")), ("second event", Some("")), (" third event", Some(""))]
        );
        // "data" alone and "data:" both give an empty data line; two make one LF.
        let e = parse("data\n\ndata\ndata\n\ndata:\n");
        assert_eq!(e.iter().map(|x| x.data.as_str()).collect::<Vec<_>>(), ["", "\n"]);
        let e = parse("data:test\n\ndata: test\n\n");
        assert_eq!(e[0].data, e[1].data);
    }

    #[test]
    fn line_ends_and_split_input() {
        let mut l = Lines::default();
        let mut got = l.push(b"id: 7\r");
        got.extend(l.push(b"\nevent: change\rdata: {\"a\":1}\r\n"));
        got.extend(l.push(b"\r\n"));
        assert_eq!(got, ["id: 7", "event: change", "data: {\"a\":1}", ""]);
        let mut p = Parser::default();
        let ev: Vec<Event> = got.iter().filter_map(|x| p.line(x)).collect();
        assert_eq!(ev, [Event { id: Some("7".into()), kind: "change".into(), data: "{\"a\":1}".into() }]);
        assert_eq!(ev[0].json::<serde_json::Value>().unwrap()["a"], 1);
    }
}
