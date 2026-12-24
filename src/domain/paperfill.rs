//! The trades of a paper bot's simulated account. They reach no exchange, so
//! the account's own record is the only place they can be read back from.

use crate::domain::error::DomainError;
use async_trait::async_trait;
use serde::Serialize;

/// One simulated fill, in one shape whichever runtime traded it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PaperFill {
    /// Fill time, Unix milliseconds (UTC).
    pub ts_ms: i64,
    pub symbol: String,
    /// The order's side: `buy` or `sell`.
    pub side: String,
    /// The position it trades: `long` or `short`.
    pub position_side: String,
    pub qty: f64,
    pub price: f64,
    /// In the settlement coin (USDT).
    pub fee: f64,
    /// Realized PnL of a closing fill, before the fee; zero on an opening
    /// one. `None` where it cannot be told.
    pub pnl: Option<f64>,
    /// Why the order was placed: passivbot's order type (`entry_grid_normal_long`,
    /// `close_unstuck_short`, ...) or the self-built engine's reason
    /// (`entry`, `take_profit`, ...); `unknown` when it cannot be told.
    pub reason: String,
    /// Resting order filled as maker (`true`) or crossing order as taker.
    /// `None` where the runtime does not record it.
    pub maker: Option<bool>,
    /// The runtime whose simulated account made the fill: `rs`, `py` or
    /// `pbtb1`. A bot moved between runtimes keeps one account per runtime.
    pub source: &'static str,
}

/// A simulated account that was closed when the bot was started over, kept
/// for its history. Its money has nothing to do with the running account's.
#[derive(Debug, Clone, PartialEq)]
pub struct ClosedPaperAccount {
    pub started_ms: i64,
    pub starting_balance: f64,
    /// Every fill it recorded, oldest first.
    pub fills: Vec<PaperFill>,
}

/// Read access to the fills a paper bot's simulated account has recorded,
/// keyed by tenant and bot.
#[async_trait]
pub trait PaperFillRepository: Send + Sync {
    /// Every recorded fill, oldest first. Empty when the bot has not traded.
    async fn list(&self, user_id: &str, bot_id: &str) -> Result<Vec<PaperFill>, DomainError>;

    /// The accounts the bot had before the running one, oldest first.
    async fn list_closed(
        &self,
        user_id: &str,
        bot_id: &str,
    ) -> Result<Vec<ClosedPaperAccount>, DomainError>;
}
