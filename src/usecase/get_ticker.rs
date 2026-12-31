use crate::domain::error::DomainError;
use crate::domain::kline::KlineQuery;
use crate::domain::ticker::{Ticker, TickerRepository};
use std::sync::Arc;

/// One contract's market figures now, for a browser that does not read the
/// exchange itself. They are public, so nothing here belongs to a tenant.
pub struct GetTickerUseCase {
    tickers: Arc<dyn TickerRepository>,
}

impl GetTickerUseCase {
    pub fn new(tickers: Arc<dyn TickerRepository>) -> Self {
        Self { tickers }
    }

    /// `None` for a symbol that is not listed or cannot be one; the exchange
    /// is not asked about the latter.
    pub async fn execute(&self, symbol: &str) -> Result<Option<Ticker>, DomainError> {
        if !KlineQuery::is_symbol(symbol) {
            return Ok(None);
        }
        self.tickers.ticker(symbol).await
    }
}
