//! What a perpetual trades at now, and how it traded over the last 24 hours.

use crate::domain::error::DomainError;
use async_trait::async_trait;

/// A contract's figures as the exchange gives them. A figure is `None` where
/// the exchange has none, as a spread on an empty book.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ticker {
    pub last: f64,
    /// The price positions are valued at.
    pub mark: f64,
    pub index: Option<f64>,
    /// A fraction: 0.05 is 5 % up.
    pub change_24h: Option<f64>,
    pub high_24h: Option<f64>,
    pub low_24h: Option<f64>,
    /// In the base coin.
    pub volume_24h: Option<f64>,
    /// In the quote coin.
    pub turnover_24h: Option<f64>,
    /// The coin's own spot turnover on the same exchange, in the quote coin;
    /// `None` where it has no spot market there or that was not read.
    pub spot_turnover_24h: Option<f64>,
    /// In the base coin.
    pub open_interest: Option<f64>,
    /// In the quote coin.
    pub open_interest_value: Option<f64>,
    pub bid: Option<f64>,
    pub ask: Option<f64>,
    /// `None` on a contract that settles no funding.
    pub funding: Option<Funding>,
}

/// Funding as the exchange estimates it now. The rate moves until the
/// settlement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Funding {
    /// A fraction of the position's value. Longs pay it to shorts while it is
    /// positive, shorts to longs while it is negative.
    pub rate: f64,
    /// The next settlement, Unix milliseconds (UTC).
    pub next_ms: i64,
    /// Hours between two settlements, where the exchange says.
    pub interval_hours: Option<f64>,
}

#[async_trait]
pub trait TickerRepository: Send + Sync {
    /// `None` for a symbol the exchange does not list.
    async fn ticker(&self, symbol: &str) -> Result<Option<Ticker>, DomainError>;
}
