//! How the templates of a catalogue hang together: a family is a root and every
//! template forked from it, and its main line the chain of `next` versions from
//! the root. A parent does not list its children, so each answer is read off
//! the whole catalogue.

use crate::domain::configlineage::{Fork, ForkKind, overlap, with_changes};
use crate::domain::configtemplate::{ConfigTemplate, TemplateTexts};
use crate::domain::error::DomainError;

pub fn find<'a>(catalogue: &'a [ConfigTemplate], name: &str) -> Option<&'a ConfigTemplate> {
    catalogue.iter().find(|t| t.name == name)
}

/// The next version of the main line made from `parent`.
fn next_of<'a>(catalogue: &'a [ConfigTemplate], parent: &str) -> Option<&'a ConfigTemplate> {
    catalogue.iter().find(|t| {
        t.fork()
            .is_some_and(|f| f.kind == ForkKind::Next && f.parent == parent)
    })
}

/// Refuse `child` the place `fork` gives it where the family would stop being a
/// tree with one chain of versions: below itself; as the next version of an
/// experiment, or of a template that has one; or as an experiment while it has
/// a next version of its own. `child` need not be in the catalogue yet.
pub fn ensure_place(
    catalogue: &[ConfigTemplate],
    child: &str,
    fork: &Fork,
) -> Result<(), DomainError> {
    let parent = &fork.parent;
    let refused = |why: String| Err(DomainError::InvalidConfig(why));
    if ancestors(catalogue, parent).any(|t| t.name == child) {
        return refused(format!(
            "{parent} is {child} or made from it, and cannot be its parent"
        ));
    }
    match fork.kind {
        ForkKind::Next => {
            if let Some(next) = next_of(catalogue, parent).filter(|n| n.name != child) {
                return refused(format!(
                    "{parent} already has a next version, {}",
                    next.name
                ));
            }
            if ancestors(catalogue, parent).any(is_experiment) {
                return refused(format!(
                    "{parent} is not on the main line; promote the experiment first"
                ));
            }
        }
        ForkKind::Variant => {
            if let Some(next) = next_of(catalogue, child) {
                return refused(format!(
                    "{child} is a version of the main line: {} is its next",
                    next.name
                ));
            }
        }
    }
    Ok(())
}

fn is_experiment(template: &ConfigTemplate) -> bool {
    template.fork().is_some_and(|f| f.kind == ForkKind::Variant)
}

/// The template that takes an experiment's change into the main line, and the
/// version it follows.
pub struct Promotion<'a> {
    pub template: ConfigTemplate,
    pub parent: &'a ConfigTemplate,
}

/// Where `experiment` was made from the main line's last version, it becomes
/// the next one itself: the config that ran is the config promoted. Where the
/// main line has moved on, the experiment's own change is made to its last
/// version, as a new template under `new_id` that names the experiment in
/// `merged_from`; that combination has run nowhere.
///
/// Refused where the main line changed the same values since, and where the
/// parent was edited after the fork: the experiment would take the edit back.
pub fn promote<'a>(
    catalogue: &'a [ConfigTemplate],
    experiment: &ConfigTemplate,
    new_id: String,
    at: i64,
) -> Result<Promotion<'a>, DomainError> {
    let name = &experiment.name;
    let refused = |why: String| Err(DomainError::InvalidConfig(why));
    let Some(fork) = experiment.fork().filter(|f| f.kind == ForkKind::Variant) else {
        return refused(format!("{name} is not an experiment on another template"));
    };
    let (Some(parent), Some(tip)) = (
        find(catalogue, &fork.parent),
        main_line_tip(catalogue, name),
    ) else {
        return refused(format!(
            "the main line {name} belongs to cannot be read: a template above it is archived"
        ));
    };
    if fork.parent_moved(&parent.fingerprint()) {
        return refused(format!(
            "{} was edited after {name} was made from it; take {name}'s parent away and name it again if the difference still holds",
            parent.name
        ));
    }

    if tip.name == parent.name {
        let next = Fork {
            kind: ForkKind::Next,
            ..fork
        };
        let mut template = experiment.clone();
        template.set_fork(Some(&next))?;
        return Ok(Promotion { template, parent });
    }

    let changes = experiment.changes_from(parent);
    if let Some(clash) = overlap(&changes, &tip.changes_from(parent)) {
        return refused(format!(
            "{} differs from {} in {} too; fork it with the value wanted",
            tip.name,
            parent.name,
            clash.path.join(".")
        ));
    }
    let next = Fork {
        merged_from: Some(name.clone()),
        ..tip.as_parent(ForkKind::Next, at)
    };
    let texts = TemplateTexts {
        label: experiment.label().map(str::to_owned),
        ..TemplateTexts::default()
    };
    let config = with_changes(&tip.config_data, &changes);
    let template = tip.child(new_id, config, &next, &texts)?;
    Ok(Promotion {
        template,
        parent: tip,
    })
}

