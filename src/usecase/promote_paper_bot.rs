use crate::domain::bot::{ApiKeyRepository, Bot, BotRepository};
use crate::domain::botconfig::BotConfigRepository;
use crate::domain::clock::Clock;
use crate::domain::configswitch::{ConfigSwitchEvent, ConfigSwitchRepository};
use crate::domain::error::DomainError;
use crate::usecase::engine_routing::EngineTaskDefinitions;
use std::sync::Arc;

/// What the live bot is given that the paper bot cannot hand over.
pub struct LiveBotRequest {
    pub name: String,
    pub api_key: String,
    pub secret_key: String,
    /// The leverage a self-built engine config trades a real key at. A
    /// passivbot config carries its own, so there it must be `None`.
    pub leverage: Option<u32>,
}

pub enum PromoteOutcome {
    /// The live bot, switched off and ready to run.
    Created(Bot),
    /// A bot already answers to the requested name; nothing was written.
    NameTaken(Bot),
    /// The source bot already trades a real key.
    NotPaper,
    NotFound,
}

/// Move a paper bot's strategy onto a real account: a second bot with the
/// paper bot's own config and runtime and the caller's exchange key.
///
/// The live bot is created switched off, so real money starts with a Run of
/// its own, through the start lock like any other. The paper bot is not
/// touched: its account goes on as the reference the live one is compared to.
pub struct PromotePaperBotUseCase {
    bots: Arc<dyn BotRepository>,
    api_keys: Arc<dyn ApiKeyRepository>,
    configs: Arc<dyn BotConfigRepository>,
    config_switches: Arc<dyn ConfigSwitchRepository>,
    clock: Arc<dyn Clock>,
    engines: EngineTaskDefinitions,
}

impl PromotePaperBotUseCase {
    pub fn new(
        bots: Arc<dyn BotRepository>,
        api_keys: Arc<dyn ApiKeyRepository>,
        configs: Arc<dyn BotConfigRepository>,
        config_switches: Arc<dyn ConfigSwitchRepository>,
        clock: Arc<dyn Clock>,
        engines: EngineTaskDefinitions,
    ) -> Self {
        Self {
            bots,
            api_keys,
            configs,
            config_switches,
            clock,
            engines,
        }
    }

    pub async fn execute(
        &self,
        user_id: &str,
        paper_bot_id: &str,
        request: LiveBotRequest,
    ) -> Result<PromoteOutcome, DomainError> {
        let bots = self.bots.find_by_user_id(user_id).await?;
        let Some(paper) = bots.iter().find(|b| b.id == paper_bot_id) else {
            return Ok(PromoteOutcome::NotFound);
        };
        if !paper.is_paper() {
            return Ok(PromoteOutcome::NotPaper);
        }

        Bot::validate_name(&request.name)?;
        // The id too: the new bot's id is its name, and a bot whose id differs
        // from its name would have its config and keys overwritten.
        if let Some(taken) = bots
            .iter()
            .find(|b| b.name == request.name || b.id == request.name)
        {
            return Ok(PromoteOutcome::NameTaken(taken.clone()));
        }

        let (api_key, secret_key) = paper
            .exchange
            .validate_credentials(&request.api_key, &request.secret_key)?;
        let now = self.clock.now();
        let mut live = Bot::create(
            user_id.to_string(),
            paper.exchange,
            request.name,
            api_key,
            secret_key,
            now,
        );
        live.set_runtime(paper.runtime, now)?;
        if live.is_paper() {
            return Err(DomainError::InvalidCredentials(
                "that is a paper key; enter the API key of a real account".into(),
            ));
        }

        // Two bots on one account trade against each other's positions.
        if let Some(other) = bots.iter().find(|b| b.api_key.trim() == live.api_key) {
            return Err(DomainError::InvalidCredentials(format!(
                "bot {:?} already uses this API key; create a sub-account and a key for this bot",
                other.name
            )));
        }

        if !self.configs.exists(user_id, &paper.id).await? {
            return Err(DomainError::InvalidConfig(
                "this paper bot has no config yet; choose one first".into(),
            ));
        }
        let mut config = self
            .configs
            .get(user_id, &paper.id)
            .await?
            .copy_for(&live.id, now)?;
        let line = config.engine_line()?;
        line.ensure_trades_real_money(live.runtime)?;
        self.engines.resolve(line, live.runtime, false)?;
        config.consent_to_real_money(request.leverage)?;

        // The config goes in first, so a bot that is listed always has one. The
        // row precedes the keys, as in `AddBotUseCase`: a failure between them
        // leaves a bot its owner can see, and re-key or delete.
        self.configs.save(&config).await?;
        self.bots.save(&live).await?;
        self.api_keys.save(&live).await?;

        // An annotation on the return curve: losing it must not fail the move.
        let event = ConfigSwitchEvent::template(
            user_id.to_string(),
            live.id.clone(),
            config.template_name.clone(),
            config.template_version.clone().filter(|v| !v.is_empty()),
            now,
        );
        if let Err(e) = self.config_switches.record(&event).await {
            tracing::warn!(user_id, bot_id = %live.id, "failed to record config-switch event: {e:#}");
        }
        Ok(PromoteOutcome::Created(live))
    }
}
