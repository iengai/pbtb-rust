use crate::domain::botconfig::spike_strategy;
use crate::domain::configlineage::{Change, Fork, ForkKind, config_diff, fingerprint};
use crate::domain::engine::{EngineLine, Runtime};
use crate::domain::error::DomainError;
use crate::domain::exchange::{Exchange, declared_exchange};
use crate::domain::user::Role;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::str::FromStr;

/// Whom a template is offered to, by the word every surface spells it with:
/// `everyone`, or `operator` for the operator's account alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Audience {
    Everyone,
    Operator,
}

impl Audience {
    pub fn of(operator_only: bool) -> Self {
        if operator_only {
            Self::Operator
        } else {
            Self::Everyone
        }
    }

    pub fn is_operator(self) -> bool {
        self == Self::Operator
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Everyone => "everyone",
            Self::Operator => "operator",
        }
    }
}

impl FromStr for Audience {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "everyone" => Ok(Self::Everyone),
            "operator" => Ok(Self::Operator),
            _ => Err(()),
        }
    }
}

/// Configuration template entity (predefined templates)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigTemplate {
    pub name: String,
    pub description: Option<String>,
    pub config_data: serde_json::Value,
    /// The stored object's version, which names these very bytes for as long
    /// as the store keeps them; `None` where it keeps no versions.
    pub version: Option<String>,
}

impl ConfigTemplate {
    /// The lowest VIP level that may apply this template, read from
    /// `pbtb.min_vip_level` in the template JSON. Absent, or not a
    /// non-negative integer, means open to everyone; a value past `u8` is kept
    /// at the ceiling, which no account reaches, so an operator can take a
    /// template out of use by setting it absurdly high.
    ///
    /// It lives in the template file because that is the one place a template
    /// carries metadata already, and an operator can change it by editing the
    /// object in S3 without a deploy. The level gates applying
    /// alone: listing and reading the template are not its business.
    pub fn min_vip_level(&self) -> u8 {
        self.config_data
            .get("pbtb")
            .and_then(|m| m.get("min_vip_level"))
            .and_then(|v| v.as_u64())
            .map(|v| u8::try_from(v).unwrap_or(u8::MAX))
            .unwrap_or(0)
    }

    /// Whether the template is addressed to the operator's account alone:
    /// `pbtb.audience` is the string `"operator"`. Absent, or any other value,
    /// means everyone. It lives in the template file like the level, and is set
    /// from the console's switch, which also republishes the public catalogue's
    /// overlay; an edit of the object in S3 reaches the public pages at the
    /// next switch, retitling or template script run. Anyone else is not listed
    /// it, is told it is not found when asking for it by name, and is refused
    /// applying it.
    pub fn is_operator_only(&self) -> bool {
        self.config_data
            .get("pbtb")
            .and_then(|m| m.get("audience"))
            .and_then(|v| v.as_str())
            == Some("operator")
    }

    /// Whether an account of `role` is addressed by the template's audience.
    pub fn admits(&self, role: Role) -> bool {
        !self.is_operator_only() || role.is_operator()
    }

    /// Publish the template to everyone, or retire it to the operator's
    /// account (`pbtb.audience: "operator"`). A published template carries no
    /// mark at all. Refused on a file whose root or `pbtb` block is not an
    /// object, which is not a template this can edit without losing data.
    pub fn set_operator_only(&mut self, operator_only: bool) -> Result<(), DomainError> {
        let meta = self.block_mut("pbtb")?;
        if operator_only {
            meta.insert("audience".to_string(), "operator".into());
        } else {
            meta.remove("audience");
        }
        Ok(())
    }

    /// One of the template's own blocks, made where there is none. Refused
    /// where the root or the block is not an object, which is not a template
    /// this can edit without losing data.
    fn block_mut(
        &mut self,
        block: &str,
    ) -> Result<&mut serde_json::Map<String, serde_json::Value>, DomainError> {
        let malformed =
            || DomainError::InvalidConfig(format!("template {} is not an object", self.name));
        self.config_data
            .as_object_mut()
            .ok_or_else(malformed)?
            .entry(block)
            .or_insert_with(|| serde_json::Value::Object(Default::default()))
            .as_object_mut()
            .ok_or_else(malformed)
    }

    /// Write one of the block's texts; a blank one removes it.
    fn set_text(&mut self, block: &str, field: &str, text: &str) -> Result<(), DomainError> {
        let fields = self.block_mut(block)?;
        match text.trim() {
            "" => fields.remove(field),
            text => fields.insert(field.to_string(), text.into()),
        };
        Ok(())
    }

