use crate::domain::bot::{ApiKeyRepository, Bot, BotRepository};
use crate::domain::botconfig::{BotConfig, BotConfigRepository};
use crate::domain::clock::Clock;
use crate::domain::configswitch::{ConfigSwitchEvent, ConfigSwitchRepository};
use crate::domain::error::DomainError;
use crate::domain::exchange::ensure_same_exchange;
use crate::domain::runtime::{StartClaim, StartLockRepository};
use crate::usecase::engine_routing::EngineTaskDefinitions;
use std::sync::Arc;

/// A `stale_after` under which no held start lock counts as abandoned.
const NEVER_STALE: i64 = i64::MAX;

/// The bot that is to trade the paper bot's strategy with real money.
pub enum LiveTarget {
    New {
        name: String,
        api_key: String,
        secret_key: String,
    },
    /// A bot that already holds a real key. It keeps its name and key; its
    /// config is replaced.
    Existing { bot_id: String },
}

pub struct LiveBotRequest {
    pub target: LiveTarget,
    /// The leverage a self-built engine config trades a real key at. A
    /// passivbot config carries its own, so there it must be `None`.
    pub leverage: Option<u32>,
}

pub enum PromoteOutcome {
    /// The new live bot, switched off and ready to run.
    Created(Bot),
    /// The existing bot, switched off, with the paper bot's config.
    Replaced(Bot),
    /// A bot already answers to the requested name; nothing was written.
    NameTaken(Bot),
    /// The existing bot has a task that is not stopped; nothing was written.
    TargetNotStopped(Bot),
    /// The source bot already trades a real key.
    NotPaper,
    /// The paper bot or the existing bot is not one of the account's.
    NotFound,
}

/// Move a paper bot's strategy onto a real account: a new bot, or an existing
/// stopped one, gets the paper bot's own config and runtime.
///
/// The live bot is left switched off, so real money starts with a Run of its
/// own, through the start lock like any other. The paper bot is not touched:
/// its account goes on as the reference the live one is compared to.
pub struct PromotePaperBotUseCase {
    bots: Arc<dyn BotRepository>,
    locks: Arc<dyn StartLockRepository>,
    api_keys: Arc<dyn ApiKeyRepository>,
    configs: Arc<dyn BotConfigRepository>,
    config_switches: Arc<dyn ConfigSwitchRepository>,
    clock: Arc<dyn Clock>,
    engines: EngineTaskDefinitions,
}

