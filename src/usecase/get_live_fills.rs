use crate::domain::bot::BotRepository;
use crate::domain::configswitch::{ConfigSwitchRepository, TotalsStart};
use crate::domain::error::DomainError;
use crate::domain::livefill::{LiveFillRepository, LiveHistory};
use crate::domain::returncurve::ReturnCurveRepository;
use std::sync::Arc;

pub enum LiveFillsOutcome {
    /// What was read from the exchange, its `period` opening at the start;
    /// `None` before the first read.
    History(Option<LiveHistory>, TotalsStart),
    /// The bot trades a simulated account, which has its own record.
    Paper,
    NotFound,
}

/// The exchange trades of a bot on a real key, for its owner. The bot is
/// looked up under the caller's own `user_id` and its history is read under
/// the same tenant.
pub struct GetLiveFillsUseCase {
    bots: Arc<dyn BotRepository>,
    fills: Arc<dyn LiveFillRepository>,
    switches: Arc<dyn ConfigSwitchRepository>,
    curves: Arc<dyn ReturnCurveRepository>,
}

impl GetLiveFillsUseCase {
    pub fn new(
        bots: Arc<dyn BotRepository>,
        fills: Arc<dyn LiveFillRepository>,
        switches: Arc<dyn ConfigSwitchRepository>,
        curves: Arc<dyn ReturnCurveRepository>,
    ) -> Self {
        Self {
            bots,
            fills,
            switches,
            curves,
        }
    }

    /// The history with its newest `cap` rows.
    pub async fn execute(
        &self,
        user_id: &str,
        bot_id: &str,
        cap: usize,
    ) -> Result<LiveFillsOutcome, DomainError> {
        let Some(bot) = self.bots.find(user_id, bot_id).await? else {
            return Ok(LiveFillsOutcome::NotFound);
        };
        if bot.is_paper() {
            return Ok(LiveFillsOutcome::Paper);
        }
        let (switches, refunded_at) = tokio::try_join!(
            self.switches.list_for_bot(user_id, &bot.id),
            self.curves.refunded_at(user_id, &bot.id),
        )?;
        let start = TotalsStart::of(refunded_at, &switches, bot.created_at);
        Ok(LiveFillsOutcome::History(
            self.fills
                .newest(user_id, &bot.id, cap, start.since_ms)
                .await?,
            start,
        ))
    }
}