    /// Write the texts that `texts` names and leave the others. Refuses a
    /// blank title: a template without one shows as its id.
    pub fn set_texts(&mut self, texts: &TemplateTexts) -> Result<(), DomainError> {
        for (block, field, text) in [
            ("lab", "label", &texts.label),
            ("lab", "notes", &texts.notes),
            ("pbtb", "title", &texts.title),
            ("pbtb", "title_zh", &texts.title_zh),
        ] {
            let Some(text) = text else { continue };
            if block == "pbtb" && text.trim().is_empty() {
                return Err(DomainError::InvalidConfig(format!("{field} is blank")));
            }
            self.set_text(block, field, text)?;
        }
        Ok(())
    }

    /// Record where the template comes from, or with `None` that it has no
    /// parent.
    pub fn set_fork(&mut self, fork: Option<&Fork>) -> Result<(), DomainError> {
        let Some(fork) = fork else {
            self.block_mut("lab")?.remove("fork");
            return Ok(());
        };
        let fork = serde_json::to_value(fork)
            .map_err(|e| DomainError::InvalidConfig(format!("fork record: {e}")))?;
        self.block_mut("lab")?.insert("fork".to_string(), fork);
        Ok(())
    }

    /// A record of this template, as it is now, for a child of it.
    pub fn as_parent(&self, kind: ForkKind, at: i64) -> Fork {
        Fork {
            parent: self.name.clone(),
            kind,
            parent_sha: self.fingerprint(),
            parent_version: self.version.clone(),
            at,
            adopted: false,
            merged_from: None,
            rebased_from: None,
        }
    }

    /// The record that names `parent` as this template's. One that names it
    /// already is kept, with `kind` as given: it is of an earlier moment, and
    /// so says more. Any other is made now, and marked as made after the fact.
    pub fn fork_naming(&self, parent: &ConfigTemplate, kind: ForkKind, at: i64) -> Fork {
        match self.fork() {
            Some(known) if known.parent == parent.name => Fork { kind, ..known },
            _ => Fork {
                adopted: true,
                ..parent.as_parent(kind, at)
            },
        }
    }

    /// A new template under `id` that trades `config_data`, this template's
    /// own with a change made to it. It takes over this one's public metadata,
    /// is for the operator alone until it is published, and starts an
    /// operator's record of its own. Refused where the change leaves the
    /// trading content as it was, or a config no bot could launch.
    pub fn child(
        &self,
        id: String,
        config_data: serde_json::Value,
        fork: &Fork,
        texts: &TemplateTexts,
    ) -> Result<ConfigTemplate, DomainError> {
        let mut child = ConfigTemplate {
            name: id.clone(),
            description: self.description.clone(),
            config_data,
            version: None,
        };
        if child.fingerprint() == self.fingerprint() {
            return Err(DomainError::InvalidConfig(format!(
                "nothing is changed of {}",
                self.name
            )));
        }
        child
            .engine_line()?
            .ensure_trades_on(Runtime::default(), child.exchange()?)?;
        child.block_mut("lab")?.clear();
        let meta = child.block_mut("pbtb")?;
        meta.insert("name".to_string(), id.clone().into());
        // A side may name another template than the one it is listed in; only
        // the parent's own name moves.
        let sides = meta.get_mut("strategies").and_then(|s| s.as_array_mut());
        for side in sides.into_iter().flatten() {
            if side["name"] == self.name.as_str() {
                side["name"] = id.clone().into();
            }
        }
        child.set_operator_only(true)?;
        child.set_texts(texts)?;
        child.set_fork(Some(fork))?;
        Ok(child)
    }

    /// The exchange the template was made for (`pbtb.exchange`); see
    /// [`declared_exchange`]. A chooser offers a bot the templates of its own
    /// exchange, and applying one to a bot of another is refused.
    pub fn exchange(&self) -> Result<Exchange, DomainError> {
        declared_exchange(&self.config_data)
    }

