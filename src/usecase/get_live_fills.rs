use crate::domain::bot::{Bot, BotRepository};
use crate::domain::configswitch::ConfigSwitchRepository;
use crate::domain::error::DomainError;
use crate::domain::livefill::{LiveFillRepository, LiveHistory};
use std::sync::Arc;

/// Where the trades of a bot's present config begin on its account, which may
/// have been traded by other configs, or by hand, before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfigStart {
    /// Unix milliseconds (UTC).
    pub since_ms: i64,
    /// Whether that is the last recorded config switch, when the config was
    /// chosen: until the bot's next start its task still trades the one before; else, with none
    /// recorded, it is when the bot was added.
    pub switched: bool,
}

pub enum LiveFillsOutcome {
    /// What was read from the exchange, its `period` opening at the start;
    /// `None` before the first read.
    History(Option<LiveHistory>, ConfigStart),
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
}

impl GetLiveFillsUseCase {
    pub fn new(
        bots: Arc<dyn BotRepository>,
        fills: Arc<dyn LiveFillRepository>,
        switches: Arc<dyn ConfigSwitchRepository>,
    ) -> Self {
        Self {
            bots,
            fills,
            switches,
        }
    }

    async fn config_start(&self, bot: &Bot) -> Result<ConfigStart, DomainError> {
        let switches = self.switches.list_for_bot(&bot.user_id, &bot.id).await?;
        let last = switches.last().map(|s| s.applied_at);
        Ok(ConfigStart {
            since_ms: last.unwrap_or(bot.created_at).saturating_mul(1000),
            switched: last.is_some(),
        })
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
        let start = self.config_start(&bot).await?;
        Ok(LiveFillsOutcome::History(
            self.fills
                .newest(user_id, &bot.id, cap, start.since_ms)
                .await?,
            start,
        ))
    }
}
