//! What the console holds in front of an account until it is confirmed.

use crate::domain::bot::Bot;
use crate::domain::error::DomainError;
use crate::domain::markettrend::{MarketTrend, Spell};
use crate::domain::runtime::{BotRuntime, RuntimePhase};
use async_trait::async_trait;
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq)]
pub enum Alert {
    /// Bitcoin closes above its 200-day average: the first close of a spell,
    /// and again, as an alert of its own, once the spell calls for a review.
    AboveAverage {
        spell: Spell,
        /// The last finished day's.
        close: f64,
        average: f64,
    },
    /// The daily market check is overdue, was never made, or cannot be read,
    /// so no `AboveAverage` says nothing.
    CheckMissing {
        /// The last day that was checked.
        last_day: Option<i64>,
    },
    /// A bot that is switched on and whose task has stopped.
    BotDown {
        bot_id: String,
        name: String,
        paper: bool,
        /// When the task was seen to stop, Unix seconds.
        since: i64,
    },
}

impl Alert {
    /// What a confirmation is kept under: the same for as long as the alert
    /// is about the same event, another for the next one. `None` for an alert
    /// that only its cause going away can end.
    pub fn id(&self) -> Option<String> {
        match self {
            Alert::AboveAverage { spell, .. } => {
                let stage = if spell.calls_for_review() {
                    "review"
                } else {
                    "first"
                };
                Some(format!("btc_above_average:{stage}:{}", spell.first_day))
            }
            Alert::CheckMissing { .. } => None,
            Alert::BotDown { bot_id, since, .. } => Some(format!("bot_down:{bot_id}:{since}")),
        }
    }

    /// The alert of a bot nothing will start again, told from its last seen
    /// `runtime`. A row left in `starting` or `stopping` by a lost event is not
    /// one: its task may be running.
    pub fn of_bot(bot: &Bot, runtime: Option<&BotRuntime>) -> Option<Alert> {
        runtime
            .filter(|r| bot.enabled && r.phase == RuntimePhase::Stopped)
            .map(|r| Alert::BotDown {
                bot_id: bot.id.clone(),
                name: bot.name.clone(),
                paper: bot.is_paper(),
                since: r.observed_at,
            })
    }

    /// The alerts of the market check at `now` (Unix seconds). A spell that
    /// ended before it called for a review is not worth one.
    pub fn of_market(trend: Option<&MarketTrend>, now: i64) -> Vec<Alert> {
        let Some(trend) = trend else {
            return vec![Alert::CheckMissing { last_day: None }];
        };
        let mut alerts: Vec<Alert> = trend
            .spells
            .iter()
            .filter(|s| !s.ended || s.calls_for_review())
            .map(|s| Alert::AboveAverage {
                spell: s.clone(),
                close: trend.close,
                average: trend.average,
            })
            .collect();
        if trend.is_overdue(now) {
            alerts.push(Alert::CheckMissing {
                last_day: Some(trend.last_day),
            });
        }
        alerts
    }
}

/// Which alerts an account has confirmed.
#[async_trait]
pub trait AlertConfirmationRepository: Send + Sync {
    async fn confirmed(&self, user_id: &str) -> Result<HashSet<String>, DomainError>;

    /// Confirming twice is confirming once.
    async fn confirm(&self, user_id: &str, alert_id: &str, now: i64) -> Result<(), DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::markettrend::DAY_SECS;

    fn spell(first_day: i64, days: u32, ended: bool) -> Spell {
        Spell {
            first_day,
            days,
            ended,
        }
    }

    fn trend(spells: Vec<Spell>) -> MarketTrend {
        MarketTrend {
            last_day: 1000,
            close: 110.0,
            average: 100.0,
            spells,
        }
    }

    const NOW: i64 = 1001 * DAY_SECS + 60;

    fn ids(t: &MarketTrend, now: i64) -> Vec<Option<String>> {
        Alert::of_market(Some(t), now)
            .iter()
            .map(Alert::id)
            .collect()
    }

    #[test]
    fn the_review_is_an_alert_of_its_own_and_keeps_its_id_as_days_pass() {
        let first = ids(&trend(vec![spell(990, 1, false)]), NOW);
        assert_eq!(first, ids(&trend(vec![spell(990, 13, false)]), NOW));
        let review = ids(&trend(vec![spell(990, 14, false)]), NOW);
        assert_ne!(first, review);
        assert_eq!(review, ids(&trend(vec![spell(990, 20, true)]), NOW));
    }

    #[test]
    fn a_short_spell_that_ended_says_nothing() {
        assert!(ids(&trend(vec![spell(990, 5, true)]), NOW).is_empty());
    }

    #[test]
    fn a_missing_or_overdue_check_is_an_alert_nobody_can_confirm() {
        assert_eq!(
            Alert::of_market(None, NOW),
            [Alert::CheckMissing { last_day: None }]
        );
        let late = NOW + 2 * DAY_SECS;
        assert_eq!(ids(&trend(vec![]), late), [None]);
        assert!(ids(&trend(vec![]), NOW).is_empty());
    }
}
