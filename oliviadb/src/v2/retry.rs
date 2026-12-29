// SPDX-License-Identifier: Apache-2.0
//! The v2 retry controller (design `sdk-0.6`, 9.4): the only layer that retries.
//!
//! Transports run v2 calls in single-attempt mode: a transport takes an [`Attempt`] before it
//! does any I/O, and only the controller can make one, so a lower layer cannot send behind the
//! controller's back. The controller counts every send (the first one too), keeps one deadline
//! over all attempts and waits, and never sleeps past it.
//!
//! What may be sent again (9.4 A): a request that was demonstrably unsent; one definitely
//! refused and marked retryable by the server; a read whose reply was lost. A write whose
//! outcome is unknown is never sent again and ends as [`RetryError::OutcomeUnknown`].

// The deprecated items are used by their own implementation and tests.
#![allow(deprecated)]

use std::time::Duration;

/// Send budget of one logical call. The default is one send and no wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[deprecated(since = "0.7.0", note = "no client call uses it (a v2 call is sent once, a keyed one again under its key); it goes in 0.8")]
pub struct RetryBudget {
    /// One monotonic deadline over queueing, sends and waits.
    pub deadline: Duration,
    /// Most sends, the first included.
    pub max_sends: u32,
}

impl RetryBudget {
    /// One send, no wait: the default of every v2 call.
    pub const SINGLE: RetryBudget = RetryBudget { deadline: Duration::ZERO, max_sends: 1 };

    /// The explicit opt-in preset for background work: 15 s, at most 5 sends (the design names
    /// the 15 s only; the send ceiling is this implementation's choice, see its notes).
    pub const fn background() -> RetryBudget {
        RetryBudget { deadline: Duration::from_secs(15), max_sends: 5 }
    }
}

impl Default for RetryBudget {
    fn default() -> RetryBudget {
        RetryBudget::SINGLE
    }
}

/// Whether a call may be replayed when its reply is lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallKind {
    /// A read: a lost read is not a write of unknown outcome.
    Read,
    /// A write (or anything with an effect).
    Write,
}

/// Permission to send once. Only the controller creates one; a transport takes it before I/O.
#[derive(Debug)]
pub struct Attempt {
    number: u32,
}

impl Attempt {
    /// 1 for the first send.
    pub fn number(&self) -> u32 {
        self.number
    }
}

/// What a single attempt came to, as the transport knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttemptError<E> {
    /// Nothing was written to the peer (connection refused before the write).
    Unsent(E),
    /// The server refused and said so: 429 or 503 with `retryable: true`; `retry_after` is the
    /// delay it requires, from the body (both transports).
    Refused {
        /// Underlying transport or server error.
        error: E,
        /// Optional server-requested backoff delay before retrying.
        retry_after: Option<Duration>,
    },
    /// Bytes may have reached the server and no reply came: reply lost, cancelled after the
    /// write, 504.
    Lost(E),
    /// A definite failure that is not retried.
    Failed(E),
}

/// What the controller ends with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetryError<E> {
    /// A write may or may not have happened. Never retried; non-transient.
    OutcomeUnknown(E),
    /// The server's required delay is longer than the budget left.
    RateLimited {
        /// Underlying rate-limit error returned by the server.
        error: E,
        /// Backoff delay requested by the server that exceeded the remaining budget.
        retry_after: Duration,
    },
    /// The send ceiling or the deadline was reached; the last error.
    Exhausted(E),
    /// A definite failure.
    Failed(E),
}

/// One retry event, for the observer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryEvent {
    /// The send that just failed (1 is the first).
    pub after_send: u32,
    /// How long the controller waits before the next send.
    pub wait: Duration,
}

/// Counters of one logical call, the independent record the tests compare against.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RetryStats {
    /// Attempts handed to the transport.
    pub sends: u32,
    /// Waits taken.
    pub retries: u32,
    /// Time slept in total.
    pub waited: Duration,
}

/// Time source and sleeper, so tests do not wait.
pub trait Clock {
    /// Monotonic time since an arbitrary start.
    fn now(&self) -> Duration;
    /// Waits.
    fn sleep(&self, d: Duration);
}

/// The real clock.
pub struct SystemClock(std::time::Instant);

impl SystemClock {
    /// Starts now.
    pub fn new() -> SystemClock {
        SystemClock(std::time::Instant::now())
    }
}

