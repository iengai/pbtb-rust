//! Research splits and the bear-day calendar.

use std::collections::BTreeMap;

use crate::panel::DAY_MS;

/// 2024-07-01, 2026-07-01, 2026-12-16 (UTC day starts, ms).
const CONFIRM_START: i64 = 1_719_792_000_000;
const QUASI_START: i64 = 1_782_864_000_000;
const VAULT_START: i64 = 1_797_379_200_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Split {
    Discovery,
    Confirm,
    QuasiVault,
    Vault,
    Purged,
}

/// Split of a start day whose label looks `purge_days` ahead: start days that
/// close to a boundary are purged so no label reads the next split.
pub fn split_of(day: i64, purge_days: i64) -> Split {
    for b in [CONFIRM_START, QUASI_START, VAULT_START] {
        if day < b && day + purge_days * DAY_MS >= b {
            return Split::Purged;
        }
    }
    if day < CONFIRM_START {
        Split::Discovery
    } else if day < QUASI_START {
        Split::Confirm
    } else if day < VAULT_START {
        Split::QuasiVault
    } else {
        Split::Vault
    }
}

pub const SMA_DAYS: usize = 200;
pub const RET_DAYS: usize = 90;
pub const MIN_RUN_DAYS: usize = 30;

/// Bear flag per day `t` from daily closes keyed by day start: close[t-1]
/// below its 200-day SMA and below close[t-91], kept only in runs of at least
/// 30 consecutive days. The run rule looks ahead, so the flag is an
/// evaluation stratum and never a factor input. Days without 200 prior
/// closes are absent.
pub fn bear_days(closes: &BTreeMap<i64, f64>) -> BTreeMap<i64, bool> {
    let days: Vec<(i64, f64)> = closes.iter().map(|(&d, &c)| (d, c)).collect();
    let mut raw: Vec<(i64, bool)> = Vec::new();
    for i in SMA_DAYS.max(RET_DAYS + 1)..=days.len() {
        // Day t = the day after days[i-1].
        let t = days[i - 1].0 + DAY_MS;
        let window = &days[i - SMA_DAYS..i];
        if window.windows(2).any(|w| w[1].0 - w[0].0 != DAY_MS) {
            continue;
        }
        let sma = window.iter().map(|d| d.1).sum::<f64>() / SMA_DAYS as f64;
        let last = days[i - 1].1;
        let past = days[i - 1 - RET_DAYS].1;
        raw.push((t, last < sma && last / past - 1.0 < 0.0));
    }
    let mut out = BTreeMap::new();
    let mut i = 0;
    while i < raw.len() {
        let mut j = i;
        while j + 1 < raw.len() && raw[j + 1].1 == raw[i].1 && raw[j + 1].0 - raw[j].0 == DAY_MS {
            j += 1;
        }
        let keep = raw[i].1 && j + 1 - i >= MIN_RUN_DAYS;
        for r in &raw[i..=j] {
            out.insert(r.0, keep);
        }
        i = j + 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_boundaries_and_purge() {
        assert_eq!(split_of(CONFIRM_START - 10 * DAY_MS, 7), Split::Discovery);
        assert_eq!(split_of(CONFIRM_START - 3 * DAY_MS, 7), Split::Purged);
        assert_eq!(split_of(CONFIRM_START - 7 * DAY_MS, 7), Split::Purged);
        assert_eq!(split_of(CONFIRM_START - 8 * DAY_MS, 7), Split::Discovery);
        assert_eq!(split_of(CONFIRM_START, 7), Split::Confirm);
        assert_eq!(split_of(VAULT_START, 7), Split::Vault);
        assert_eq!(split_of(CONFIRM_START - 10 * DAY_MS, 28), Split::Purged);
        assert_eq!(split_of(CONFIRM_START - 28 * DAY_MS, 28), Split::Purged);
        assert_eq!(split_of(CONFIRM_START - 29 * DAY_MS, 28), Split::Discovery);
    }

    #[test]
    fn bear_needs_a_long_run() {
        let mut closes = BTreeMap::new();
        // 300 days up, then 40 days falling hard, then 10 up, 5 down.
        let mut px = 100.0;
        let mut d = 0;
        let mut push = |px: f64| {
            closes.insert(d * DAY_MS, px);
            d += 1;
        };
        for _ in 0..300 {
            px *= 1.001;
            push(px);
        }
        for _ in 0..40 {
            px *= 0.98;
            push(px);
        }
        for _ in 0..10 {
            px *= 1.05;
            push(px);
        }
        let b = bear_days(&closes);
        let n_bear = b.values().filter(|&&v| v).count();
        assert!(n_bear >= 30, "{n_bear}");
        assert!(!b[&(301 * DAY_MS)]);
    }
}
