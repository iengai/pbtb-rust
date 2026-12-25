use std::sync::Arc;

use crate::domain::bot::BotRepository;
use crate::domain::clock::Clock;
use crate::domain::error::DomainError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetLeaderUrlOutcome {
    Updated,
    /// The bot already carried this value; nothing was written.
    Unchanged,
    /// The bot trades a real key; only a paper bot is a replica of someone.
    NotPaper,
    BotNotFound,
}

/// Record the copy-trading page of the leader a paper bot replicates, or clear
/// it. Any account may do so on its own bots: the link is shown to that
/// account alone.
pub struct SetBotLeaderUrlUseCase {
    bots: Arc<dyn BotRepository>,
    clock: Arc<dyn Clock>,
}

impl SetBotLeaderUrlUseCase {
    pub fn new(bots: Arc<dyn BotRepository>, clock: Arc<dyn Clock>) -> Self {
        Self { bots, clock }
    }

    pub async fn execute(
        &self,
        user_id: &str,
        bot_id: &str,
        leader_url: Option<String>,
    ) -> Result<SetLeaderUrlOutcome, DomainError> {
        let Some(mut bot) = self.bots.find(user_id, bot_id).await? else {
            return Ok(SetLeaderUrlOutcome::BotNotFound);
        };
        if !bot.is_paper() {
            return Ok(SetLeaderUrlOutcome::NotPaper);
        }
        if bot.leader_url == leader_url {
            return Ok(SetLeaderUrlOutcome::Unchanged);
        }
        bot.set_leader_url(leader_url, self.clock.now())?;
        self.bots.save(&bot).await?;
        Ok(SetLeaderUrlOutcome::Updated)
    }
}
