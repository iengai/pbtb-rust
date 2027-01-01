//! A bot's return series, as the collector writes it, read back for
//! the account that owns the bot.

use crate::domain::error::DomainError;
use async_trait::async_trait;
use serde_json::Value;

/// Read access to a bot's return series, keyed by tenant and bot.
///
/// The series is the collector's artifact, listed in docs/web-api.md, and tells
/// the owner's balance. It is handed to
/// the owner as the JSON it was stored as, so the collector's shape can grow
/// without a domain type chasing it.
#[async_trait]
pub trait ReturnCurveRepository: Send + Sync {
    /// `Ok(None)` when the collector has not written a series for this bot
    /// yet — a bot that has not traded, or was added since the last run.
    async fn get(&self, user_id: &str, bot_id: &str) -> Result<Option<Value>, DomainError>;

    /// The money behind the bot's returns; empty without a series.
    async fn capital(&self, user_id: &str, bot_id: &str) -> Result<Capital, DomainError>;
}

/// The money put into a bot's account and taken out of it, as its series
/// records it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Capital {
    /// The day the account was last re-funded after being emptied, Unix
    /// seconds (UTC); `None` when it never was.
    pub refunded_at: Option<i64>,
    /// The net money paid in from the end of a day (Unix seconds, UTC) on,
    /// oldest first, an entry for each change. Empty on a series that predates it.
    pub paid_in: Vec<(i64, f64)>,
    /// Realized over the whole series.
    pub realized: f64,
}

impl Capital {
    /// The money put into the account from `since_ms` on: what it held at that
    /// moment, which holds what was realized before it, and every deposit
    /// since. `net` is what was realized since. Money taken out leaves it as
    /// it is, so it is a stake a return can be measured on once an account was
    /// emptied by a transfer; it is what Bybit divides a cumulative PnL by.
    ///
    /// Days are all the record tells apart: money taken out on the UTC day of
    /// `since_ms` itself is not seen as having been there.
    pub fn put_in(&self, since_ms: i64, net: f64) -> Option<f64> {
        let levels = self.levels_from(day_of(since_ms));
        let paid: f64 = levels.windows(2).map(|w| (w[1].1 - w[0].1).max(0.0)).sum();
        Some(self.held_at(since_ms, net)? + paid)
    }

    /// What the account held at `since_ms`, the money paid in on that day
    /// included.
    pub fn held_at(&self, since_ms: i64, net: f64) -> Option<f64> {
        let &(_, held) = self.levels_from(day_of(since_ms)).first()?;
        Some(held + self.realized_before(net))
    }

    /// `paid_in` from the entry that held on `day` on.
    fn levels_from(&self, day: i64) -> &[(i64, f64)] {
        let opening = self.paid_in.iter().rposition(|&(ts, _)| ts <= day);
        &self.paid_in[opening.unwrap_or(0)..]
    }

    /// What the series counts as realized before the moment `net` is counted
    /// from.
    pub fn realized_before(&self, net: f64) -> f64 {
        self.realized - net
    }

    /// The account's P&L the way Bybit draws it: at each close from
    /// `since_ms`'s day on, what was made by then, open PnL included, over
    /// what had been put in by then. `net` is what was realized since. It ends
    /// at `now`, or before the close `until` falls on (Unix seconds, UTC). A
    /// close whose open PnL is not known has no point, nor has a `now`
    /// without it. `None` where the money paid in is not on record or nothing
    /// was.
    ///
    /// The console draws the owner's curve by the same rule at the live price
    /// (`site/src/chart/paidInCurve.ts`); `tests/fixtures/paid_in_curve.json`
    /// holds both to it.
    pub fn curve(
        &self,
        closes: &[Close],
        since_ms: i64,
        net: f64,
        until: Option<i64>,
        now: Option<Holding>,
    ) -> Option<Vec<PaidInPoint>> {
        /// Less than this has not moved a money figure a page shows.
        const CENT: f64 = 0.005;
        let start = day_of(since_ms);
        let before = self.realized_before(net);
        let mut levels = self.levels_from(start).iter().peekable();
        let mut level = levels.next()?.1 + before;
        let now = match now {
            Some(now) => Some((now, stake(self.put_in(since_ms, net)?, now.balance - net)?)),
            None => None,
        };
        let end = now.map_or(i64::MAX, |(now, _)| day_of(now.read_ms));
        let end = end.min(until.unwrap_or(i64::MAX));

        let mut points: Vec<PaidInPoint> = Vec::new();
        let (mut put, mut made, mut known) = (level, 0.0, true);
        let mut add = |ts: i64, total: f64, whole: bool, stake: Option<f64>| {
            let held = level + made;
            let mut paid = 0.0;
            while let Some(&(_, next)) = levels.next_if(|(at, _)| *at <= ts) {
                paid += (next + before - level).max(0.0);
                level = next + before;
            }
            put += paid;
            let share = |of: f64, base: f64| if base > 0.0 { of / base * 100.0 } else { 0.0 };
            let point = PaidInPoint {
                ts,
                return_pct: share(total, stake.unwrap_or(put)),
                day_pct: (whole && held + paid > 0.0).then(|| share(total - made, held + paid)),
                made: total,
                put_in: stake.map_or(put, |stake| with_unrecorded(put, stake)),
                equity: level + total,
            };
            made = total;
            point
        };
        let mut last = 0.0;
        for c in closes.iter().filter(|c| c.ts >= start && c.ts < end) {
            if let Some(open) = c.open {
                last = c.realized - before + open;
                points.push(add(c.ts, last, known, None));
            }
            known = c.open.is_some();
        }
        if let Some((now, stake)) = now
            && let Some(open) = now.open
        {
            let gain = net + open;
            match points.last_mut() {
                // An account at rest since its last day has no today to add,
                // but money may have come in since.
                Some(p) if known && (gain - last).abs() < CENT => {
                    p.return_pct = gain / stake * 100.0;
                    (p.made, p.put_in) = (gain, with_unrecorded(p.put_in, stake));
                }
                _ => points.push(add(end, gain, known, Some(stake))),
            }
        }
        Some(points)
    }
}

