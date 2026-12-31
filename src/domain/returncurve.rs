//! A bot's return series, as the collector writes it, read back for
//! the account that owns the bot.

use crate::domain::error::DomainError;
use async_trait::async_trait;
use serde_json::Value;

/// Read access to a bot's return series, keyed by tenant and bot.
///
/// The series is the collector's artifact — a return index, the realized PnL
/// and the net money paid in, from which the balance follows. It is handed to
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
        const DAY_S: i64 = 86_400;
        let day = since_ms.div_euclid(1000 * DAY_S) * DAY_S;
        let opening = self.paid_in.iter().rposition(|&(ts, _)| ts <= day);
        let levels = &self.paid_in[opening.unwrap_or(0)..];
        let &(_, held) = levels.first()?;
        let paid: f64 = levels.windows(2).map(|w| (w[1].1 - w[0].1).max(0.0)).sum();
        Some(held + self.realized_before(net) + paid)
    }

    /// What the series counts as realized before the moment `net` is counted
    /// from.
    pub fn realized_before(&self, net: f64) -> f64 {
        self.realized - net
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
