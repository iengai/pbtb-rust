use crate::domain::alert::{Alert, AlertConfirmationRepository};
use crate::domain::bot::{Bot, BotRepository};
use crate::domain::clock::Clock;
use crate::domain::error::DomainError;
use crate::domain::markettrend::MarketTrendRepository;
use crate::domain::runtime::BotRuntimeRepository;
use crate::domain::user::Role;
use futures_util::stream::{self, StreamExt, TryStreamExt};
use std::sync::Arc;

const READS_AT_ONCE: usize = 8;

/// The alerts an account has not confirmed yet, and their confirmation.
///
/// The alerts themselves are not stored, only their confirmations: each is
/// worked out from the present state on every request, so none depends on
/// having been delivered, and one whose cause is gone leaves by itself.
pub struct AlertsUseCase {
    bots: Arc<dyn BotRepository>,
    runtimes: Arc<dyn BotRuntimeRepository>,
    /// `None` where no chart bucket is configured: there is no check then.
    trend: Option<Arc<dyn MarketTrendRepository>>,
    confirmations: Arc<dyn AlertConfirmationRepository>,
    clock: Arc<dyn Clock>,
}

impl AlertsUseCase {
    pub fn new(
        bots: Arc<dyn BotRepository>,
        runtimes: Arc<dyn BotRuntimeRepository>,
        trend: Option<Arc<dyn MarketTrendRepository>>,
        confirmations: Arc<dyn AlertConfirmationRepository>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            bots,
            runtimes,
            trend,
            confirmations,
            clock,
        }
    }

    /// The market check is about the operator's own strategies, so no other
    /// account is shown it.
    pub async fn open(&self, role: Role, user_id: &str) -> Result<Vec<Alert>, DomainError> {
        let confirmed = self.confirmations.confirmed(user_id).await?;
        let mut alerts = if role.is_operator() {
            self.market().await
        } else {
            Vec::new()
        };
        alerts.extend(self.bots_down(user_id).await?);
        alerts.retain(|a| a.id().is_none_or(|id| !confirmed.contains(&id)));
        Ok(alerts)
    }

    /// `false` when no open alert has this id, which stores nothing.
    pub async fn confirm(
        &self,
        role: Role,
        user_id: &str,
        alert_id: &str,
    ) -> Result<bool, DomainError> {
        let open = self.open(role, user_id).await?;
        if !open.iter().any(|a| a.id().as_deref() == Some(alert_id)) {
            return Ok(false);
        }
        self.confirmations
            .confirm(user_id, alert_id, self.clock.now())
            .await?;
        Ok(true)
    }

    async fn market(&self) -> Vec<Alert> {
        let Some(repository) = &self.trend else {
            return Vec::new();
        };
        // An unreadable check must not cost the account its other alerts, nor
        // pass for a quiet market.
        let trend = repository.latest().await.unwrap_or_else(|e| {
            tracing::error!(error = %e, "the market check could not be read");
            None
        });
        Alert::of_market(trend.as_ref(), self.clock.now())
    }

    async fn bots_down(&self, user_id: &str) -> Result<Vec<Alert>, DomainError> {
        let bots = self.bots.find_by_user_id(user_id).await?;
        let down: Vec<Option<Alert>> = stream::iter(bots.into_iter().filter(|b| b.enabled))
            .map(|bot| self.down(bot))
            .buffered(READS_AT_ONCE)
            .try_collect()
            .await?;
        Ok(down.into_iter().flatten().collect())
    }

    async fn down(&self, bot: Bot) -> Result<Option<Alert>, DomainError> {
        let runtime = self.runtimes.find(&bot.user_id, &bot.id).await?;
        Ok(Alert::of_bot(&bot, runtime.as_ref()))
    }
}
