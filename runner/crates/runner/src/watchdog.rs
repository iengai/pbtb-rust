//! Plan-stall watchdog: the process exits with [`EXIT_PLAN_STALLED`] once no
//! plan has been accepted for `PASSIVBOT_PLAN_STALL_EXIT_S` seconds.
//!
//! The in-process restart loop only sees failures that return: a cycle that
//! errors charges the error budget, a failed warmup restarts the bot. A
//! request or a lock that never returns stops the loop without either, and
//! the task keeps running with its last orders resting. Exit 31 is the code
//! the task-state Lambda relaunches and reports on Telegram
//! (`usecase/reconcile_stopped_task.rs` in pbtb-rust), the same one the
//! Python line-9 image uses for its own plan watchdog.
//!
//! The check runs on its own OS thread, so a stalled async runtime cannot
//! hold it back. The clock starts when the watchdog is armed and is not reset
//! by an in-process restart: a bot that keeps restarting without planning is
//! stalled too.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Exit code of a stalled process (pbtb-rust `EXIT_PLAN_STALLED`).
pub const EXIT_PLAN_STALLED: i32 = 31;
/// The variable holding the stall limit in seconds; 0 turns the watchdog off.
pub const STALL_ENV: &str = "PASSIVBOT_PLAN_STALL_EXIT_S";
/// The limit when [`STALL_ENV`] is unset or empty: the value the Python
/// line-9 task definition sets, so the watchdog needs no infrastructure change.
pub const DEFAULT_STALL_S: u64 = 1800;
const CHECK_EVERY: Duration = Duration::from_secs(10);

/// Shared handle: the live loop calls [`PlanWatchdog::accepted`] after each
/// accepted plan.
#[derive(Clone, Debug)]
pub struct PlanWatchdog {
    last_ms: Arc<AtomicU64>,
}

impl PlanWatchdog {
    /// Arms the watchdog from [`STALL_ENV`], or returns `None` when it is
    /// off. A malformed value is logged and leaves it off.
    pub fn from_env() -> Option<Self> {
        let raw = std::env::var(STALL_ENV).unwrap_or_default();
        let limit_s = match parse_limit(&raw) {
            Ok(Some(s)) => s,
            Ok(None) => return None,
            Err(()) => {
                tracing::warn!(value = %raw, "[watchdog] {STALL_ENV} is not a whole number of seconds; plan-stall exit off");
                return None;
            }
        };
        let dog = Self::new(now_ms());
        let last_ms = dog.last_ms.clone();
        let limit_ms = limit_s.saturating_mul(1000);
        std::thread::Builder::new()
            .name("plan-watchdog".into())
            .spawn(move || loop {
                std::thread::sleep(CHECK_EVERY);
                let last = last_ms.load(Ordering::Relaxed);
                let now = now_ms();
                if stalled(last, now, limit_ms) {
                    tracing::error!(
                        since_s = now.saturating_sub(last) / 1000,
                        limit_s,
                        exit = EXIT_PLAN_STALLED,
                        "[watchdog] no accepted plan within the limit; exiting"
                    );
                    std::process::exit(EXIT_PLAN_STALLED);
                }
            })
            .ok()?;
        tracing::info!(limit_s, "[watchdog] plan-stall exit armed");
        Some(dog)
    }

    fn new(start_ms: u64) -> Self {
        Self {
            last_ms: Arc::new(AtomicU64::new(start_ms)),
        }
    }

    /// Records an accepted plan now.
    pub fn accepted(&self) {
        self.last_ms.store(now_ms(), Ordering::Relaxed);
    }
}

/// [`DEFAULT_STALL_S`] for an empty value, `Ok(None)` for 0, `Err` for
/// anything that is not a whole number.
fn parse_limit(raw: &str) -> Result<Option<u64>, ()> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(Some(DEFAULT_STALL_S));
    }
    match raw.parse::<u64>() {
        Ok(0) => Ok(None),
        Ok(s) => Ok(Some(s)),
        Err(_) => Err(()),
    }
}

fn stalled(last_ms: u64, now_ms: u64, limit_ms: u64) -> bool {
    now_ms.saturating_sub(last_ms) > limit_ms
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limit_reads_whole_seconds_defaults_when_empty_and_zero_is_off() {
        assert_eq!(parse_limit(" 60 "), Ok(Some(60)));
        assert_eq!(parse_limit(""), Ok(Some(DEFAULT_STALL_S)));
        assert_eq!(parse_limit("0"), Ok(None));
        assert_eq!(parse_limit("30m"), Err(()));
        assert_eq!(parse_limit("-5"), Err(()));
    }

    #[test]
    fn stalled_only_past_the_limit() {
        assert!(!stalled(1_000, 61_000, 60_000));
        assert!(stalled(1_000, 61_001, 60_000));
        // A clock step backwards never trips it.
        assert!(!stalled(61_000, 1_000, 60_000));
    }

    #[test]
    fn accepted_moves_the_clock_forward() {
        let dog = PlanWatchdog::new(0);
        dog.accepted();
        assert!(dog.last_ms.load(Ordering::Relaxed) > 0);
    }
}
