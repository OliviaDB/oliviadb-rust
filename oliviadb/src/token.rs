// SPDX-License-Identifier: Apache-2.0
//! A token given as a function (OliviaDB/oliviadb#1153): [`TokenSource`].

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::error::{Error, Result};

/// How long before `exp` a token is due, at most.
const MARGIN: f64 = 30.0;
/// How long after a failed refresh the function is asked again.
const AFTER_FAILURE: Duration = Duration::from_secs(5);

type Function = Box<dyn Fn() -> std::result::Result<String, String> + Send + Sync>;

/// An OAuth access token that the program gives by a function: the client keeps the token and
/// asks again shortly before it ends and after a 401. Clones share the token, so one source can
/// serve an HTTP client and native connections.
///
/// * The token is kept until it is due: with a JWT that says `exp`, when a fifth of the lifetime
///   it had when it came (30 seconds at most) is left. A token without a readable `exp`, or whose
///   `exp` has passed by the local clock when it comes, is kept until a 401.
/// * Requests that find the token due wait for one call of the function.
/// * A 401 drops the token the refused request carried. When the function then gives another
///   token, the request is sent once more, a write too: a 401 is answered before any work is done.
/// * A function that fails while the token is only due leaves the old one in use and is asked
///   again five seconds later. Without a token the failure is [`Error::Token`]: nothing was sent.
///
/// The function may block (it usually asks an identity provider); the async client calls it on
/// tokio's blocking pool. It must not use the client it gives the token to.
#[derive(Clone)]
pub struct TokenSource {
    inner: Arc<Inner>,
}

struct Inner {
    function: Function,
    /// Held while the function runs: one refresh for all who wait.
    kept: Mutex<Kept>,
}

#[derive(Default)]
struct Kept {
    token: Option<String>,
    refresh_at: Option<Instant>,
}

impl Kept {
    fn current(&self) -> Option<&String> {
        self.token.as_ref().filter(|_| self.refresh_at.is_none_or(|at| Instant::now() < at))
    }

    fn take(&mut self, token: String) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
        self.refresh_at = expiry(&token)
            .map(|exp| exp - now)
            .filter(|lifetime| *lifetime > 0.0)
            .and_then(|lifetime| Instant::now().checked_add(Duration::try_from_secs_f64(lifetime - MARGIN.min(lifetime / 5.0)).ok()?));
        self.token = Some(token);
    }
}

impl std::fmt::Debug for TokenSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TokenSource")
    }
}

impl TokenSource {
    /// A source that asks `function` for the token.
    pub fn new<F, E>(function: F) -> TokenSource
    where
        F: Fn() -> std::result::Result<String, E> + Send + Sync + 'static,
        E: std::fmt::Display,
    {
        let function: Function = Box::new(move || function().map_err(|e| e.to_string()));
        TokenSource { inner: Arc::new(Inner { function, kept: Mutex::default() }) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.inner.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The token to send now.
    pub(crate) fn get(&self) -> Result<String> {
        let mut kept = self.lock();
        if let Some(t) = kept.current() {
            return Ok(t.clone());
        }
        let failure = match (self.inner.function)() {
            Ok(t) if !t.is_empty() => {
                kept.take(t.clone());
                return Ok(t);
            }
            Ok(_) => "the function gave an empty token".to_string(),
            Err(e) => e,
        };
        match kept.token.clone() {
            Some(old) => {
                kept.refresh_at = Some(Instant::now() + AFTER_FAILURE);
                Ok(old)
            }
            None => Err(Error::Token(failure.into())),
        }
    }

    /// [`TokenSource::get`] without blocking the async runtime.
    #[cfg(feature = "async")]
    pub(crate) async fn get_async(&self) -> Result<String> {
        // The lock is held while the function runs: then this goes to the blocking pool too.
        if let Ok(kept) = self.inner.kept.try_lock() {
            if let Some(t) = kept.current() {
                return Ok(t.clone());
            }
        }
        let source = self.clone();
        tokio::task::spawn_blocking(move || source.get()).await.map_err(|e| Error::Token(e.to_string().into()))?
    }

    /// A request with `token` was answered 401: it is dropped, a newer one is not.
    pub(crate) fn rejected(&self, token: &str) {
        let mut kept = self.lock();
        if kept.token.as_deref() == Some(token) {
            kept.token = None;
        }
    }
}

/// `exp` of a JWT (RFC 7519 4.1.4) in seconds since the epoch, `None` when it cannot be read. The
/// signature is not looked at: the server does that.
fn expiry(token: &str) -> Option<f64> {
    let mut parts = token.split('.');
    let (_, claims, _) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    serde_json::from_slice::<serde_json::Value>(&base64url(claims)?).ok()?.get("exp")?.as_f64()
}

/// base64url without padding (RFC 7515 2); padding is accepted.
fn base64url(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut bits, mut n) = (0u32, 0);
    for c in text.trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(v);
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// The header and claims of RFC 7519 3.1's example (`exp` 1300819380); any signature.
    const RFC_7519: &str =
        "eyJ0eXAiOiJKV1QiLA0KICJhbGciOiJIUzI1NiJ9.eyJpc3MiOiJqb2UiLA0KICJleHAiOjEzMDA4MTkzODAsDQogImh0dHA6Ly9leGFtcGxlLmNvbS9pc19yb290Ijp0cnVlfQ.sig";

    fn counting(tokens: &'static [Option<&'static str>]) -> (TokenSource, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let n = calls.clone();
        let s = TokenSource::new(move || tokens[n.fetch_add(1, Ordering::SeqCst).min(tokens.len() - 1)].map(String::from).ok_or("the provider is down"));
        (s, calls)
    }

