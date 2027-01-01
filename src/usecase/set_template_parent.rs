use std::sync::Arc;

use crate::domain::clock::Clock;
use crate::domain::configlineage::ForkKind;
use crate::domain::configtemplate::ConfigTemplateRepository;
use crate::domain::error::DomainError;
use crate::domain::templatefamily::{ensure_place, find};
use crate::domain::user::Role;
use crate::usecase::fork_template::TemplateLineage;
use crate::usecase::list_templates::catalogue;

/// Name the parent of a template that was made without recording one, or take
/// the record away. Only the record is written; the answer carries what the
/// template changes of that parent, for the caller to hold against what it
/// should be.
pub struct SetTemplateParentUseCase {
    templates: Arc<dyn ConfigTemplateRepository>,
    clock: Arc<dyn Clock>,
}

impl SetTemplateParentUseCase {
    pub fn new(templates: Arc<dyn ConfigTemplateRepository>, clock: Arc<dyn Clock>) -> Self {
        Self { templates, clock }
    }

    /// `None` when no template is called `name`.
    pub async fn execute(
        &self,
        role: Role,
        name: &str,
        parent: Option<(&str, ForkKind)>,
    ) -> Result<Option<TemplateLineage>, DomainError> {
        if !role.is_operator() {
            return Err(DomainError::OperatorOnly);
        }
        let catalogue = catalogue(self.templates.as_ref()).await?;
        let Some(mut template) = find(&catalogue, name).cloned() else {
            return Ok(None);
        };
        let Some((parent, kind)) = parent else {
            template.set_fork(None)?;
            self.templates.save(&template).await?;
            return Ok(Some(TemplateLineage::of(&template, None)));
        };
        let parent = find(&catalogue, parent)
            .ok_or_else(|| DomainError::InvalidConfig(format!("no template {parent:?}")))?;
        let fork = template.fork_naming(parent, kind, self.clock.now());
        ensure_place(&catalogue, name, &fork)?;
        template.set_fork(Some(&fork))?;
        self.templates.save(&template).await?;
        Ok(Some(TemplateLineage::of(&template, Some(parent))))
    }
}
