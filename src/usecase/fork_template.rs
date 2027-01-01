use std::sync::Arc;

use crate::domain::clock::Clock;
use crate::domain::configlineage::{Change, Fork, ForkKind, patched};
use crate::domain::configtemplate::{
    ConfigTemplate, ConfigTemplateRepository, TemplateTexts, random_template_id,
};
use crate::domain::error::DomainError;
use crate::domain::templatefamily::{ensure_place, find};
use crate::domain::user::Role;
use crate::usecase::list_templates::catalogue;
use serde_json::{Map, Value};

/// How a template stands to its parent after a write to either's record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateLineage {
    pub name: String,
    /// `None` on a template without a parent.
    pub fork: Option<Fork>,
    pub fingerprint: String,
    /// Against the parent as it is now; empty without one.
    pub changes: Vec<Change>,
}

impl TemplateLineage {
    pub(crate) fn of(template: &ConfigTemplate, parent: Option<&ConfigTemplate>) -> Self {
        Self {
            name: template.name.clone(),
            fork: template.fork(),
            fingerprint: template.fingerprint(),
            changes: parent.map_or_else(Vec::new, |p| template.changes_from(p)),
        }
    }
}

/// What a fork changes of its parent, and what the new template is called.
pub struct ForkRequest {
    pub kind: ForkKind,
    /// A JSON Merge Patch (RFC 7386) of the parent's config.
    pub patch: Map<String, Value>,
    pub texts: TemplateTexts,
}

/// Make a new template out of one in the catalogue and a change to it. Writes
/// the new object alone: the parent, and every bot on it, stays as it is.
///
/// The catalogue has no lock, so two forks at once can both become the next
/// version of one template; the listing shows both.
pub struct ForkTemplateUseCase {
    templates: Arc<dyn ConfigTemplateRepository>,
    clock: Arc<dyn Clock>,
}

impl ForkTemplateUseCase {
    pub fn new(templates: Arc<dyn ConfigTemplateRepository>, clock: Arc<dyn Clock>) -> Self {
        Self { templates, clock }
    }

    /// `None` when no template is called `parent`.
    pub async fn execute(
        &self,
        role: Role,
        parent: &str,
        request: &ForkRequest,
    ) -> Result<Option<TemplateLineage>, DomainError> {
        if !role.is_operator() {
            return Err(DomainError::OperatorOnly);
        }
        let catalogue = catalogue(self.templates.as_ref()).await?;
        let Some(parent) = find(&catalogue, parent) else {
            return Ok(None);
        };
        if request
            .texts
            .label
            .as_deref()
            .is_none_or(|l| l.trim().is_empty())
        {
            return Err(DomainError::InvalidConfig(
                "a new template needs a label".to_string(),
            ));
        }
        let config = patched(&parent.config_data, &request.patch)?;
        let fork = parent.as_parent(request.kind, self.clock.now());
        let id = unused_id(self.templates.as_ref()).await?;
        ensure_place(&catalogue, &id, &fork)?;
        let child = parent.child(id, config, &fork, &request.texts)?;
        self.templates.save(&child).await?;
        Ok(Some(TemplateLineage::of(&child, Some(parent))))
    }
}

/// An id that no template has, in the catalogue or archived.
pub(crate) async fn unused_id(
    templates: &dyn ConfigTemplateRepository,
) -> Result<String, DomainError> {
    loop {
        let id = random_template_id();
        if !templates.is_taken(&id).await? {
            return Ok(id);
        }
    }
}
