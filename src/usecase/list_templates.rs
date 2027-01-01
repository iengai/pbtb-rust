use crate::domain::configlineage::{Change, Fork};
use crate::domain::configtemplate::{ConfigTemplate, ConfigTemplateRepository};
use crate::domain::engine::EngineLine;
use crate::domain::error::DomainError;
use crate::domain::exchange::Exchange;
use crate::domain::templateaudience::PublishedTemplate;
use crate::domain::user::Role;
use serde_json::Value;
use std::sync::Arc;

/// One template as a chooser shows it: its id, the title a reader picks it by,
/// the exchange it was made for, so a chooser for one bot offers only that
/// bot's exchange, the engine line it runs on (`None` on an unreadable stamp,
/// which launching refuses anyway), the level it asks for, so a surface can
/// mark what the caller cannot apply yet without hiding it, and whether it is
/// the operator's alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateListing {
    pub name: String,
    pub title: Option<String>,
    pub title_zh: Option<String>,
    pub exchange: Exchange,
    pub engine: Option<EngineLine>,
    pub min_vip_level: u8,
    pub operator_only: bool,
    /// On the operator's own listing alone.
    pub internal: Option<TemplateInternal>,
}

/// What the operator keeps on a template and reads off it against its parent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateInternal {
    pub label: Option<String>,
    pub notes: Option<String>,
    pub fork: Option<Fork>,
    pub fingerprint: String,
    /// The parent's trading content is not what it was at the fork.
    pub parent_moved: bool,
    /// The parent is not in the catalogue: archived, or never there.
    pub parent_missing: bool,
    /// Against the parent as it is now; `None` without one to compare with.
    pub changes: Option<Vec<Change>>,
    /// See [`ConfigTemplate::spike_strategy`].
    pub spike_strategy: Option<Value>,
}

impl TemplateInternal {
    fn of(template: &ConfigTemplate, catalogue: &[ConfigTemplate]) -> Self {
        let fork = template.fork();
        let parent = fork
            .as_ref()
            .and_then(|f| catalogue.iter().find(|t| t.name == f.parent));
        Self {
            label: template.label().map(str::to_owned),
            notes: template.notes().map(str::to_owned),
            fingerprint: template.fingerprint(),
            parent_moved: fork
                .as_ref()
                .zip(parent)
                .is_some_and(|(f, p)| f.parent_moved(&p.fingerprint())),
            parent_missing: fork.is_some() && parent.is_none(),
            changes: parent.map(|p| template.changes_from(p)),
            spike_strategy: template.spike_strategy().cloned(),
            fork,
        }
    }
}

pub struct ListTemplatesUseCase {
    template_repository: Arc<dyn ConfigTemplateRepository>,
}

impl ListTemplatesUseCase {
    pub fn new(template_repository: Arc<dyn ConfigTemplateRepository>) -> Self {
        Self {
            template_repository,
        }
    }

    /// Every template the caller may be offered. A level hides nothing: the
    /// list is a catalogue, and seeing what a higher level unlocks is part of
    /// what it is for. A template addressed to the operator is another matter:
    /// no member could ever apply it, so it is left out unless `role` is the
    /// operator's. Both marks sit inside each template's file, so the listing
    /// reads each one; the catalogue is a handful of objects and this is a
    /// per-click read.
    pub async fn execute(&self, role: Role) -> Result<Vec<TemplateListing>, DomainError> {
        listings(self.template_repository.as_ref(), role).await
    }
}

/// Every template of the catalogue, whole.
pub(crate) async fn catalogue(
    templates: &dyn ConfigTemplateRepository,
) -> Result<Vec<ConfigTemplate>, DomainError> {
    let mut catalogue = Vec::new();
    for name in templates.list().await? {
        catalogue.push(templates.get(&name).await?);
    }
    Ok(catalogue)
}

pub(crate) async fn listings(
    templates: &dyn ConfigTemplateRepository,
    role: Role,
) -> Result<Vec<TemplateListing>, DomainError> {
    let catalogue = catalogue(templates).await?;
    let mut listings = Vec::new();
    for template in &catalogue {
        let name = template.name.clone();
        if !template.admits(role) {
            continue;
        }
        // A template marked for an exchange this service does not trade on
        // could be applied to no bot; it is left out rather than failing the
        // whole listing.
        let exchange = match template.exchange() {
            Ok(exchange) => exchange,
            Err(e) => {
                tracing::warn!(template = %name, "template left out of the listing: {e}");
                continue;
            }
        };
        listings.push(TemplateListing {
            title: template.title().map(str::to_owned),
            title_zh: template.title_zh().map(str::to_owned),
            exchange,
            engine: template.engine_line().ok(),
            min_vip_level: template.min_vip_level(),
            operator_only: template.is_operator_only(),
            internal: role
                .is_operator()
                .then(|| TemplateInternal::of(template, &catalogue)),
            name,
        });
    }
    Ok(listings)
}

