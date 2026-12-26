use crate::domain::bot::BotRepository;
use crate::domain::error::DomainError;
use crate::domain::livefill::{LiveFillRepository, LiveHistory};
use std::sync::Arc;

pub enum LiveFillsOutcome {
    /// What was read from the exchange; `None` before the first read.
    History(Option<LiveHistory>),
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
}

impl GetLiveFillsUseCase {
    pub fn new(bots: Arc<dyn BotRepository>, fills: Arc<dyn LiveFillRepository>) -> Self {
        Self { bots, fills }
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
        Ok(LiveFillsOutcome::History(
            self.fills.newest(user_id, &bot.id, cap).await?,
        ))
    }
}
