// SPDX-License-Identifier: Apache-2.0
//! Many inserts (spec `sdk-dsl.md` 3.9): the rows cut into transactions, an outcome for each row and each
//! transaction, and a repeat under an idempotency key that stores every row once.

use super::db::{CanInsert, Db, Draft, KeyType, NodeKey, Target, Txn, Written};
use super::Version;
use crate::dsl::{ItemOutcome, RootBatch};
use crate::error::{Error, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// The most bytes of operations one transaction of a keyed load holds.
const LOAD_BYTES: usize = 1_048_576;

/// How [`Db::insert_many`] sends.
#[derive(Debug, Clone)]
pub struct InsertOptions {
    /// The most rows of one transaction (1 to 1000).
    pub chunk: usize,
    /// How many transactions are in flight.
    pub concurrency: usize,
    /// The key under which the call can be repeated.
    pub idempotency_key: Option<String>,
}

impl Default for InsertOptions {
    /// Chunks of 100, one after another, no key.
    fn default() -> Self {
        InsertOptions { chunk: 100, concurrency: 1, idempotency_key: None }
    }
}

/// What became of one transaction of [`Db::insert_many`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PartState {
    /// Committed by this call.
    Committed,
    /// Committed by an earlier call under the same key: the stored result was answered.
    Replayed,
    /// Refused: nothing of it was applied.
    Refused,
    /// Sent, with no answer: read before writing again, or repeat the call under its key.
    Unknown,
    /// Not sent: an earlier transaction failed.
    NotSent,
}

/// One transaction of [`Db::insert_many`]: the rows `first` to `last`, counted from 0.
#[derive(Debug, Clone)]
pub struct InsertedPart {
    /// Zero-based index of the first input row in this transaction.
    pub first: usize,
    /// Zero-based inclusive index of the last input row in this transaction.
    pub last: usize,
    /// Outcome state of this transaction part.
    pub state: PartState,
    /// The version it was committed at.
    pub version: Option<Version>,
    /// Error that caused this transaction to fail or become unknown, if any.
    pub error: Option<Arc<Error>>,
}

/// The answer of [`Db::insert_many`].
#[derive(Debug, Clone)]
pub struct InsertedMany {
    /// An outcome for each row, in the order given.
    pub items: Vec<ItemOutcome>,
    /// One entry for each transaction.
    pub transactions: Vec<InsertedPart>,
    /// How to go on when a keyed load stopped at a transaction too large.
    pub advice: Option<String>,
}

impl InsertedMany {
    /// How many rows are inserted.
    pub fn inserted(&self) -> usize {
        self.items.iter().filter(|i| matches!(i, ItemOutcome::Inserted)).count()
    }
    /// Whether every row is inserted.
    pub fn all_inserted(&self) -> bool {
        self.inserted() == self.items.len()
    }
}