/// The templates offered to everyone: what a member is listed, and so what the
/// public catalogue may name. The listing is one page of the bucket's keys, so
/// past a thousand templates one missing here reads as retired on the public
/// pages.
pub(crate) async fn published_templates(
    templates: &dyn ConfigTemplateRepository,
) -> Result<Vec<PublishedTemplate>, DomainError> {
    Ok(listings(templates, Role::Member)
        .await?
        .into_iter()
        .map(|listing| PublishedTemplate {
            name: listing.name,
            title: listing.title,
            title_zh: listing.title_zh,
            engine: listing.engine.map(|e| e.to_string()),
            exchange: listing.exchange.as_str().to_string(),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::engine::EngineVersion;
    use async_trait::async_trait;
    use serde_json::json;

    struct Templates(Vec<ConfigTemplate>);
    #[async_trait]
    impl ConfigTemplateRepository for Templates {
        async fn get(&self, name: &str) -> Result<ConfigTemplate, DomainError> {
            self.0
                .iter()
                .find(|t| t.name == name)
                .cloned()
                .ok_or_else(|| DomainError::InvalidConfig(format!("no template {name}")))
        }
        async fn list(&self) -> Result<Vec<String>, DomainError> {
            Ok(self.0.iter().map(|t| t.name.clone()).collect())
        }
        async fn exists(&self, name: &str) -> Result<bool, DomainError> {
            Ok(self.0.iter().any(|t| t.name == name))
        }
        async fn is_taken(&self, name: &str) -> Result<bool, DomainError> {
            self.exists(name).await
        }
        async fn save(&self, _template: &ConfigTemplate) -> Result<Option<String>, DomainError> {
            unreachable!("listing never writes")
        }
    }

    fn template(name: &str, config_data: serde_json::Value) -> ConfigTemplate {
        ConfigTemplate {
            name: name.to_string(),
            description: None,
            config_data,
            version: None,
        }
    }

    fn catalogue() -> Arc<Templates> {
        Arc::new(Templates(vec![
            template("open", json!({ "pbtb": {} })),
            template(
                "gated",
                json!({ "pbtb": { "min_vip_level": 5, "title": "Gated" } }),
            ),
            template(
                "internal",
                json!({ "pbtb": { "audience": "operator", "title": "Internal" } }),
            ),
        ]))
    }

    fn open() -> TemplateListing {
        TemplateListing {
            name: "open".to_string(),
            title: None,
            title_zh: None,
            exchange: Exchange::Bybit,
            engine: Some(EngineLine::Passivbot(EngineVersion::new(7))),
            min_vip_level: 0,
            operator_only: false,
            internal: None,
        }
    }

    fn gated() -> TemplateListing {
        TemplateListing {
            name: "gated".to_string(),
            title: Some("Gated".to_string()),
            title_zh: None,
            exchange: Exchange::Bybit,
            engine: Some(EngineLine::Passivbot(EngineVersion::new(7))),
            min_vip_level: 5,
            operator_only: false,
            internal: None,
        }
    }

    fn internal() -> TemplateListing {
        TemplateListing {
            name: "internal".to_string(),
            title: Some("Internal".to_string()),
            title_zh: None,
            exchange: Exchange::Bybit,
            engine: Some(EngineLine::Passivbot(EngineVersion::new(7))),
            min_vip_level: 0,
            operator_only: true,
            internal: None,
        }
    }

    #[tokio::test]
    async fn a_member_is_listed_no_operator_only_template() {
        let uc = ListTemplatesUseCase::new(catalogue());

        let listed = uc.execute(Role::Member).await.expect("list");

        assert_eq!(
            listed,
            vec![open(), gated()],
            "a level hides nothing; the operator's template is not offered"
        );
    }

    #[tokio::test]
    async fn the_operator_is_listed_every_template() {
        let uc = ListTemplatesUseCase::new(catalogue());

        let listed = uc.execute(Role::Operator).await.expect("list");

        let listed: Vec<_> = listed
            .into_iter()
            .map(|l| {
                assert!(l.internal.is_some(), "{}", l.name);
                TemplateListing {
                    internal: None,
                    ..l
                }
            })
            .collect();
        assert_eq!(listed, vec![open(), gated(), internal()]);
    }

    #[tokio::test]
    async fn a_template_is_read_against_its_parent() {
        let parent = template("main", json!({ "strategy": { "rise": 1 } }));
        let fork = |parent_sha: &str, of: &str| json!({ "fork": { "parent": of, "kind": "variant", "parent_sha": parent_sha, "at": 1 } });
        let sha = parent.fingerprint();
        let child = |name: &str, lab: Value| {
            template(
                name,
                json!({ "lab": lab, "strategy": { "rise": 1, "floor": 2 } }),
            )
        };
        let uc = ListTemplatesUseCase::new(Arc::new(Templates(vec![
            child("child", fork(&sha, "main")),
            child("stale", fork("older", "main")),
            child("orphan", fork(&sha, "archived")),
            parent,
        ])));

        let listed = uc.execute(Role::Operator).await.expect("list");

        let read = |name: &str| {
            let listing = listed.iter().find(|l| l.name == name).unwrap();
            let i = listing.internal.clone().unwrap();
            let paths = i
                .changes
                .map(|c| c.iter().map(|c| c.path.join(".")).collect::<Vec<_>>());
            (i.parent_moved, i.parent_missing, paths)
        };
        let floor = || Some(vec!["strategy.floor".to_string()]);
        assert_eq!(read("child"), (false, false, floor()));
        assert_eq!(read("stale"), (true, false, floor()));
        assert_eq!(read("orphan"), (false, true, None));
        assert_eq!(read("main"), (false, false, None));
    }

    #[tokio::test]
    async fn each_listing_carries_its_exchange_and_an_unknown_one_is_left_out() {
        let uc = ListTemplatesUseCase::new(Arc::new(Templates(vec![
            template("hl", json!({ "pbtb": { "exchange": "hyperliquid" } })),
            template("by", json!({ "pbtb": { "exchange": "bybit" } })),
            template("xx", json!({ "pbtb": { "exchange": "binance" } })),
        ])));

        let listed = uc.execute(Role::Member).await.expect("list");

        let got: Vec<_> = listed
            .iter()
            .map(|l| (l.name.as_str(), l.exchange))
            .collect();
        assert_eq!(
            got,
            vec![("hl", Exchange::Hyperliquid), ("by", Exchange::Bybit)]
        );
    }

    #[tokio::test]
    async fn each_listing_carries_its_engine_line_and_chinese_title() {
        let uc = ListTemplatesUseCase::new(Arc::new(Templates(vec![
            template(
                "v9",
                json!({ "config_version": "v9.0.0", "pbtb": { "title_zh": " 九 " } }),
            ),
            template("v8", json!({ "bot": { "long": { "risk": {} } } })),
            template("bad", json!({ "config_version": "nine" })),
        ])));

        let listed = uc.execute(Role::Member).await.expect("list");

        let got: Vec<_> = listed
            .iter()
            .map(|l| (l.name.as_str(), l.engine, l.title_zh.as_deref()))
            .collect();
        assert_eq!(
            got,
            vec![
                (
                    "v9",
                    Some(EngineLine::Passivbot(EngineVersion::new(9))),
                    Some("九")
                ),
                (
                    "v8",
                    Some(EngineLine::Passivbot(EngineVersion::new(8))),
                    None
                ),
                ("bad", None, None),
            ]
        );
    }

    #[tokio::test]
    async fn the_published_templates_are_a_members_listing_described() {
        let templates = Templates(vec![
            template(
                "v9",
                json!({ "config_version": "v9.0.0", "pbtb": { "title": "Nine", "exchange": "hyperliquid" } }),
            ),
            template("internal", json!({ "pbtb": { "audience": "operator" } })),
        ]);

        let published = published_templates(&templates).await.expect("published");

        assert_eq!(
            published,
            vec![PublishedTemplate {
                name: "v9".into(),
                title: Some("Nine".into()),
                title_zh: None,
                engine: Some("v9".into()),
                exchange: "hyperliquid".into(),
            }]
        );
    }
}
