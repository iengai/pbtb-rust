//! When the recorder must give up so ECS starts a fresh task.

use crate::dataset;
use crate::sink::{MINUTE_MS, Ms, Sinks};

/// Datasets that must keep receiving rows, and how long a silence may last.
/// Liquidations have quiet spells, so their limit is long; a stream that
/// stays subscribed but silent for hours is a broken subscription.
pub const REQUIRED: &[(&str, Ms)] = &[
    (dataset::BYBIT_TICKERS, 10 * MINUTE_MS),
    (dataset::HL_ASSET_CTXS, 10 * MINUTE_MS),
    (dataset::BYBIT_LIQUIDATION, 120 * MINUTE_MS),
];

/// Finished objects may fail to upload for this long before the task exits.
pub const UPLOAD_GRACE_MS: Ms = 30 * MINUTE_MS;

/// The first required dataset silent past its limit, counting from
/// `started` for one that has had no row yet. A rate limit that lasts until
/// `limited` also refuses the tickers, so their silence counts from its end:
/// a new task would be refused as well and would drop the streams.
pub fn stale(sinks: &Sinks, now: Ms, started: Ms, limited: Ms) -> Option<&'static str> {
    REQUIRED.iter().find_map(|&(name, limit)| {
        let mut last = sinks.last_row(name).unwrap_or(started).max(started);
        if name == dataset::BYBIT_TICKERS {
            last = last.max(limited);
        }
        (now - last > limit).then_some(name)
    })
}

/// The next time after `now` that is `offset` past a multiple of `period`.
pub fn next_tick(now: Ms, period: Ms, offset: Ms) -> Ms {
    let base = now - (now - offset).rem_euclid(period);
    if base > now { base } else { base + period }
}

/// Reconnect delay after `failures` consecutive failures: 1 s doubling to 60 s.
pub fn backoff_ms(failures: u32) -> Ms {
    (1_000i64 << failures.min(6)).min(60_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_counts_from_start_then_from_the_last_row() {
        let mut s = Sinks::default();
        let start = 1_000_000;
        assert_eq!(stale(&s, start + 9 * MINUTE_MS, start, 0), None);
        assert_eq!(
            stale(&s, start + 11 * MINUTE_MS, start, 0),
            Some(dataset::BYBIT_TICKERS)
        );
        let t = start + 11 * MINUTE_MS;
        s.push(dataset::BYBIT_TICKERS, t, "{}");
        s.push(dataset::HL_ASSET_CTXS, t, "{}");
        assert_eq!(stale(&s, t + MINUTE_MS, start, 0), None);
        assert_eq!(
            stale(&s, start + 121 * MINUTE_MS, start, 0),
            Some(dataset::BYBIT_TICKERS)
        );
        s.push(dataset::BYBIT_TICKERS, start + 120 * MINUTE_MS, "{}");
        s.push(dataset::HL_ASSET_CTXS, start + 120 * MINUTE_MS, "{}");
        assert_eq!(
            stale(&s, start + 121 * MINUTE_MS, start, 0),
            Some(dataset::BYBIT_LIQUIDATION)
        );
    }

    #[test]
    fn a_rate_limit_excuses_the_tickers_only() {
        let mut s = Sinks::default();
        let limited = 15 * MINUTE_MS;
        s.push(dataset::HL_ASSET_CTXS, 20 * MINUTE_MS, "{}");
        assert_eq!(stale(&s, 25 * MINUTE_MS, 0, limited), None);
        assert_eq!(
            stale(&s, 26 * MINUTE_MS, 0, limited),
            Some(dataset::BYBIT_TICKERS)
        );
        assert_eq!(
            stale(&s, 31 * MINUTE_MS, 0, 40 * MINUTE_MS),
            Some(dataset::HL_ASSET_CTXS)
        );
    }

    #[test]
    fn ticks_align_to_the_period() {
        assert_eq!(next_tick(0, 60_000, 5_000), 5_000);
        assert_eq!(next_tick(5_000, 60_000, 5_000), 65_000);
        assert_eq!(next_tick(64_999, 60_000, 5_000), 65_000);
        assert_eq!(next_tick(130_000, 600_000, 0), 600_000);
    }

    #[test]
    fn backoff_doubles_to_a_minute() {
        assert_eq!(backoff_ms(0), 1_000);
        assert_eq!(backoff_ms(3), 8_000);
        assert_eq!(backoff_ms(30), 60_000);
    }
}
