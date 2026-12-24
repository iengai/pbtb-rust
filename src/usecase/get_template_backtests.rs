use crate::domain::configtemplate::ConfigTemplateRepository;
use crate::domain::error::DomainError;
use crate::domain::templatebacktest::TemplateBacktestRepository;
use crate::domain::user::Role;
use crate::usecase::list_templates::listings;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::Arc;

/// The backtests kept off the public site, for the accounts that are offered
/// their templates: the operator's templates answer a member as if they had
/// none, so a member learns neither the curve nor that the template exists.
pub struct GetTemplateBacktestsUseCase {
    templates: Arc<dyn ConfigTemplateRepository>,
    backtests: Arc<dyn TemplateBacktestRepository>,
}

impl GetTemplateBacktestsUseCase {
    pub fn new(
        templates: Arc<dyn ConfigTemplateRepository>,
        backtests: Arc<dyn TemplateBacktestRepository>,
    ) -> Self {
        Self {
            templates,
            backtests,
        }
    }

    /// The backtest rows of the templates `role` is listed.
    pub async fn list(&self, role: Role) -> Result<Vec<Value>, DomainError> {
        let rows = self.backtests.index().await?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let offered: HashSet<String> = listings(self.templates.as_ref(), role)
            .await?
            .into_iter()
            .map(|l| l.name)
            .collect();
        Ok(rows
            .into_iter()
            .filter(|row| offered.contains(&row.template_name))
            .map(|row| row.headline)
            .collect())
    }

    /// One template's backtest with its curve; `None` when it has none or
    /// `role` is not offered the template.
    pub async fn get(&self, role: Role, template_name: &str) -> Result<Option<Value>, DomainError> {
        if !self.templates.exists(template_name).await? {
            return Ok(None);
        }
        let template = self.templates.get(template_name).await?;
        if !template.admits(role) || template.exchange().is_err() {
            return Ok(None);
        }
        self.backtests.get(template_name).await
    }
}
