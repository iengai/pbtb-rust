//! The trades of a bot on a real exchange account, as the collector last read
//! them from the exchange.

use crate::domain::error::DomainError;
use crate::domain::paperfill::{PaperFill, PaperTotals};
use async_trait::async_trait;

/// The [`PaperFill::source`] of a trade read from Bybit.
pub const BYBIT: &str = "bybit";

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
    /// The newest rows, oldest first.
    pub fills: Vec<PaperFill>,
}

/// Read access to the recorded trades of a real account, keyed by tenant and
/// bot.
#[async_trait]
pub trait LiveFillRepository: Send + Sync {
    /// The history with its newest `cap` rows; `None` before the collector's
    /// first read of the account.
    async fn newest(
        &self,
        user_id: &str,
        bot_id: &str,
        cap: usize,
    ) -> Result<Option<LiveHistory>, DomainError>;
}