impl PromotePaperBotUseCase {
    pub fn new(
        bots: Arc<dyn BotRepository>,
        locks: Arc<dyn StartLockRepository>,
        api_keys: Arc<dyn ApiKeyRepository>,
        configs: Arc<dyn BotConfigRepository>,
        config_switches: Arc<dyn ConfigSwitchRepository>,
        clock: Arc<dyn Clock>,
        engines: EngineTaskDefinitions,
    ) -> Self {
        Self {
            bots,
            locks,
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
        match request.target {
            LiveTarget::New {
                name,
                api_key,
                secret_key,
            } => {
                Bot::validate_name(&name)?;
                // The id too: the new bot's id is its name, and a bot whose id
                // differs from its name would have its config and keys
                // overwritten.
                if let Some(taken) = bots.iter().find(|b| b.name == name || b.id == name) {
                    return Ok(PromoteOutcome::NameTaken(taken.clone()));
                }
                let (api_key, secret_key) =
                    paper.exchange.validate_credentials(&api_key, &secret_key)?;
                let now = self.clock.now();
                let mut live = Bot::create(
                    user_id.to_string(),
                    paper.exchange,
                    name,
                    api_key,
                    secret_key,
                    now,
                );
                live.set_runtime(paper.runtime, now)?;
                ensure_own_real_account(&live, &bots)?;
                let config = self
                    .live_config(paper, &live, request.leverage, now)
                    .await?;

                // The config goes in first, so a bot that is listed always has
                // one. The row precedes the keys, as in `AddBotUseCase`: a
                // failure between them leaves a bot its owner can see, and
                // re-key or delete.
                self.configs.save(&config).await?;
                self.bots.save(&live).await?;
                self.api_keys.save(&live).await?;
                self.mark_switch(&config).await;
                Ok(PromoteOutcome::Created(live))
            }
            LiveTarget::Existing { bot_id } => {
                let Some(live) = bots.iter().find(|b| b.id == bot_id) else {
                    return Ok(PromoteOutcome::NotFound);
                };
                ensure_own_real_account(live, &bots)?;
                ensure_same_exchange(paper.exchange, live.exchange)?;
                // The start lock, held over the writes: a Run in between would
                // start real money on a bot this reports as switched off. An
                // abandoned lock is left to a Run, which asks ECS about its
                // task first.
                let claim = self
                    .locks
                    .try_acquire_start(user_id, &live.id, self.clock.now(), NEVER_STALE)
                    .await?;
                if claim != StartClaim::Acquired {
                    return Ok(PromoteOutcome::TargetNotStopped(live.clone()));
                }
                let replaced = self.replace_config(paper, &live.id, request.leverage).await;
                let released = self
                    .locks
                    .release_start(user_id, &live.id, self.clock.now())
                    .await;
                if let Err(e) = released {
                    tracing::warn!(user_id, bot_id = %live.id, "failed to release start lock: {e:#}");
                }
                replaced
            }
        }
    }

    /// Give a live bot the paper bot's config and runtime and switch it off.
    /// The caller holds the bot's start lock.
    async fn replace_config(
        &self,
        paper: &Bot,
        bot_id: &str,
        leverage: Option<u32>,
    ) -> Result<PromoteOutcome, DomainError> {
        let Some(mut live) = self.bots.find_consistent(&paper.user_id, bot_id).await? else {
            return Ok(PromoteOutcome::NotFound);
        };
        let now = self.clock.now();
        live.set_runtime(paper.runtime, now)?;
        // A bot whose task ended by itself is still switched on.
        live.disable(now);
        let config = self.live_config(paper, &live, leverage, now).await?;
        // The row first: a failure between the two leaves the bot switched off,
        // and the move can be repeated.
        self.bots.save(&live).await?;
        self.configs.save(&config).await?;
        self.mark_switch(&config).await;
        Ok(PromoteOutcome::Replaced(live))
    }

    /// The paper bot's config as `live` runs it on a real key, refused when it
    /// could not trade there.
    async fn live_config(
        &self,
        paper: &Bot,
        live: &Bot,
        leverage: Option<u32>,
        now: i64,
    ) -> Result<BotConfig, DomainError> {
        if !self.configs.exists(&paper.user_id, &paper.id).await? {
            return Err(DomainError::InvalidConfig(
                "this paper bot has no config yet; choose one first".into(),
            ));
        }
        let mut config = self
            .configs
            .get(&paper.user_id, &paper.id)
            .await?
            .copy_for(&live.id, now)?;
        let line = config.engine_line()?;
        line.ensure_trades_real_money(live.runtime)?;
        self.engines.resolve(line, live.runtime, false)?;
        config.consent_to_real_money(leverage)?;
        Ok(config)
    }

    /// An annotation on the return curve: losing it must not fail the move.
    async fn mark_switch(&self, config: &BotConfig) {
        let event = ConfigSwitchEvent::template(
            config.user_id.clone(),
            config.bot_id.clone(),
            config.template_name.clone(),
            config.template_version.clone().filter(|v| !v.is_empty()),
            config.updated_at,
        );
        if let Err(e) = self.config_switches.record(&event).await {
            tracing::warn!(
                user_id = %config.user_id,
                bot_id = %config.bot_id,
                "failed to record config-switch event: {e:#}"
            );
        }
    }
}

/// Refuse a paper key, and a key another bot uses: two bots on one account
/// trade against each other's positions. A second key of the same account is
/// not detected.
fn ensure_own_real_account(live: &Bot, bots: &[Bot]) -> Result<(), DomainError> {
    if live.is_paper() {
        return Err(DomainError::InvalidCredentials(
            "that is a paper key; a live bot needs the API key of a real account".into(),
        ));
    }
    let key = live.api_key.trim();
    match bots
        .iter()
        .find(|b| b.id != live.id && b.api_key.trim() == key)
    {
        None => Ok(()),
        Some(other) => Err(DomainError::InvalidCredentials(format!(
            "bot {:?} already uses this API key; the live bot needs a sub-account and a key of its own",
            other.name
        ))),
    }
}
