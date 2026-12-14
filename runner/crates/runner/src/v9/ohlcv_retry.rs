//! Rate-limit retry of one OHLCV page, after passivbot's candle manager
//! (`CandlestickManager._ccxt_fetch_ohlcv_once`, candlestick_manager.py).
//!
//! On Bybit a page is tried up to 9 times. A rate limit opens a global
//! backoff of 5 s that every later page waits out before it is sent, and the
//! retry sleeps the larger of that backoff and its own doubling delay (1 s,
//! capped at 20 s). Other errors are retried on the doubling delay alone.
//! Pages share their caller's deadline: passivbot's
//! `remote_fetch_budget(10.0)` around a candle phase, or the 15 s
//! `_read_sources` gives one symbol's HSL window (hsl_live.py). No page is
//! sent once it has passed, and a retry that cannot sleep within it returns
//! the last error to the caller (a candle refresh plans on cached candles;
//! the HSL window keeps the rows it got and fails the cycle).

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
}

/// Bybit's values in `_ccxt_fetch_ohlcv_once`.
pub const BYBIT: Policy = Policy {
    attempts: 9,
    backoff: Duration::from_secs(1),
    backoff_cap: Duration::from_secs(20),
    rate_limit_backoff: Duration::from_secs(5),
};

/// The remote-fetch budget of one live candle phase
/// (`remote_fetch_budget(10.0)`, passivbot.py).
pub const PHASE_BUDGET: Duration = Duration::from_secs(10);

/// One symbol's HSL source read (`_read_sources(timeout_seconds=15.0)`,
/// hsl_live.py).
pub const HSL_SOURCE_BUDGET: Duration = Duration::from_secs(15);

/// The deadline of a candle phase that starts now.
pub fn phase_deadline() -> Instant {
    Instant::now() + PHASE_BUDGET
}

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

    /// Fetch one page under `policy`, sending nothing after `deadline`.
    pub async fn fetch<T, F, Fut>(
        &self,
        policy: Policy,
        deadline: Instant,
        what: &str,
        mut fetch: F,
    ) -> Result<T, ExchangeError>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, ExchangeError>>,
    {
        let mut backoff = policy.backoff;
        let mut attempt = 1;
        loop {
            self.wait(deadline).await;
            if Instant::now() >= deadline {
                return Err(ExchangeError::Other(format!(
                    "{what}: remote fetch budget expired"
                )));
            }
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

    fn limited() -> ExchangeError {
        ExchangeError::RateLimited {
            retry_after_ms: 1000,
        }
    }

    fn later(secs: u64) -> Instant {
        Instant::now() + Duration::from_secs(secs)
    }

    #[tokio::test(start_paused = true)]
    async fn retries_rate_limits_behind_the_shared_backoff() {
        let gate = Gate::default();
        let calls = AtomicU32::new(0);
        let start = Instant::now();
        let out = gate
            .fetch(BYBIT, later(60), "t", || async {
                if calls.fetch_add(1, Ordering::SeqCst) < 2 {
                    Err(limited())
                } else {
                    Ok(7)
                }
            })
            .await;
        assert_eq!(out.unwrap(), 7);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        // Two rate-limit sleeps of max(backoff, 5 s).
        assert_eq!(start.elapsed(), Duration::from_secs(10));
    }

    #[tokio::test(start_paused = true)]
    async fn other_errors_double_their_delay_up_to_the_cap() {
        let gate = Gate::default();
        let calls = AtomicU32::new(0);
        let start = Instant::now();
        let out: Result<(), _> = gate
            .fetch(BYBIT, later(600), "t", || async {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(ExchangeError::Network("down".into()))
            })
            .await;
        assert!(matches!(out, Err(ExchangeError::Network(_))));
        assert_eq!(calls.load(Ordering::SeqCst), 9);
        // 1 + 2 + 4 + 8 + 16 + 20 + 20 + 20 s between nine attempts.
        assert_eq!(start.elapsed(), Duration::from_secs(91));
        // A network error opens no shared backoff.
        let next = Instant::now();
        gate.fetch(BYBIT, later(60), "t", || async {
            Ok::<_, ExchangeError>(())
        })
        .await
        .unwrap();
        assert_eq!(next.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn a_phase_deadline_bounds_every_page_of_the_phase() {
        let gate = Gate::default();
        let calls = AtomicU32::new(0);
        let deadline = later(10);
        let start = Instant::now();
        for _ in 0..5 {
            let out: Result<(), _> = gate
                .fetch(BYBIT, deadline, "t", || async {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Err(limited())
                })
                .await;
            assert!(out.is_err());
        }
        // The first page is sent at 0 s and 5 s; at 10 s the deadline stops
        // its third attempt and every later page of the phase.
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(start.elapsed(), Duration::from_secs(10));
    }
}
