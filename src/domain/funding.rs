//! What holding a perpetual costs or earns at its next settlement.

use crate::domain::error::DomainError;
use async_trait::async_trait;

/// A contract's funding as the exchange estimates it now. The rate moves until
/// the settlement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FundingRate {
    /// A fraction of the position's value. Longs pay it to shorts while it is
    /// positive, shorts to longs while it is negative.
    pub rate: f64,
    /// The next settlement, Unix milliseconds (UTC).
    pub next_ms: i64,
    /// Hours between two settlements, where the exchange says.
    pub interval_hours: Option<f64>,
    /// The price the position is valued at.
    pub mark: f64,
}

#[async_trait]
pub trait FundingRateRepository: Send + Sync {
    /// `None` for a symbol the exchange does not list, or that settles no
    /// funding.
    async fn funding_rate(&self, symbol: &str) -> Result<Option<FundingRate>, DomainError>;
}
