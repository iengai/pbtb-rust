use std::sync::Arc;

use crate::domain::clock::Clock;
use crate::domain::configtemplate::ConfigTemplateRepository;
use crate::domain::error::DomainError;
use crate::domain::templatefamily::{find, promote};
use crate::domain::user::Role;
use crate::usecase::fork_template::{TemplateLineage, unused_id};
use crate::usecase::list_templates::catalogue;

/// Take an experiment's change into the main line, as [`promote`] has it. One
/// template object is written, and no bot is moved onto it.
pub struct PromoteTemplateUseCase {
    templates: Arc<dyn ConfigTemplateRepository>,
    clock: Arc<dyn Clock>,
}

impl PromoteTemplateUseCase {
    pub fn new(templates: Arc<dyn ConfigTemplateRepository>, clock: Arc<dyn Clock>) -> Self {
        Self { templates, clock }
    }

    /// The template that is now the main line's last version, or `None` when no
    /// template is called `name`.
    pub async fn execute(
        &self,
        role: Role,
        name: &str,
    ) -> Result<Option<TemplateLineage>, DomainError> {
        if !role.is_operator() {
            return Err(DomainError::OperatorOnly);
        }
        let catalogue = catalogue(self.templates.as_ref()).await?;
        let Some(experiment) = find(&catalogue, name) else {
            return Ok(None);
        };
        let id = unused_id(self.templates.as_ref()).await?;
        let done = promote(&catalogue, experiment, id, self.clock.now())?;
        self.templates.save(&done.template).await?;
        Ok(Some(TemplateLineage::of(&done.template, Some(done.parent))))
    }
}
