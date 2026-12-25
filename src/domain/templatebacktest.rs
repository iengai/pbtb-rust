//! A template's backtest, as `scripts/backtest_engine_templates.py` uploads
//! it, read back for the accounts that are offered the template.

use crate::domain::error::DomainError;
use async_trait::async_trait;
use serde_json::Value;

/// One template's headline numbers, without its curve.
pub struct TemplateBacktestRow {
    pub template_name: String,
    /// The row as stored, its name included.
    pub headline: Value,
}

/// Read access to the backtests kept out of the public site: those of the
/// self-built engine's templates, whose existence is not public.
///
/// The artifacts are the script's, in the shape of the site's committed ones
/// (metrics and an indexed equity curve, never a strategy parameter), and are
/// handed on as the JSON they were stored as.
#[async_trait]
pub trait TemplateBacktestRepository: Send + Sync {
    /// One row per backtested template, without its curve; empty before the
    /// first upload.
    async fn index(&self) -> Result<Vec<TemplateBacktestRow>, DomainError>;

    /// `Ok(None)` for a template with no uploaded backtest.
    async fn get(&self, template_name: &str) -> Result<Option<Value>, DomainError>;
}