    #[test]
    fn exp_is_read_from_a_jwt_only() {
        assert_eq!(expiry(RFC_7519), Some(1_300_819_380.0));
        assert_eq!(expiry("opaque"), None);
        assert_eq!(expiry("a.b.c"), None);
        assert_eq!(expiry("a.e30.c"), None);
    }

    #[test]
    fn a_token_is_kept_until_it_is_dropped() {
        // RFC 7519's token is long past its `exp`: kept until a 401.
        let (s, calls) = counting(&[Some(RFC_7519), Some("b")]);
        assert_eq!(s.get().unwrap(), RFC_7519);
        assert_eq!(s.get().unwrap(), RFC_7519);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        s.rejected("another");
        assert_eq!(s.get().unwrap(), RFC_7519);
        s.rejected(RFC_7519);
        assert_eq!(s.get().unwrap(), "b");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_failed_refresh_keeps_the_old_token() {
        let (s, calls) = counting(&[Some("a"), None]);
        assert_eq!(s.get().unwrap(), "a");
        s.lock().refresh_at = Some(Instant::now());
        assert_eq!(s.get().unwrap(), "a");
        // Not asked again at once.
        assert_eq!(s.get().unwrap(), "a");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        s.rejected("a");
        let e = s.get().unwrap_err();
        assert!(matches!(e, Error::Token(_)) && !e.outcome_unknown() && e.to_string().contains("the provider is down"), "{e}");
    }

    #[test]
    fn due_a_fifth_of_the_lifetime_before_the_end() {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64();
        for (lifetime, left) in [(100.0, 80.0), (3600.0, 3570.0)] {
            let claims = format!("{{\"exp\":{}}}", now + lifetime);
            let mut kept = Kept::default();
            kept.take(format!("h.{}.s", encode(claims.as_bytes())));
            let in_secs = (kept.refresh_at.unwrap() - Instant::now()).as_secs_f64();
            assert!((in_secs - left).abs() < 2.0, "{lifetime}: {in_secs}");
        }
    }

    fn encode(data: &[u8]) -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let (mut out, mut bits, mut n) = (String::new(), 0u32, 0);
        for b in data {
            bits = (bits << 8) | u32::from(*b);
            n += 8;
            while n >= 6 {
                n -= 6;
                out.push(A[(bits >> n) as usize & 63] as char);
            }
        }
        if n > 0 {
            out.push(A[(bits << (6 - n)) as usize & 63] as char);
        }
        out
    }
}
