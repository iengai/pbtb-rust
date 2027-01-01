use std::sync::Arc;

use crate::domain::clock::Clock;
use crate::domain::configtemplate::{ConfigTemplateRepository, TemplateTexts};
use crate::domain::error::DomainError;
use crate::domain::templateaudience::TemplateAudiencePublisher;
use crate::domain::user::Role;
use crate::usecase::set_template_audience::publish_overlay;

/// Rewrite what a template is called: the operator's name and notes, the
/// titles everyone reads. Its trading content is written back as read.
///
/// A title given for a published template also rebuilds the public catalogue's
/// overlay, which carries it; repeating the call repairs a publish that failed
/// after the save.
pub struct SetTemplateLabelsUseCase {
    templates: Arc<dyn ConfigTemplateRepository>,
    clock: Arc<dyn Clock>,
    publisher: Option<Arc<dyn TemplateAudiencePublisher>>,
}

impl SetTemplateLabelsUseCase {
    pub fn new(
        templates: Arc<dyn ConfigTemplateRepository>,
        clock: Arc<dyn Clock>,
        publisher: Option<Arc<dyn TemplateAudiencePublisher>>,
    ) -> Self {
        Self {
            templates,
            clock,
            publisher,
        }
    }

    /// The texts as they are now, or `None` when no template is called `name`.
    pub async fn execute(
        &self,
        role: Role,
        name: &str,
        texts: &TemplateTexts,
    ) -> Result<Option<TemplateTexts>, DomainError> {
        if !role.is_operator() {
            return Err(DomainError::OperatorOnly);
        }
        // A put under a name the catalogue does not list would create a template.
        if !self.templates.list().await?.iter().any(|n| n == name) {
            return Ok(None);
        }
        let mut template = self.templates.get(name).await?;
        template.set_texts(texts)?;
        self.templates.save(&template).await?;
        let titled = texts.title.is_some() || texts.title_zh.is_some();
        if titled && !template.is_operator_only() {
            publish_overlay(
                self.templates.as_ref(),
                self.clock.as_ref(),
                self.publisher.as_deref(),
            )
            .await?;
        }
        Ok(Some(template.texts()))
    }
}
