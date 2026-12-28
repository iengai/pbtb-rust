//! A bot's return series, as the collector writes it, read back for
//! the account that owns the bot.

use crate::domain::error::DomainError;
use async_trait::async_trait;
use serde_json::Value;

/// Read access to a bot's return series, keyed by tenant and bot.
///
/// The series is the collector's artifact — a return index and the realized
/// PnL, never a balance. It is handed to the owner as the JSON it was stored
/// as, so the collector's shape can grow without a domain type chasing it.
#[async_trait]
pub trait ReturnCurveRepository: Send + Sync {
    /// `Ok(None)` when the collector has not written a series for this bot
    /// yet — a bot that has not traded, or was added since the last run.
    async fn get(&self, user_id: &str, bot_id: &str) -> Result<Option<Value>, DomainError>;

    /// The day the bot's account was last re-funded after being emptied, Unix
    /// seconds (UTC); `None` when it never was, or without a series.
    async fn refunded_at(&self, user_id: &str, bot_id: &str) -> Result<Option<i64>, DomainError>;
}
