//! Rate-limit retry of one OHLCV page, after passivbot's candle manager
//! (`CandlestickManager._ccxt_fetch_ohlcv_once`, candlestick_manager.py).
//!
//! On Bybit a page is tried up to 9 times. A rate limit opens a global
//! backoff of 5 s that every later page waits out before it is sent, and the
//! retry sleeps the larger of that backoff and its own doubling delay (1 s,
//! capped at 20 s). Other errors are retried on the doubling delay alone. The
//! caller's fetch budget bounds the whole attempt; once it is spent the last
//! error is returned and the caller handles it as before (a candle refresh
//! plans on cached candles, the HSL window fails the cycle).

use pb_exchange_bybit::ExchangeError;
use std::future::Future;
use std::sync::Mutex;
use std::time::Duration;
use tokio::time::Instant;

#[derive(Debug, Clone, Copy)]
pub struct Policy {
    pub attempts: u32,
    pub backoff: Duration,
    pub backoff_cap: Duration,
    pub rate_limit_backoff: Duration,
    pub budget: Duration,
}

/// Bybit's values in `_ccxt_fetch_ohlcv_once`. Passivbot's hot-path candle
/// bundle shares one 10 s remote-fetch deadline across its symbols; here
/// each page gets 10 s, and the shared backoff overlaps their waits.
pub const BYBIT: Policy = Policy {
    attempts: 9,
    backoff: Duration::from_secs(1),
    backoff_cap: Duration::from_secs(20),
    rate_limit_backoff: Duration::from_secs(5),
    budget: Duration::from_secs(10),
};

/// The global rate-limit backoff shared by every page fetch of one runner.
#[derive(Debug, Default)]
pub struct Gate {
    until: Mutex<Option<Instant>>,
}

impl Gate {
    async fn wait(&self, deadline: Instant) {
        let until = *self.until.lock().expect("gate");
        if let Some(until) = until {
            tokio::time::sleep_until(until.min(deadline)).await;
        }
    }

    /// Extend, never shorten, the shared backoff.
    fn extend(&self, by: Duration) {
        let mut until = self.until.lock().expect("gate");
        let next = Instant::now() + by;
        if until.is_none_or(|u| u < next) {
            *until = Some(next);
        }
    }

    /// Fetch one page under `policy`.
    pub async fn fetch<T, F, Fut>(
        &self,
        policy: Policy,
        what: &str,
        mut fetch: F,
    ) -> Result<T, ExchangeError>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, ExchangeError>>,
    {
        let deadline = Instant::now() + policy.budget;
        let mut backoff = policy.backoff;
        let mut attempt = 1;
        loop {
            self.wait(deadline).await;
            let err = match fetch().await {
                Ok(v) => return Ok(v),
                Err(e) => e,
            };
            let rate_limited = err.is_rate_limit_like();
            if rate_limited {
                self.extend(policy.rate_limit_backoff);
            }
            let sleep = if rate_limited {
                backoff.max(policy.rate_limit_backoff)
            } else {
                backoff
            };
            let exhausted = attempt >= policy.attempts || Instant::now() + sleep > deadline;
            tracing::warn!(
                %what,
                attempt,
                max_attempts = policy.attempts,
                rate_limited,
                error = %err,
                action = if exhausted { "exhausted" } else { "retry" },
                "[candle] ohlcv fetch failed"
            );
            if exhausted {
                return Err(err);
            }
            tokio::time::sleep(sleep).await;
            backoff = (backoff * 2).min(policy.backoff_cap);
            attempt += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    const FAST: Policy = Policy {
        attempts: 9,
        backoff: Duration::from_millis(1),
        backoff_cap: Duration::from_millis(4),
        rate_limit_backoff: Duration::from_millis(5),
        budget: Duration::from_millis(500),
    };

    fn limited() -> ExchangeError {
        ExchangeError::RateLimited {
            retry_after_ms: 1000,
        }
    }

    #[tokio::test]
    async fn retries_rate_limits_until_a_page_arrives() {
        let gate = Gate::default();
        let calls = AtomicU32::new(0);
        let out = gate
            .fetch(FAST, "t", || async {
                if calls.fetch_add(1, Ordering::SeqCst) < 2 {
                    Err(limited())
                } else {
                    Ok(7)
                }
            })
            .await;
        assert_eq!(out.unwrap(), 7);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn stops_after_the_last_attempt() {
        let gate = Gate::default();
        let calls = AtomicU32::new(0);
        let policy = Policy {
            attempts: 3,
            ..FAST
        };
        let out: Result<(), _> = gate
            .fetch(policy, "t", || async {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(ExchangeError::Network("down".into()))
            })
            .await;
        assert!(matches!(out, Err(ExchangeError::Network(_))));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn stops_when_the_budget_cannot_cover_the_next_sleep() {
        let gate = Gate::default();
        let calls = AtomicU32::new(0);
        let policy = Policy {
            budget: Duration::from_millis(2),
            ..FAST
        };
        let out: Result<(), _> = gate
            .fetch(policy, "t", || async {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(limited())
            })
            .await;
        assert!(out.unwrap_err().is_rate_limit_like());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_rate_limit_holds_back_the_next_fetch() {
        let gate = Gate::default();
        let policy = Policy {
            rate_limit_backoff: Duration::from_millis(50),
            ..FAST
        };
        let _ = gate
            .fetch(
                Policy {
                    attempts: 1,
                    ..policy
                },
                "t",
                || async { Err::<(), _>(limited()) },
            )
            .await;
        let start = Instant::now();
        gate.fetch(policy, "t", || async { Ok::<_, ExchangeError>(()) })
            .await
            .unwrap();
        assert!(start.elapsed() >= Duration::from_millis(40));
    }
}