/// The last version of the main line of the family `name` belongs to. `None`
/// where an archived parent hides which line that is, or the records run in a
/// circle.
pub fn main_line_tip<'a>(
    catalogue: &'a [ConfigTemplate],
    name: &str,
) -> Option<&'a ConfigTemplate> {
    let top = ancestors(catalogue, name).last()?;
    let on_main_line = top
        .fork()
        .is_none_or(|f| f.kind == ForkKind::Next && find(catalogue, &f.parent).is_none());
    if !on_main_line {
        return None;
    }
    let mut tip = top;
    for _ in catalogue {
        match next_of(catalogue, &tip.name) {
            Some(next) => tip = next,
            None => return Some(tip),
        }
    }
    None
}

/// `name` and every template above it that is in the catalogue, nearest first;
/// no more than there are templates, so a circle ends.
fn ancestors<'a>(
    catalogue: &'a [ConfigTemplate],
    name: &str,
) -> impl Iterator<Item = &'a ConfigTemplate> {
    std::iter::successors(find(catalogue, name), |t| {
        find(catalogue, &t.fork()?.parent)
    })
    .take(catalogue.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn template(name: &str, parent: Option<(&str, &str)>) -> ConfigTemplate {
        let fork = parent.map(
            |(parent, kind)| json!({ "parent": parent, "kind": kind, "parent_sha": "", "at": 0 }),
        );
        ConfigTemplate {
            name: name.to_string(),
            description: None,
            config_data: json!({ "lab": { "fork": fork } }),
            version: None,
        }
    }

    /// `v1 - v2 - v3` with an experiment on each version and one on an
    /// experiment; `lone` is a family by itself.
    fn catalogue() -> Vec<ConfigTemplate> {
        vec![
            template("v1", None),
            template("v2", Some(("v1", "next"))),
            template("v3", Some(("v2", "next"))),
            template("x1", Some(("v1", "variant"))),
            template("x1x", Some(("x1", "variant"))),
            template("x3", Some(("v3", "variant"))),
            template("lone", None),
        ]
    }

    fn tip(catalogue: &[ConfigTemplate], name: &str) -> Option<String> {
        main_line_tip(catalogue, name).map(|t| t.name.clone())
    }

    #[test]
    fn the_tip_is_the_end_of_the_familys_own_main_line() {
        let all = catalogue();
        for name in ["v1", "v3", "x1", "x1x", "x3"] {
            assert_eq!(tip(&all, name).as_deref(), Some("v3"), "{name}");
        }
        assert_eq!(tip(&all, "lone").as_deref(), Some("lone"));
        assert_eq!(tip(&all, "no-such"), None);
    }

    #[test]
    fn an_archived_parent_hides_the_main_line_only_above_an_experiment() {
        let without_root = &catalogue()[1..];
        assert_eq!(tip(without_root, "x3").as_deref(), Some("v3"));
        assert_eq!(tip(without_root, "x1"), None, "its version is not known");
        assert_eq!(tip(without_root, "x1x"), None);
    }

    #[test]
    fn records_in_a_circle_have_no_tip() {
        for kind in ["next", "variant"] {
            let circle = [
                template("a", Some(("b", kind))),
                template("b", Some(("a", kind))),
            ];
            assert_eq!(tip(&circle, "a"), None, "{kind}");
        }
    }

    #[test]
    fn a_place_keeps_the_main_line_a_chain_and_the_family_a_tree() {
        let all = catalogue();
        let ensure = |child: &str, parent: &str, kind| {
            let fork = template(parent, None).as_parent(kind, 0);
            ensure_place(&all, child, &fork)
        };
        assert!(ensure("new", "v3", ForkKind::Next).is_ok());
        assert!(ensure("new", "v1", ForkKind::Variant).is_ok());
        assert!(ensure("new", "v1", ForkKind::Next).is_err());
        assert!(ensure("v2", "v1", ForkKind::Next).is_ok(), "it is that one");
        assert!(ensure("v1", "v1", ForkKind::Variant).is_err());
        assert!(ensure("v1", "x1x", ForkKind::Variant).is_err());
        assert!(ensure("x1x", "x3", ForkKind::Variant).is_ok());
        assert!(ensure("new", "x1", ForkKind::Next).is_err());
        assert!(
            ensure("v2", "v1", ForkKind::Variant).is_err(),
            "v3 would leave the main line with it"
        );
        assert!(ensure("v3", "v2", ForkKind::Variant).is_ok());
    }

    #[test]
    fn an_experiment_whose_parent_was_edited_since_is_not_promoted() {
        let of = |name: &str, rise: i64| ConfigTemplate {
            config_data: json!({
                "engine": { "name": "pbtb", "major": 1 },
                "strategy": { "rise": rise },
            }),
            ..template(name, None)
        };
        let parent = of("v1", 1);
        let mut experiment = of("x", 2);
        let fork = parent.as_parent(ForkKind::Variant, 0);
        experiment.set_fork(Some(&fork)).unwrap();

        let as_it_was = [parent, experiment.clone()];
        let done = promote(&as_it_was, &experiment, "new".into(), 1).unwrap();
        assert_eq!(done.template.name, "x");
        assert_eq!(done.parent.name, "v1");

        let edited = [of("v1", 3), experiment.clone()];
        let refused = promote(&edited, &experiment, "new".into(), 1)
            .err()
            .unwrap();
        assert!(refused.to_string().contains("edited after"), "{refused}");
    }
}
