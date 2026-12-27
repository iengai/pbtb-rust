//! Bitcoin's daily close against its own 200-day average, the sign that short
//! strategies are due a review.

use crate::domain::error::DomainError;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// Why closes cannot be read as a trend.
#[derive(Debug, PartialEq, thiserror::Error)]
pub enum ClosesError {
    #[error("{0} daily closes, {AVERAGE_DAYS} needed")]
    TooFew(usize),
    #[error("daily closes jump from day {from} to {to}")]
    Gap { from: i64, to: i64 },
}

/// How many daily closes the average takes.
pub const AVERAGE_DAYS: usize = 200;
/// How many closes in a row above the average call for a review.
pub const REVIEW_DAYS: u32 = 14;
/// How many days a spell that ended is still kept, so that a review nobody
/// has confirmed outlives a dip below the average.
const KEEP_ENDED_DAYS: i64 = 30;
/// How long after a day's close its check may take before it counts as missed.
const GRACE_SECS: i64 = 6 * 3600;

pub const DAY_SECS: i64 = 86_400;

/// One finished UTC day, numbered from the Unix epoch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DailyClose {
    pub day: i64,
    pub close: f64,
}

/// Consecutive closes above the average.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Spell {
    pub first_day: i64,
    pub days: u32,
    /// The last close is below the average again.
    pub ended: bool,
}

impl Spell {
    pub fn calls_for_review(&self) -> bool {
        self.days >= REVIEW_DAYS
    }
}

/// What the last finished day says.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarketTrend {
    /// The last finished day the check read.
    pub last_day: i64,
    pub close: f64,
    pub average: f64,
    /// Oldest first: the one still running, and those that ended lately.
    pub spells: Vec<Spell>,
}

impl MarketTrend {
    /// Read the trend off `closes`, oldest first. Refuses a list that is too
    /// short or skips a day: a spell counted over a hole would be wrong
    /// without looking wrong.
    pub fn of(closes: &[DailyClose]) -> Result<Self, ClosesError> {
        if closes.len() < AVERAGE_DAYS {
            return Err(ClosesError::TooFew(closes.len()));
        }
        if let Some(w) = closes.windows(2).find(|w| w[1].day != w[0].day + 1) {
            return Err(ClosesError::Gap {
                from: w[0].day,
                to: w[1].day,
            });
        }
        let mut spells: Vec<Spell> = Vec::new();
        let mut average = 0.0;
        for window in closes.windows(AVERAGE_DAYS) {
            let last = window[AVERAGE_DAYS - 1];
            average = window.iter().map(|c| c.close).sum::<f64>() / AVERAGE_DAYS as f64;
            let running = spells.last_mut().filter(|s| !s.ended);
            match (last.close > average, running) {
                (true, Some(spell)) => spell.days += 1,
                (true, None) => spells.push(Spell {
                    first_day: last.day,
                    days: 1,
                    ended: false,
                }),
                (false, Some(spell)) => spell.ended = true,
                (false, None) => {}
            }
        }
        let last = closes[closes.len() - 1];
        spells.retain(|s| !s.ended || s.first_day + i64::from(s.days) + KEEP_ENDED_DAYS > last.day);
        Ok(Self {
            last_day: last.day,
            close: last.close,
            average,
            spells,
        })
    }

    /// Whether a later day has closed and its check is overdue at `now`
    /// (Unix seconds).
    pub fn is_overdue(&self, now: i64) -> bool {
        now > (self.last_day + 2) * DAY_SECS + GRACE_SECS
    }
}

/// The last check, as the collector stored it.
#[async_trait]
pub trait MarketTrendRepository: Send + Sync {
    /// `None` before the first check.
    async fn latest(&self) -> Result<Option<MarketTrend>, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 200 flat closes at 100, then `tail`.
    fn trend(tail: &[f64]) -> MarketTrend {
        let closes: Vec<DailyClose> = std::iter::repeat_n(100.0, AVERAGE_DAYS)
            .chain(tail.iter().copied())
            .enumerate()
            .map(|(i, close)| DailyClose {
                day: i as i64,
                close,
            })
            .collect();
        MarketTrend::of(&closes).unwrap()
    }

    #[test]
    fn a_close_at_or_below_the_average_is_no_spell() {
        assert_eq!(trend(&[]).spells, []);
        assert_eq!(trend(&[99.0, 98.0]).spells, []);
    }

    #[test]
    fn a_spell_counts_its_closes_and_calls_for_a_review_at_fourteen() {
        let first = trend(&[110.0]);
        assert_eq!(
            first.spells,
            [Spell {
                first_day: 200,
                days: 1,
                ended: false
            }]
        );
        assert!(!trend(&[110.0; 13]).spells[0].calls_for_review());
        let review = trend(&[110.0; 14]);
        assert_eq!(review.spells[0].first_day, 200);
        assert!(review.spells[0].calls_for_review());
    }

    #[test]
    fn a_dip_ends_the_spell_and_the_next_one_counts_from_one() {
        let mut tail = vec![110.0; 14];
        tail.extend([90.0, 120.0]);
        let t = trend(&tail);
        let read: Vec<_> = t
            .spells
            .iter()
            .map(|s| (s.first_day, s.days, s.ended))
            .collect();
        assert_eq!(read, [(200, 14, true), (215, 1, false)]);
    }

    #[test]
    fn a_spell_that_ended_long_ago_is_dropped() {
        let tail = |below| {
            let mut tail = vec![110.0; 14];
            tail.extend(vec![90.0; below]);
            tail
        };
        assert_eq!(trend(&tail(30)).spells.len(), 1);
        assert_eq!(trend(&tail(31)).spells.len(), 0);
    }

    #[test]
    fn a_missing_day_or_a_short_history_is_refused() {
        let mut closes: Vec<DailyClose> = (0..=AVERAGE_DAYS as i64)
            .map(|day| DailyClose { day, close: 1.0 })
            .collect();
        assert_eq!(
            MarketTrend::of(&closes[..AVERAGE_DAYS - 1]),
            Err(ClosesError::TooFew(AVERAGE_DAYS - 1))
        );
        assert!(MarketTrend::of(&closes).is_ok());
        closes.remove(100);
        assert_eq!(
            MarketTrend::of(&closes),
            Err(ClosesError::Gap { from: 99, to: 101 })
        );
    }

    #[test]
    fn a_check_is_overdue_six_hours_after_the_next_close() {
        let t = trend(&[]);
        let next_close = (t.last_day + 2) * DAY_SECS;
        assert!(!t.is_overdue(next_close + GRACE_SECS));
        assert!(t.is_overdue(next_close + GRACE_SECS + 1));
    }
}