    /// What a chooser shows the template as (`pbtb.title`): the name is an
    /// opaque id that says nothing about it. `None` on a template without one.
    pub fn title(&self) -> Option<&str> {
        self.config_data
            .get("pbtb")
            .and_then(|m| m.get("title"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// The Chinese title (`pbtb.title_zh`), on the same terms as [`Self::title`].
    pub fn title_zh(&self) -> Option<&str> {
        self.config_data
            .get("pbtb")
            .and_then(|m| m.get("title_zh"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// The name the operator knows the template by (`lab.label`).
    pub fn label(&self) -> Option<&str> {
        self.lab_text("label")
    }

    /// The operator's notes on it (`lab.notes`).
    pub fn notes(&self) -> Option<&str> {
        self.lab_text("notes")
    }

    /// The template it was made from (`lab.fork`); `None` on one without a
    /// parent, and on a block that cannot be read.
    pub fn fork(&self) -> Option<Fork> {
        let fork = self.config_data.get("lab")?.get("fork")?;
        Fork::deserialize(fork)
            .inspect_err(|e| tracing::warn!(template = %self.name, "unreadable lab.fork: {e}"))
            .ok()
    }

    /// What it is called, as it is now.
    pub fn texts(&self) -> TemplateTexts {
        TemplateTexts {
            label: self.label().map(str::to_owned),
            notes: self.notes().map(str::to_owned),
            title: self.title().map(str::to_owned),
            title_zh: self.title_zh().map(str::to_owned),
        }
    }

    fn lab_text(&self, field: &str) -> Option<&str> {
        self.config_data
            .get("lab")
            .and_then(|m| m.get(field))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// See [`fingerprint`].
    pub fn fingerprint(&self) -> String {
        fingerprint(&self.config_data)
    }

    /// What it changes of `parent`'s trading content; see [`config_diff`].
    pub fn changes_from(&self, parent: &ConfigTemplate) -> Vec<Change> {
        config_diff(&parent.config_data, &self.config_data)
    }

    /// See [`spike_strategy`].
    pub fn spike_strategy(&self) -> Option<&serde_json::Value> {
        spike_strategy(&self.config_data)
    }

    /// The engine line the template runs on; see [`EngineLine::of_config`].
    pub fn engine_line(&self) -> Result<EngineLine, DomainError> {
        EngineLine::of_config(&self.config_data)
    }
}

/// What a template is called. `None` leaves a text as it is; a blank `label`
/// or `notes` removes it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TemplateTexts {
    pub label: Option<String>,
    pub notes: Option<String>,
    pub title: Option<String>,
    pub title_zh: Option<String>,
}

/// A template id as `scripts/template_naming.py` makes them: `tpl-` and eight
/// characters without the ones a reader confuses (0/o, 1/l/i).
pub fn random_template_id() -> String {
    const ALPHABET: &[u8] = b"23456789abcdefghjkmnpqrstuvwxyz";
    // Bytes from here up would favour the first letters.
    const EVEN: u8 = (256 / ALPHABET.len() * ALPHABET.len()) as u8;
    let mut id = String::from("tpl-");
    while id.len() < 12 {
        let mut byte = [0u8];
        getrandom::fill(&mut byte).expect("the OS random source");
        if byte[0] < EVEN {
            id.push(ALPHABET[usize::from(byte[0]) % ALPHABET.len()] as char);
        }
    }
    id
}

/// Repository interface for configuration templates
#[async_trait]
pub trait ConfigTemplateRepository: Send + Sync {
    /// Get a predefined template by name
    async fn get(&self, template_name: &str) -> Result<ConfigTemplate, DomainError>;

    /// List all available template names
    async fn list(&self) -> Result<Vec<String>, DomainError>;

    /// Check if template exists
    async fn exists(&self, template_name: &str) -> Result<bool, DomainError>;

    /// Whether the id names a template in the catalogue or an archived one,
    /// which comes back under it.
    async fn is_taken(&self, template_name: &str) -> Result<bool, DomainError>;

    /// Write a template back under its name and return the version written,
    /// as [`ConfigTemplate::version`] has it.
    async fn save(&self, template: &ConfigTemplate) -> Result<Option<String>, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::configlineage::ForkKind;
    use serde_json::json;

    fn template(config_data: serde_json::Value) -> ConfigTemplate {
        ConfigTemplate {
            name: "t".to_string(),
            description: None,
            config_data,
            version: None,
        }
    }

    #[test]
    fn min_level_defaults_to_open() {
        assert_eq!(template(json!({})).min_vip_level(), 0);
        assert_eq!(template(json!({ "pbtb": {} })).min_vip_level(), 0);
        assert_eq!(
            template(json!({ "pbtb": { "min_vip_level": "3" } })).min_vip_level(),
            0,
            "a string is not a level"
        );
        assert_eq!(
            template(json!({ "pbtb": { "min_vip_level": -1 } })).min_vip_level(),
            0
        );
    }

    #[test]
    fn the_audience_defaults_to_everyone() {
        assert!(!template(json!({})).is_operator_only());
        assert!(!template(json!({ "pbtb": {} })).is_operator_only());
        assert!(
            !template(json!({ "pbtb": { "audience": "member" } })).is_operator_only(),
            "the mark is the operator or everyone; any other word is everyone"
        );
        assert!(!template(json!({ "pbtb": { "audience": 1 } })).is_operator_only());
        assert!(
            !template(json!({ "audience": "operator" })).is_operator_only(),
            "the mark is ours, and ours lives under pbtb"
        );
    }

    #[test]
    fn an_audience_is_spelled_everyone_or_operator() {
        for audience in [Audience::Everyone, Audience::Operator] {
            assert_eq!(audience.as_str().parse::<Audience>(), Ok(audience));
        }
        assert_eq!(Audience::of(true), Audience::Operator);
        assert!(!Audience::of(false).is_operator());
        assert!("members".parse::<Audience>().is_err());
        assert!("Operator".parse::<Audience>().is_err());
    }

    #[test]
    fn the_audience_operator_reads_the_pbtb_block() {
        let retired = template(json!({ "pbtb": { "audience": "operator" } }));
        assert!(retired.is_operator_only());
        assert!(retired.admits(Role::Operator) && !retired.admits(Role::Member));
        assert!(template(json!({})).admits(Role::Member));
    }

    #[test]
    fn retiring_marks_the_audience_and_publishing_removes_the_mark() {
        let mut tpl = template(json!({ "pbtb": { "title": "T" }, "live": { "leverage": 3.0 } }));
        tpl.set_operator_only(true).unwrap();
        assert!(tpl.is_operator_only());
        tpl.set_operator_only(false).unwrap();
        assert!(!tpl.is_operator_only());
        assert_eq!(
            tpl.config_data,
            json!({ "pbtb": { "title": "T" }, "live": { "leverage": 3.0 } }),
            "a published template carries no mark, and nothing else moved"
        );

        let mut bare = template(json!({}));
        bare.set_operator_only(true).unwrap();
        assert!(
            bare.is_operator_only(),
            "a template without a pbtb block gains one"
        );
    }

    #[test]
    fn a_malformed_template_is_not_edited() {
        for data in [json!([]), json!({ "pbtb": "x" })] {
            let mut tpl = template(data.clone());
            assert!(matches!(
                tpl.set_operator_only(true),
                Err(DomainError::InvalidConfig(_))
            ));
            assert_eq!(tpl.config_data, data);
        }
    }

    #[test]
    fn min_level_reads_the_pbtb_block_only() {
        assert_eq!(
            template(json!({ "pbtb": { "min_vip_level": 3 } })).min_vip_level(),
            3
        );
        assert_eq!(
            template(json!({ "min_vip_level": 3 })).min_vip_level(),
            0,
            "the gate is ours, and ours lives under pbtb"
        );
    }

    #[test]
    fn an_absurd_min_level_locks_the_template_for_everyone() {
        assert_eq!(
            template(json!({ "pbtb": { "min_vip_level": 1000 } })).min_vip_level(),
            u8::MAX
        );
    }

    #[test]
    fn the_internal_record_reads_the_lab_block() {
        let bare = template(json!({ "pbtb": { "label": "x", "fork": {} } }));
        assert_eq!(
            (bare.label(), bare.notes(), bare.fork()),
            (None, None, None)
        );

        let fork = json!({ "parent": "tpl-p", "kind": "variant", "parent_sha": "ab", "at": 7 });
        let child = template(json!({ "lab": { "label": " L ", "notes": "N", "fork": fork } }));
        assert_eq!((child.label(), child.notes()), (Some("L"), Some("N")));
        let read = child.fork().expect("a fork");
        assert_eq!(
            (read.parent.as_str(), read.kind),
            ("tpl-p", ForkKind::Variant)
        );
        assert_eq!(
            serde_json::to_value(&read).unwrap(),
            fork,
            "what does not apply is not written"
        );

        let odd = template(json!({ "lab": { "fork": { "parent": "tpl-p", "kind": "twig" } } }));
        assert_eq!(odd.fork(), None);
    }

    #[test]
    fn the_title_reads_the_pbtb_block_and_a_blank_one_is_none() {
        assert_eq!(template(json!({})).title(), None);
        assert_eq!(template(json!({ "pbtb": { "title": "  " } })).title(), None);
        assert_eq!(
            template(json!({ "pbtb": { "title": "XRP only · Bold · $100" } })).title(),
            Some("XRP only · Bold · $100")
        );
    }

    /// A child of [`parent`], with one value changed.
    fn child(
        change: serde_json::Value,
        texts: &TemplateTexts,
    ) -> Result<ConfigTemplate, DomainError> {
        let parent = parent();
        let mut config = parent.config_data.clone();
        config["strategy"] = change;
        let fork = parent.as_parent(ForkKind::Variant, 7);
        parent.child("tpl-new".to_string(), config, &fork, texts)
    }

    fn parent() -> ConfigTemplate {
        ConfigTemplate {
            name: "tpl-old".to_string(),
            version: Some("v1".to_string()),
            ..template(json!({
                "engine": { "name": "pbtb", "major": 1 },
                "pbtb": {
                    "name": "tpl-old",
                    "title": "T",
                    "min_vip_level": 2,
                    "strategies": [
                        { "name": "tpl-old", "side": "short" },
                        { "name": "tpl-other", "side": "long" },
                    ],
                },
                "lab": { "label": "old", "notes": "n", "stress": {} },
                "strategy": { "rise": 1 },
            }))
        }
    }

    #[test]
    fn a_child_takes_the_public_metadata_and_starts_its_own_record() {
        let texts = TemplateTexts {
            label: Some(" new ".to_string()),
            title_zh: Some("新".to_string()),
            ..TemplateTexts::default()
        };
        let child = child(json!({ "rise": 2 }), &texts).unwrap();
        assert_eq!(
            child.config_data["pbtb"],
            json!({
                "name": "tpl-new",
                "title": "T",
                "title_zh": "新",
                "min_vip_level": 2,
                "audience": "operator",
                "strategies": [
                    { "name": "tpl-new", "side": "short" },
                    { "name": "tpl-other", "side": "long" },
                ],
            })
        );
        assert_eq!(
            child.config_data["lab"],
            json!({
                "label": "new",
                "fork": {
                    "parent": "tpl-old",
                    "kind": "variant",
                    "parent_sha": parent().fingerprint(),
                    "parent_version": "v1",
                    "at": 7,
                },
            })
        );
        assert_eq!(child.fork(), Some(parent().as_parent(ForkKind::Variant, 7)));
    }

    #[test]
    fn a_child_that_changes_nothing_or_could_not_launch_is_refused() {
        let none = TemplateTexts::default();
        for same in [
            json!({ "rise": 1.0 }),
            json!({ "rise": 1, "name": "label" }),
        ] {
            let err = child(same, &none).unwrap_err();
            assert!(err.to_string().contains("nothing is changed"), "{err}");
        }
        let broken = |edit: serde_json::Value| {
            let parent = parent();
            let mut config = parent.config_data.clone();
            for (key, value) in edit.as_object().unwrap() {
                config[key] = value.clone();
            }
            let fork = parent.as_parent(ForkKind::Variant, 7);
            parent.child("tpl-new".to_string(), config, &fork, &none)
        };
        assert!(broken(json!({ "engine": { "name": "pbtb", "major": 0 } })).is_err());
        assert!(
            broken(json!({ "strategy": {}, "pbtb": { "exchange": "hyperliquid" } })).is_err(),
            "the engine has no client for that exchange"
        );
    }

    #[test]
    fn texts_left_out_stay_and_blank_ones_go_except_a_title() {
        let mut tpl = parent();
        tpl.set_texts(&TemplateTexts {
            notes: Some("  ".to_string()),
            title: Some("New".to_string()),
            ..TemplateTexts::default()
        })
        .unwrap();
        assert_eq!(tpl.label(), Some("old"));
        assert_eq!(tpl.notes(), None);
        assert_eq!(tpl.title(), Some("New"));
        assert_eq!(tpl.fingerprint(), parent().fingerprint());
        let blank = TemplateTexts {
            title: Some(" ".to_string()),
            ..TemplateTexts::default()
        };
        assert!(tpl.set_texts(&blank).is_err());
    }

    #[test]
    fn a_template_id_is_spelled_as_the_scripts_spell_one() {
        let ids: std::collections::HashSet<String> =
            (0..200).map(|_| random_template_id()).collect();
        assert_eq!(ids.len(), 200);
        for id in ids {
            let code = id.strip_prefix("tpl-").unwrap();
            assert_eq!(code.len(), 8);
            assert!(
                code.chars()
                    .all(|c| matches!(c, '2'..='9' | 'a'..='z') && !"ilo".contains(c)),
                "{id}"
            );
        }
    }
}