/// How far apart two records of the same money may be, as a share of it.
const SAME_MONEY: f64 = 0.01;

/// The deposits on record, or `stake` where it holds one not recorded yet. A
/// smaller gap is no money that moved.
fn with_unrecorded(put: f64, stake: f64) -> f64 {
    if stake - put > SAME_MONEY * put {
        stake
    } else {
        put
    }
}

/// What an account's return is measured on: `put_in`, or `left`, its balance
/// less what it realized, where the two differ by no more than two records of
/// the same money may.
fn stake(put_in: f64, left: f64) -> Option<f64> {
    let stake = if put_in - left > SAME_MONEY * put_in {
        put_in
    } else {
        left
    };
    (stake > 0.0).then_some(stake)
}

/// The UTC day a moment falls on, as Unix seconds.
fn day_of(ms: i64) -> i64 {
    const DAY_S: i64 = 86_400;
    ms.div_euclid(1000 * DAY_S) * DAY_S
}

/// One day's close of an account.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Close {
    /// The UTC day, Unix seconds.
    pub ts: i64,
    /// Realized from the first recorded day through this one.
    pub realized: f64,
    /// `None` where it is not known.
    pub open: Option<f64>,
}

/// What an account holds at the moment it was read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Holding {
    pub read_ms: i64,
    /// Without the open PnL.
    pub balance: f64,
    /// `None` where a position had no price.
    pub open: Option<f64>,
}

/// The last `days` days of a [`Capital::curve`] by themselves, as (day,
/// percent): what was made since the close they open at, open PnL included,
/// over the equity at that close and what was paid in since. `None` where they
/// reach back to `since_ms`, which the curve itself counts from; empty where
/// there was no money to measure on. `paidInCurve.ts` draws the owner's by the
/// same rule.
pub fn last_days(curve: &[PaidInPoint], since_ms: i64, days: i64) -> Option<Vec<(i64, f64)>> {
    const DAY_S: i64 = 86_400;
    let (first, last) = (curve.first()?, curve.last()?);
    let from = last.ts - days * DAY_S;
    if first.ts.min(day_of(since_ms)) - DAY_S >= from {
        return None;
    }
    // A last close with none before it in the window is told from the one before.
    let opening = curve.iter().position(|p| p.ts >= from)?;
    let opening = opening.min(curve.len().checked_sub(2)?);
    let base = &curve[opening];
    let stake = |p: &PaidInPoint| base.equity + p.put_in - base.put_in;
    if stake(last) <= 0.0 {
        return Some(Vec::new());
    }
    let share = |p: &PaidInPoint| {
        let on = stake(p);
        let made = p.made - base.made;
        if on > 0.0 { made / on * 100.0 } else { 0.0 }
    };
    Some(curve[opening..].iter().map(|p| (p.ts, share(p))).collect())
}