/// The transactions of a keyed load, cut by what the client knows before it sends: another root, more than
/// `chunk` rows, more than `LOAD_BYTES` of compact JSON. A repeat cuts at the same places.
fn cut_keyed(ops: &[Value], chunk: usize) -> Vec<std::ops::Range<usize>> {
    let mut parts = vec![];
    let (mut start, mut size, mut root) = (0, 0, String::new());
    for (i, op) in ops.iter().enumerate() {
        let mut segments = op["path"].as_str().unwrap_or("").split('/');
        let (t, k) = (segments.next().unwrap_or(""), segments.next().unwrap_or(""));
        // A root whose key the server assigns is a record of its own.
        let here = if k == "+" { format!("+{i}") } else { format!("{t}/{k}") };
        let n = op.to_string().len();
        if i > start && (here != root || i - start >= chunk || size + n > LOAD_BYTES) {
            parts.push(start..i);
            (start, size) = (i, 0);
        }
        size += n;
        root = here;
    }
    if !ops.is_empty() {
        parts.push(start..ops.len());
    }
    parts
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Db {
    /// Insert many nodes, each row a draft and the keys of its node. **Not one transaction**: the rows are
    /// cut into transactions of at most `chunk`, each all or none, sent one after another; the first that
    /// fails stops the rest. With `concurrency` above 1 that many are in flight, every one is sent and the
    /// order is not kept. For all or nothing use [`Db::transaction`].
    ///
    /// With an idempotency key the call can be repeated: the same key, rows and `chunk` replay what committed
    /// and run the rest; other rows or another `chunk` are a 409 `idempotency-conflict`. The rows are then
    /// also cut where the root changes, and a transaction refused as too large is not cut again
    /// ([`InsertedMany::advice`]). Without a key a transaction refused for its size or for writing several
    /// aggregates is sent again in smaller ones (spec `sdk-dsl.md` 3.9).
    pub fn insert_many<D: Draft, T: Target<Key = D::Key> + Clone>(&self, rows: &[(D, T)], options: &InsertOptions) -> Result<InsertedMany>
    where
        T::Key: CanInsert,
    {
        let mut t = Txn::default();
        for (draft, at) in rows {
            t.insert(draft, at.clone())?;
        }
        self.load(t, options)
    }

    /// [`Db::insert_many`] of nodes of one collection whose last key part the server assigns, `ty` and
    /// `parents` as for [`Db::insert_auto`]. Without an idempotency key a repeat after a failure stores the
    /// committed rows twice.
    pub fn insert_many_auto<D: Draft>(&self, drafts: &[D], ty: &KeyType<D::Key>, parents: &[&dyn NodeKey], options: &InsertOptions) -> Result<InsertedMany>
    where
        D::Key: CanInsert,
    {
        let mut t = Txn::default();
        for draft in drafts {
            t.insert_auto(draft, ty, parents)?;
        }
        self.load(t, options)
    }

    pub(super) fn load(&self, txn: Txn<'_>, options: &InsertOptions) -> Result<InsertedMany> {
        let ops = txn.into_ops();
        let size = options.chunk.clamp(1, 1000);
        let key = options.idempotency_key.as_deref();
        let units: Vec<std::ops::Range<usize>> = match key {
            None => (0..ops.len()).step_by(size).map(|a| a..(a + size).min(ops.len())).collect(),
            Some(k) => {
                Txn::default().idempotency_key(k)?;
                let units = cut_keyed(&ops, size);
                if !units.is_empty() && format!("{k}.{}", units.len() - 1).chars().count() > 255 {
                    return Err(Error::Config(format!("the idempotency key is too long for {} transactions: 255 characters at most", units.len())));
                }
                units
            }
        };
        let paths: Vec<&str> = ops.iter().map(|o| o["path"].as_str().unwrap_or("")).collect();
        let ordered = options.concurrency <= 1;
        let (by_root, stop, next) = (AtomicBool::new(false), AtomicBool::new(false), AtomicUsize::new(0));
        let answers: Mutex<HashMap<usize, Written>> = Mutex::default();
        let parts: Mutex<Vec<InsertedPart>> = Mutex::default();
        let send = |r: std::ops::Range<usize>, under: Option<String>| -> Result<()> {
            let start = r.start;
            let mut body = json!({"ops": &ops[r]});
            if let Some(k) = under {
                body["idempotency_key"] = k.into();
            }
            let written = self.send_body(&body)?;
            lock(&answers).insert(start, written);
            Ok(())
        };
        let part = |r: &std::ops::Range<usize>, outcome: Option<std::result::Result<(), Arc<Error>>>| {
            let (state, version, error) = match outcome {
                None => (PartState::NotSent, None, None),
                Some(Err(e)) => (if e.outcome_unknown() { PartState::Unknown } else { PartState::Refused }, None, Some(e)),
                Some(Ok(())) => {
                    let answers = lock(&answers);
                    let w = &answers[&r.start];
                    (if w.replayed == Some(true) { PartState::Replayed } else { PartState::Committed }, Some(w.version), None)
                }
            };
            InsertedPart { first: r.start, last: r.end - 1, state, version, error }
        };
        let work = || loop {
            let i = next.fetch_add(1, Ordering::SeqCst);
            let Some(unit) = units.get(i).cloned() else { return };
            if ordered && stop.load(Ordering::SeqCst) {
                let p = part(&unit, None);
                lock(&parts).push(p);
                continue;
            }
            let out = match key {
                None => {
                    let mut batch = RootBatch::new(&paths, unit, &by_root, ordered);
                    while let Some(r) = batch.next_tx() {
                        let result = send(r.clone(), None);
                        batch.done(r, result, &by_root);
                    }
                    batch.out
                }
                Some(k) => {
                    let result = send(unit.clone(), Some(format!("{k}.{i}"))).map_err(Arc::new);
                    vec![(unit, Some(result))]
                }
            };
            for (r, outcome) in out {
                if matches!(outcome, Some(Err(_))) {
                    stop.store(true, Ordering::SeqCst);
                }
                let p = part(&r, outcome);
                lock(&parts).push(p);
            }
        };
        // A thread of its own has no cancel flag: its requests must end with the caller's.
        #[cfg(feature = "async")]
        let cancel = crate::dsl::Cancel::current();
        std::thread::scope(|scope| {
            for _ in 1..options.concurrency.min(units.len()) {
                scope.spawn(|| {
                    #[cfg(feature = "async")]
                    let _installed = cancel.as_ref().map(crate::dsl::Cancel::install);
                    work();
                });
            }
            work();
        });
        let mut transactions = parts.into_inner().unwrap_or_else(PoisonError::into_inner);
        transactions.sort_by_key(|p| p.first);
        let mut items = vec![];
        for p in &transactions {
            let item = match (p.state, &p.error) {
                (PartState::NotSent, _) => ItemOutcome::NotSent,
                (_, Some(e)) => ItemOutcome::Failed(e.clone()),
                _ => ItemOutcome::Inserted,
            };
            items.extend(std::iter::repeat_n(item, p.last + 1 - p.first));
        }
        let inserted = items.iter().filter(|i| matches!(i, ItemOutcome::Inserted)).count();
        let advice = key.and_then(|_| {
            let p = transactions.iter().find(|p| p.error.as_ref().is_some_and(|e| e.status() == Some(413)))?;
            Some(format!(
                "rows {} to {} are more than one transaction may hold; {inserted} rows are committed. Load the rows that are not with a new call, a new idempotency key and a chunk under {}.",
                p.first,
                p.last,
                p.last + 1 - p.first
            ))
        });
        Ok(InsertedMany { items, transactions, advice })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ops(size: usize, paths: &[&str]) -> Vec<Value> {
        paths.iter().map(|p| json!({"path": p, "v": "x".repeat(size)})).collect()
    }

    #[test]
    fn the_rows_are_cut_by_root_rows_and_bytes() {
        assert_eq!(cut_keyed(&ops(1, &["C/1/A/1", "C/1/A/2", "C/1/A/3", "C/2/A/1"]), 2), [0..2, 2..3, 3..4]);
        // A root the server names is a record of its own.
        assert_eq!(cut_keyed(&ops(1, &["C/+", "C/+"]), 10), [0..1, 1..2]);
        assert_eq!(cut_keyed(&ops(LOAD_BYTES / 2, &["C/1/A/1", "C/1/A/2", "C/1/A/3"]), 10).len(), 3);
        assert_eq!(cut_keyed(&ops(2 * LOAD_BYTES, &["C/1/A/1"]), 10), std::iter::once(0..1).collect::<Vec<_>>());
    }
}
