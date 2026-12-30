use crate::domain::error::DomainError;
use crate::domain::kline::{Kline, KlineQuery, KlineRepository, MAX_KLINES};
use std::sync::Arc;

/// The candles of one contract, for a browser that does not read the
/// exchange itself. They are public, so nothing here belongs to a tenant.
pub struct GetKlinesUseCase {
    klines: Arc<dyn KlineRepository>,
}

impl GetKlinesUseCase {
    pub fn new(klines: Arc<dyn KlineRepository>) -> Self {
        Self { klines }
    }

    /// `None` for a symbol that is not listed or cannot be one, which the
    /// exchange is not asked about.
    pub async fn execute(&self, mut query: KlineQuery) -> Result<Option<Vec<Kline>>, DomainError> {
        if !KlineQuery::is_symbol(&query.symbol) {
            return Ok(None);
        }
        query.limit = query.limit.clamp(1, MAX_KLINES);
        self.klines.klines(&query).await
    }
}