/// One day of [`Capital::curve`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaidInPoint {
    pub ts: i64,
    pub return_pct: f64,
    /// What the day made of the equity it opened with and the money paid in on
    /// it; `None` where the close before has no open PnL on record.
    pub day_pct: Option<f64>,
    /// Made by this close since the curve began, open PnL included.
    made: f64,
    /// Everything put in by then.
    put_in: f64,
    /// What the account was worth at this close, open PnL included.
    equity: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    type Window = (i64, Option<Vec<(i64, f64)>>);

    #[derive(serde::Deserialize)]
    struct Case {
        name: String,
        realized: f64,
        paid_in: Vec<(i64, f64)>,
        since: f64,
        net: f64,
        closes: Vec<(i64, f64, Option<f64>)>,
        now: Now,
        points: Vec<(i64, f64, Option<f64>)>,
        /// Look-backs in days; no points where the curve itself is shown.
        windows: Vec<Window>,
    }

    #[derive(serde::Deserialize)]
    struct Now {
        day: f64,
        balance: f64,
        open: f64,
    }

    #[test]
    fn the_curve_is_the_one_the_console_draws() {
        const DAY: i64 = 86_400;
        let ms = |days: f64| (days * DAY as f64 * 1000.0) as i64;
        let cases: Vec<Case> = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/paid_in_curve.json"
        )))
        .unwrap();
        for c in cases {
            let capital = Capital {
                refunded_at: None,
                paid_in: c.paid_in.iter().map(|&(d, v)| (d * DAY, v)).collect(),
                realized: c.realized,
            };
            let closes: Vec<Close> = c
                .closes
                .iter()
                .map(|&(d, realized, open)| Close {
                    ts: d * DAY,
                    realized,
                    open,
                })
                .collect();
            let now = Holding {
                read_ms: ms(c.now.day),
                balance: c.now.balance,
                open: Some(c.now.open),
            };
            let curve = capital
                .curve(&closes, ms(c.since), c.net, None, Some(now))
                .unwrap();
            assert_eq!(curve.len(), c.points.len(), "{}: {curve:?}", c.name);
            for (p, &(d, pct, day)) in curve.iter().zip(&c.points) {
                assert_eq!(p.ts, d * DAY, "{}", c.name);
                assert!((p.return_pct - pct).abs() < 1e-3, "{}: {p:?}", c.name);
                assert_eq!(p.day_pct.is_some(), day.is_some(), "{}: {p:?}", c.name);
                let own = p.day_pct.unwrap_or(0.0) - day.unwrap_or(0.0);
                assert!(own.abs() < 1e-3, "{}: {p:?}", c.name);
            }
            for (days, points) in &c.windows {
                let got = last_days(&curve, ms(c.since), *days);
                let what = format!("{}, {days} days: {got:?}", c.name);
                assert_eq!(got.is_some(), points.is_some(), "{what}");
                let (got, points) = (got.unwrap_or_default(), points.iter().flatten());
                assert_eq!(got.len(), points.clone().count(), "{what}");
                for (&(ts, pct), &(d, want)) in got.iter().zip(points) {
                    assert_eq!(ts, d * DAY, "{what}");
                    assert!((pct - want).abs() < 1e-3, "{what}");
                }
            }
        }
    }

    #[test]
    fn a_stretch_ends_before_the_close_it_is_told_to() {
        const DAY: i64 = 86_400;
        // 500 lost to 20 by day 2; refunded with 1000 on day 3.
        let capital = Capital {
            refunded_at: Some(3 * DAY),
            paid_in: vec![(0, 500.0), (3 * DAY, 1500.0)],
            realized: -470.0,
        };
        let close = |day: i64, realized| Close {
            ts: day * DAY,
            realized,
            open: Some(0.0),
        };
        let closes = [close(1, -100.0), close(2, -480.0), close(3, -470.0)];
        let drawn = capital
            .curve(&closes, 0, -470.0, Some(3 * DAY), None)
            .unwrap();
        let pct: Vec<f64> = drawn.iter().map(|p| p.return_pct).collect();
        assert_eq!(pct, [-20.0, -96.0]);
        assert_eq!(Capital::default().curve(&closes, 0, 0.0, None, None), None);
        // Without a price for what is held now, the curve ends at its last close.
        let unpriced = Holding {
            read_ms: 5 * DAY * 1000,
            balance: 1030.0,
            open: None,
        };
        let drawn = capital
            .curve(&closes, 3 * DAY * 1000, 10.0, None, Some(unpriced))
            .unwrap();
        assert_eq!(drawn.len(), 1);
        // On the 20 left and the 1000 put in.
        assert_eq!(drawn[0].return_pct, 10.0 / 1020.0 * 100.0);
    }

    #[test]
    fn a_withdrawal_leaves_what_was_put_in() {
        const DAY: i64 = 86_400;
        // 1000 at first, 700 of it lost by day 5, 200 added on day 6, the
        // 400 left after losing another 100 taken out on day 9.
        let c = Capital {
            refunded_at: None,
            paid_in: vec![(0, 1000.0), (6 * DAY, 1200.0), (9 * DAY, 800.0)],
            realized: -800.0,
        };
        let since = |day: i64| day * DAY * 1000 + 5;
        assert_eq!(c.put_in(since(5), -100.0), Some(500.0));
        assert_eq!(c.put_in(since(7), -100.0), Some(500.0));
        assert_eq!(c.put_in(since(10), 0.0), Some(0.0));
        // Every deposit counts, one that replaces money taken out too.
        let again = Capital {
            paid_in: vec![(0, 1000.0), (6 * DAY, 200.0), (9 * DAY, 1000.0)],
            realized: 0.0,
            ..Capital::default()
        };
        assert_eq!(again.put_in(since(1), 0.0), Some(1800.0));
        assert_eq!(Capital::default().put_in(0, 0.0), None);
    }
}
