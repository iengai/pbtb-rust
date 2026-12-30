use crate::domain::error::DomainError;
use crate::domain::funding::{FundingRate, FundingRateRepository};
use crate::domain::kline::KlineQuery;
use std::sync::Arc;

/// The funding of one contract now, for a browser that does not read the
/// exchange itself. It is public, so nothing here belongs to a tenant.
pub struct GetFundingRateUseCase {
    rates: Arc<dyn FundingRateRepository>,
}

impl GetFundingRateUseCase {
    pub fn new(rates: Arc<dyn FundingRateRepository>) -> Self {
        Self { rates }
    }

    /// `None` for a symbol that is not listed, settles no funding, or cannot
    /// be one; the exchange is not asked about the last.
    pub async fn execute(&self, symbol: &str) -> Result<Option<FundingRate>, DomainError> {
        if !KlineQuery::is_symbol(symbol) {
            return Ok(None);
        }
        self.rates.funding_rate(symbol).await
    }
}
