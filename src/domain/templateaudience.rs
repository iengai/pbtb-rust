//! The public catalogue's audience overlay. The committed backtest snapshot the
//! public pages list templates from carries each one's audience as it was when
//! the snapshot was built; the overlay says which templates are published now,
//! so a publish or retire reaches those pages without a rebuild.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::domain::error::DomainError;

/// The templates offered to everyone: exactly what a member is listed, so
/// publishing it tells a reader nothing a signed-in member cannot already see.
/// A template `published` does not name is retired. `templates` describes each
/// published one well enough to list it before the committed snapshot holds a
/// backtest of it, which the snapshot never will for an engine line the
/// backtest pipeline cannot run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedTemplates {
    pub generated_at: i64,
    pub published: Vec<String>,
    #[serde(default)]
    pub templates: Vec<PublishedTemplate>,
}

impl PublishedTemplates {
    /// The overlay of these templates, `published` naming exactly them.
    pub fn new(generated_at: i64, templates: Vec<PublishedTemplate>) -> Self {
        Self {
            generated_at,
            published: templates.iter().map(|t| t.name.clone()).collect(),
            templates,
        }
    }
}

/// What the public catalogue may show of a published template with no
/// backtest: what a member's chooser lists, plus its engine line. Never a
/// strategy parameter and never the description, which names some.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedTemplate {
    pub name: String,
    pub title: Option<String>,
    pub title_zh: Option<String>,
    /// The engine major line, `v8`; null on a template whose stamp is unreadable.
    pub engine: Option<String>,
    pub exchange: String,
}

#[async_trait]
pub trait TemplateAudiencePublisher: Send + Sync {
    /// Replace the public overlay with this set.
    async fn publish(&self, published: &PublishedTemplates) -> Result<(), DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_overlay_is_the_shape_the_site_and_the_scripts_read() {
        let overlay = PublishedTemplates {
            generated_at: 1_700_000_000,
            published: vec!["tpl-a".into(), "tpl-b".into()],
            templates: vec![PublishedTemplate {
                name: "tpl-a".into(),
                title: Some("A".into()),
                title_zh: None,
                engine: Some("v9".into()),
                exchange: "bybit".into(),
            }],
        };
        assert_eq!(
            serde_json::to_value(&overlay).unwrap(),
            json!({
                "generated_at": 1_700_000_000,
                "published": ["tpl-a", "tpl-b"],
                "templates": [{
                    "name": "tpl-a",
                    "title": "A",
                    "title_zh": null,
                    "engine": "v9",
                    "exchange": "bybit",
                }],
            })
        );
    }
}
