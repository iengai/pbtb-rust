//! Plan-stall watchdog: the process exits with [`EXIT_PLAN_STALLED`] once no
//! plan has been accepted for `PASSIVBOT_PLAN_STALL_EXIT_S` seconds, three
//! times that before the first plan.
//!
//! The in-process restart loop only sees failures that return: a cycle that
//! errors charges the error budget, a failed warmup restarts the bot. A
//! request or a lock that never returns stops the loop without either, and
//! the task keeps running with its last orders resting. Exit 31 is the code
//! the task-state Lambda relaunches and reports on Telegram
//! (`usecase/reconcile_stopped_task.rs` in pbtb-rust); the limits follow the
//! Python line-9 image's own plan watchdog (pbtb-rust RUNBOOK, `pbtb2`).
//!
//! The check runs on its own OS thread over a monotonic clock, so neither a
//! stalled async runtime nor a wall-clock step moves it. The clock is not
//! reset by an in-process restart: a bot that keeps restarting without
//! planning is stalled too.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Exit code of a stalled process (pbtb-rust `EXIT_PLAN_STALLED`).
pub const EXIT_PLAN_STALLED: i32 = 31;
/// The variable holding the stall limit in seconds; 0 turns the watchdog off.
pub const STALL_ENV: &str = "PASSIVBOT_PLAN_STALL_EXIT_S";
/// The limit when [`STALL_ENV`] is unset or empty; matches the value the
/// Python line-9 task definition sets.
pub const DEFAULT_STALL_S: u64 = 1800;
/// Smaller limits are raised to this: warmup and the first candle and HSL
/// backfill take minutes.
pub const MIN_STALL_S: u64 = 600;
/// Before the first accepted plan the limit is this many times longer.
const FIRST_PLAN_FACTOR: u64 = 3;
const CHECK_EVERY: Duration = Duration::from_secs(10);

/// Shared handle: the live loop calls [`PlanWatchdog::accepted`] after each
/// accepted plan.
#[derive(Clone, Debug)]
pub struct PlanWatchdog {
    origin: Instant,
    /// Milliseconds from `origin` to the last accepted plan (0 = arming).
    last_ms: Arc<AtomicU64>,
    planned: Arc<AtomicBool>,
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
        let dog = Self::new();
        let thread_dog = dog.clone();
        let limit_ms = limit_s.saturating_mul(1000);
        let spawned = std::thread::Builder::new()
            .name("plan-watchdog".into())
            .spawn(move || loop {
                std::thread::sleep(CHECK_EVERY);
                if thread_dog.stalled(limit_ms) {
                    tracing::error!(
                        since_s = thread_dog.since_last_ms() / 1000,
                        limit_s,
                        planned = thread_dog.planned.load(Ordering::Relaxed),
                        exit = EXIT_PLAN_STALLED,
                        "[watchdog] no accepted plan within the limit; exiting"
                    );
                    std::process::exit(EXIT_PLAN_STALLED);
                }
            });
        if let Err(e) = spawned {
            tracing::error!(error = %e, "[watchdog] thread spawn failed; plan-stall exit off");
            return None;
        }
        tracing::info!(limit_s, "[watchdog] plan-stall exit armed");
        Some(dog)
    }

    fn new() -> Self {
        Self {
            origin: Instant::now(),
            last_ms: Arc::new(AtomicU64::new(0)),
            planned: Arc::new(AtomicBool::new(false)),
        }
    }

    fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn since_last_ms(&self) -> u64 {
        self.elapsed_ms()
            .saturating_sub(self.last_ms.load(Ordering::Relaxed))
    }

    /// Records an accepted plan now.
    pub fn accepted(&self) {
        self.last_ms.store(self.elapsed_ms(), Ordering::Relaxed);
        self.planned.store(true, Ordering::Relaxed);
    }

    fn stalled(&self, limit_ms: u64) -> bool {
        stalled(
            self.since_last_ms(),
            limit_ms,
            self.planned.load(Ordering::Relaxed),
        )
    }
}

/// [`DEFAULT_STALL_S`] for an empty value, `Ok(None)` for 0, at least
/// [`MIN_STALL_S`] otherwise; `Err` for anything that is not a whole number.
fn parse_limit(raw: &str) -> Result<Option<u64>, ()> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(Some(DEFAULT_STALL_S));
    }
    match raw.parse::<u64>() {
        Ok(0) => Ok(None),
        Ok(s) => Ok(Some(s.max(MIN_STALL_S))),
        Err(_) => Err(()),
    }
}

fn stalled(since_ms: u64, limit_ms: u64, planned: bool) -> bool {
    let limit = if planned {
        limit_ms
    } else {
        limit_ms.saturating_mul(FIRST_PLAN_FACTOR)
    };
    since_ms > limit
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limit_reads_whole_seconds_with_a_floor_and_zero_is_off() {
        assert_eq!(parse_limit(" 1200 "), Ok(Some(1200)));
        assert_eq!(parse_limit("30"), Ok(Some(MIN_STALL_S)));
        assert_eq!(parse_limit(""), Ok(Some(DEFAULT_STALL_S)));
        assert_eq!(parse_limit("0"), Ok(None));
        assert_eq!(parse_limit("30m"), Err(()));
        assert_eq!(parse_limit("-5"), Err(()));
    }

    #[test]
    fn stalled_past_the_limit_and_three_times_it_before_the_first_plan() {
        assert!(!stalled(60_000, 60_000, true));
        assert!(stalled(60_001, 60_000, true));
        assert!(!stalled(180_000, 60_000, false));
        assert!(stalled(180_001, 60_000, false));
    }

    #[test]
    fn accepted_marks_the_first_plan_and_resets_the_clock() {
        let dog = PlanWatchdog::new();
        assert!(!dog.planned.load(Ordering::Relaxed));
        std::thread::sleep(Duration::from_millis(5));
        dog.accepted();
        assert!(dog.planned.load(Ordering::Relaxed));
        assert!(dog.since_last_ms() < 5);
    }
}
