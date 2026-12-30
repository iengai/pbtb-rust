//! The trades of a bot on a real exchange account, as the collector last read
//! them from the exchange.

use crate::domain::error::DomainError;
use crate::domain::paperfill::{PaperAccount, PaperFill, PaperTotals};
use async_trait::async_trait;

/// The [`PaperFill::source`] and [`PaperAccount::source`] of what was read from Bybit.
pub const BYBIT: &str = "bybit";

/// The part of a history from one moment on.
#[derive(Debug, Clone, PartialEq)]
pub struct PeriodTotals {
    /// Unix milliseconds (UTC); a row of this very moment is inside.
    pub since_ms: i64,
    /// Rows, fills and funding settlements.
    pub total: usize,
    pub totals: PaperTotals,
}

/// A real account's recorded history, newest part in full. A row has the shape
/// of a paper one, so both kinds of bot list their trades alike.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveHistory {
    /// Up to when the exchange has been read, Unix milliseconds (UTC).
    pub through_ms: i64,
    /// Every recorded row, fills and funding settlements.
    pub total: usize,
    /// Over every recorded row, not only `fills`.
    pub totals: PaperTotals,
    /// The same from the asked-for moment on, also over rows not in `fills`.
    pub period: PeriodTotals,
    /// The newest rows, oldest first.
    pub fills: Vec<PaperFill>,
}

/// Read access to the recorded trades and holdings of a real account, keyed by tenant and
/// bot.
#[async_trait]
pub trait LiveFillRepository: Send + Sync {
    /// The history with its newest `cap` rows and its totals from `since_ms`
    /// on; `None` before the collector's first read of the account.
    async fn newest(
        &self,
        user_id: &str,
        bot_id: &str,
        cap: usize,
        since_ms: i64,
    ) -> Result<Option<LiveHistory>, DomainError>;

    /// The totals from `since_ms` on alone; `None` like [`Self::newest`].
    async fn period(
        &self,
        user_id: &str,
        bot_id: &str,
        since_ms: i64,
    ) -> Result<Option<PeriodTotals>, DomainError>;

    /// The balance, open positions and waiting orders as last read; `None` before that.
    async fn account(
        &self,
        user_id: &str,
        bot_id: &str,
    ) -> Result<Option<PaperAccount>, DomainError>;
}