impl Default for SystemClock {
    fn default() -> SystemClock {
        SystemClock::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

const BACKOFF_BASE: Duration = Duration::from_millis(50);
const BACKOFF_CAP: Duration = Duration::from_secs(2);

fn backoff(after_send: u32) -> Duration {
    BACKOFF_BASE.saturating_mul(1u32 << (after_send - 1).min(10)).min(BACKOFF_CAP)
}

/// Runs `f` under `budget`. `f` receives the [`Attempt`] it must spend on exactly one send.
/// Returns the result and the counters.
#[deprecated(since = "0.7.0", note = "no client call uses it (a v2 call is sent once, a keyed one again under its key); it goes in 0.8")]
pub fn run<T, E, F>(
    kind: CallKind,
    budget: RetryBudget,
    clock: &dyn Clock,
    mut observe: impl FnMut(RetryEvent),
    mut f: F,
) -> (Result<T, RetryError<E>>, RetryStats)
where
    F: FnMut(Attempt) -> Result<T, AttemptError<E>>,
{
    let start = clock.now();
    let mut stats = RetryStats::default();
    loop {
        stats.sends += 1;
        let err = match f(Attempt { number: stats.sends }) {
            Ok(v) => return (Ok(v), stats),
            Err(e) => e,
        };
        // What a failure means, and the least wait before a send may follow it.
        let (error, required) = match err {
            AttemptError::Failed(e) => return (Err(RetryError::Failed(e)), stats),
            AttemptError::Lost(e) if kind == CallKind::Write => return (Err(RetryError::OutcomeUnknown(e)), stats),
            AttemptError::Lost(e) | AttemptError::Unsent(e) => (e, None),
            AttemptError::Refused { error, retry_after } => (error, retry_after),
        };
        if stats.sends >= budget.max_sends {
            return (Err(RetryError::Exhausted(error)), stats);
        }
        let left = budget.deadline.saturating_sub(clock.now().saturating_sub(start));
        // Never earlier than the server requires; if that does not fit, fail instead of sleeping.
        let wait = required.unwrap_or(Duration::ZERO).max(backoff(stats.sends));
        if wait > left {
            return match required {
                Some(r) if r > left => (Err(RetryError::RateLimited { error, retry_after: r }), stats),
                _ => (Err(RetryError::Exhausted(error)), stats),
            };
        }
        observe(RetryEvent { after_send: stats.sends, wait });
        clock.sleep(wait);
        stats.retries += 1;
        stats.waited += wait;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// A clock that only advances when slept on.
    struct Fake(Cell<Duration>);
    impl Clock for Fake {
        fn now(&self) -> Duration {
            self.0.get()
        }
        fn sleep(&self, d: Duration) {
            self.0.set(self.0.get() + d);
        }
    }
    fn fake() -> Fake {
        Fake(Cell::new(Duration::ZERO))
    }
    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn default_is_one_send_and_no_wait() {
        let c = fake();
        let (r, s) = run::<(), _, _>(CallKind::Read, RetryBudget::default(), &c, |_| {}, |_| Err(AttemptError::Unsent("refused")));
        assert_eq!(r, Err(RetryError::Exhausted("refused")));
        assert_eq!((s.sends, s.retries, c.now()), (1, 0, Duration::ZERO));
    }

    #[test]
    fn unsent_write_is_retried_and_counts_the_first_send() {
        let c = fake();
        let mut events = vec![];
        let (r, s) = run(
            CallKind::Write,
            RetryBudget::background(),
            &c,
            |e| events.push(e),
            |a| if a.number() < 3 { Err(AttemptError::Unsent("refused")) } else { Ok(a.number()) },
        );
        assert_eq!(r, Ok(3));
        assert_eq!((s.sends, s.retries), (3, 2));
        assert_eq!(events, vec![RetryEvent { after_send: 1, wait: ms(50) }, RetryEvent { after_send: 2, wait: ms(100) }]);
    }

    #[test]
    fn lost_write_is_unknown_and_never_sent_again() {
        let c = fake();
        let (r, s) = run::<(), _, _>(CallKind::Write, RetryBudget::background(), &c, |_| {}, |_| Err(AttemptError::Lost("reset")));
        assert_eq!(r, Err(RetryError::OutcomeUnknown("reset")));
        assert_eq!(s.sends, 1);
    }

    #[test]
    fn lost_read_is_replayed() {
        let c = fake();
        let (r, s) =
            run(CallKind::Read, RetryBudget::background(), &c, |_| {}, |a| if a.number() == 1 { Err(AttemptError::Lost("reset")) } else { Ok("rows") });
        assert_eq!((r, s.sends), (Ok("rows"), 2));
    }

    #[test]
    fn server_delay_is_a_floor_and_too_long_fails_instead_of_sleeping() {
        let c = fake();
        let (r, s) = run(
            CallKind::Write,
            RetryBudget::background(),
            &c,
            |_| {},
            |a| if a.number() == 1 { Err(AttemptError::Refused { error: "429", retry_after: Some(ms(700)) }) } else { Ok(()) },
        );
        assert_eq!(r, Ok(()));
        assert_eq!(s.waited, ms(700), "not the shorter backoff");

        let c = fake();
        let (r, s) = run::<(), _, _>(
            CallKind::Write,
            RetryBudget::background(),
            &c,
            |_| {},
            |_| Err(AttemptError::Refused { error: "429", retry_after: Some(Duration::from_secs(60)) }),
        );
        assert_eq!(r, Err(RetryError::RateLimited { error: "429", retry_after: Duration::from_secs(60) }));
        assert_eq!((s.sends, c.now()), (1, Duration::ZERO), "no sleep past the budget");
    }

    #[test]
    fn deadline_and_send_ceiling_end_the_loop() {
        let c = fake();
        let b = RetryBudget { deadline: ms(120), max_sends: 10 };
        let (r, s) = run::<(), _, _>(CallKind::Read, b, &c, |_| {}, |_| Err(AttemptError::Unsent("down")));
        assert_eq!(r, Err(RetryError::Exhausted("down")));
        assert_eq!(s.sends, 2, "waits of 50 and 100 ms do not both fit in 120 ms");
        assert_eq!(c.now(), ms(50));

        let c = fake();
        let b = RetryBudget { deadline: Duration::from_secs(60), max_sends: 2 };
        let (_, s) = run::<(), _, _>(CallKind::Read, b, &c, |_| {}, |_| Err(AttemptError::Unsent("down")));
        assert_eq!(s.sends, 2);
    }

    #[test]
    fn definite_failure_is_not_retried() {
        let c = fake();
        let (r, s) = run::<(), _, _>(CallKind::Read, RetryBudget::background(), &c, |_| {}, |_| Err(AttemptError::Failed("409")));
        assert_eq!((r, s.sends), (Err(RetryError::Failed("409")), 1));
    }
}
