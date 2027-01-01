//! Where a configuration template comes from and what it changes: the record
//! of its parent (`lab.fork`), the fingerprint of a config's trading content,
//! and the differences between two configs.

use crate::domain::error::DomainError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// Top-level blocks that are not trading content: the bot manager's metadata,
/// the operator's record, and what passivbot's backtester and optimizer read.
/// [`PAPER_FILL_BUFFER`] is the one key of them that trades.
const NOT_TRADED: [&str; 4] = ["pbtb", "lab", "backtest", "optimize"];

/// How far past a passivbot paper bot's order the price must go to fill it.
/// Both paper runtimes read it from the `backtest` block.
const PAPER_FILL_BUFFER: [&str; 2] = ["backtest", "limit_order_fill_buffer_fraction"];

/// Paths written for one bot when it takes a template or moves to real money.
pub const PER_BOT_PATHS: [&[&str]; 3] = [
    &["live", "user"],
    &["live", "account", "user"],
    &["live", "real_money"],
];

/// The blocks that say what a template is, rather than what it trades.
const METADATA: [&str; 2] = ["pbtb", "lab"];

/// A label in the engine's reports that no order depends on.
const LABEL_PATH: &[&str] = &["strategy", "name"];

/// How a template stands to its parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForkKind {
    /// An experiment that changes one variable of its parent.
    Variant,
    /// The next version of the main line.
    Next,
}

/// The `lab.fork` block: the template this one was made from, as it was then.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fork {
    pub parent: String,
    pub kind: ForkKind,
    /// The parent's [`fingerprint`] at `at`.
    pub parent_sha: String,
    /// The parent object's version in the store at `at`; `None` where the
    /// store keeps none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_version: Option<String>,
    /// Unix seconds.
    pub at: i64,
    /// The parent was named after the fact, so `at`, `parent_sha` and
    /// `parent_version` are of that moment and not of the copy.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub adopted: bool,
    /// The experiment whose change this version of the main line took in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_from: Option<String>,
    /// The older experiment whose change this one repeats on a newer parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rebased_from: Option<String>,
}

impl Fork {
    /// Whether the parent's trading content is not what it was at the fork.
    /// `now` is the parent's present [`fingerprint`].
    pub fn parent_moved(&self, now: &str) -> bool {
        self.parent_sha != now
    }
}

/// One difference between two configs. `from` is `None` where the path is new,
/// `to` where it is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub path: Vec<String>,
    pub from: Option<Value>,
    pub to: Option<Value>,
}

/// The sha256, in hex, of a config's trading content: blind to metadata, to
/// what is written per bot, to key order, and to `3` against `3.0`. The
/// scripts' `trading_sha` is another value; the two are never compared.
pub fn fingerprint(config: &Value) -> String {
    // serde_json's map iterates in key order, so equal content prints equal.
    let content = numbers_by_value(trading_content(config));
    hex::encode(Sha256::digest(content.to_string()))
}

/// What `child` changes of `parent`'s trading content, in key order, each value
/// as its config writes it. Empty exactly where the two fingerprints are equal.
/// Objects are walked, anything else, an array included, is compared whole.
pub fn config_diff(parent: &Value, child: &Value) -> Vec<Change> {
    let mut changes = Vec::new();
    walk(
        &mut Vec::new(),
        &trading_content(parent),
        &trading_content(child),
        &mut changes,
    );
    changes
}

fn walk(path: &mut Vec<String>, from: &Value, to: &Value, out: &mut Vec<Change>) {
    let (Value::Object(old), Value::Object(new)) = (from, to) else {
        if numbers_by_value(from.clone()) != numbers_by_value(to.clone()) {
            out.push(Change {
                path: path.clone(),
                from: Some(from.clone()),
                to: Some(to.clone()),
            });
        }
        return;
    };
    let added = new.keys().filter(|k| !old.contains_key(*k));
    let mut keys: Vec<&String> = old.keys().chain(added).collect();
    keys.sort();
    for key in keys {
        path.push(key.clone());
        match (old.get(key), new.get(key)) {
            (Some(a), Some(b)) => walk(path, a, b, out),
            (a, b) => out.push(Change {
                path: path.clone(),
                from: a.cloned(),
                to: b.cloned(),
            }),
        }
        path.pop();
    }
}

fn trading_content(config: &Value) -> Value {
    let mut content = config.clone();
    let Some(fields) = content.as_object_mut() else {
        return content;
    };
    let [block, key] = PAPER_FILL_BUFFER;
    let fill_buffer = fields.get(block).and_then(|b| b.get(key)).cloned();
    for block in NOT_TRADED {
        fields.remove(block);
    }
    if let Some(buffer) = fill_buffer {
        fields.insert(
            block.to_string(),
            Value::Object(Map::from_iter([(key.to_string(), buffer)])),
        );
    }
    for path in PER_BOT_PATHS {
        remove(fields, path);
    }
    remove(fields, LABEL_PATH);
    content
}

/// `config` with `patch` applied, a JSON Merge Patch (RFC 7386): an object is
/// merged key by key, `null` removes a key, anything else replaces the value.
/// Refused where the patch writes metadata or a value set for one bot, which a
/// template's trading content does not hold.
pub fn patched(config: &Value, patch: &Map<String, Value>) -> Result<Value, DomainError> {
    let metadata = METADATA.iter().map(std::slice::from_ref);
    let refused = metadata
        .chain(PER_BOT_PATHS)
        .find(|path| writes(patch, path));
    if let Some(path) = refused {
        return Err(DomainError::InvalidConfig(format!(
            "the patch writes {}, which is not a template's trading content",
            path.join(".")
        )));
    }
    let mut out = config.clone();
    merge(&mut out, &Value::Object(patch.clone()));
    Ok(out)
}

/// Whether a merge patch writes `path`, or replaces an object on the way to it.
fn writes(patch: &Map<String, Value>, path: &[&str]) -> bool {
    let [key, rest @ ..] = path else {
        return true;
    };
    match patch.get(*key) {
        None => false,
        Some(Value::Object(inner)) => writes(inner, rest),
        Some(_) => true,
    }
}

fn merge(target: &mut Value, patch: &Value) {
    let Value::Object(patch) = patch else {
        *target = patch.clone();
        return;
    };
    let fields = object(target);
    for (key, value) in patch {
        if value.is_null() {
            fields.remove(key);
        } else {
            merge(fields.entry(key.clone()).or_insert(Value::Null), value);
        }
    }
}

/// `value` as an object, made an empty one where it is anything else.
fn object(value: &mut Value) -> &mut Map<String, Value> {
    if !value.is_object() {
        *value = Value::Object(Map::new());
    }
    value.as_object_mut().expect("an object by now")
}

/// `config` with the differences [`config_diff`] found made to it. What the
/// diff leaves out, the metadata and the per-bot values, stays as it is.
pub fn with_changes(config: &Value, changes: &[Change]) -> Value {
    let mut out = config.clone();
    for change in changes {
        let path: Vec<&str> = change.path.iter().map(String::as_str).collect();
        match (&change.to, &change.from) {
            (Some(to), _) => set(&mut out, &path, to),
            (None, Some(from)) => unset(object(&mut out), &path, from),
            (None, None) => {}
        }
    }
    out
}

/// An object is set key by key, so that a key beside it which the diff does
/// not cover is kept.
fn set(target: &mut Value, path: &[&str], to: &Value) {
    match (path, to) {
        ([key, rest @ ..], _) => {
            let inner = object(target).entry(*key).or_insert(Value::Null);
            set(inner, rest, to);
        }
        ([], Value::Object(fields)) => {
            object(target);
            for (key, value) in fields {
                set(target, &[key], value);
            }
        }
        ([], _) => *target = to.clone(),
    }
}

/// Remove what the diff saw at `path`, key by key, so that a key
/// beside it which the diff does not cover is kept.
fn unset(fields: &mut Map<String, Value>, path: &[&str], from: &Value) {
    let [key, rest @ ..] = path else { return };
    let inner = fields.get_mut(*key).and_then(Value::as_object_mut);
    if let Some(inner) = inner {
        if !rest.is_empty() {
            return unset(inner, rest, from);
        }
        for (key, value) in from.as_object().into_iter().flatten() {
            unset(inner, &[key], value);
        }
        if !inner.is_empty() {
            return;
        }
    }
    if rest.is_empty() {
        fields.remove(*key);
    }
}

/// The first path of `ours` that `theirs` changes too: the same one, or one
/// inside the other.
pub fn overlap<'a>(ours: &'a [Change], theirs: &[Change]) -> Option<&'a Change> {
    ours.iter().find(|a| {
        theirs
            .iter()
            .any(|b| a.path.starts_with(&b.path) || b.path.starts_with(&a.path))
    })
}

/// Remove `path`, and every object on the way to it that is then empty: one
/// made only to hold a per-bot value is not a difference from the template.
fn remove(fields: &mut Map<String, Value>, path: &[&str]) {
    match path {
        [] => {}
        [key] => {
            fields.remove(*key);
        }
        [key, rest @ ..] => {
            let Some(inner) = fields.get_mut(*key).and_then(Value::as_object_mut) else {
                return;
            };
            remove(inner, rest);
            if inner.is_empty() {
                fields.remove(*key);
            }
        }
    }
}

/// Every whole number as an integer, so `3` and `3.0` are one value. A float
/// past 2^53 stays one: it does not name a single integer.
fn numbers_by_value(value: Value) -> Value {
    const EXACT: f64 = 9_007_199_254_740_992.0;
    match value {
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() <= EXACT => Value::from(f as i64),
            _ => Value::Number(n),
        },
        Value::Array(items) => items.into_iter().map(numbers_by_value).collect(),
        Value::Object(fields) => fields
            .into_iter()
            .map(|(k, v)| (k, numbers_by_value(v)))
            .collect(),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config() -> Value {
        json!({
            "engine": { "name": "pbtb", "major": 1 },
            "pbtb": { "title": "T" },
            "lab": { "label": "L" },
            "strategy": {
                "name": "a",
                "entry": { "spike": { "rise": 0.5, "days": 3 } },
                "exit": { "steps": [1, 2] },
            },
        })
    }

    fn with(edit: impl FnOnce(&mut Value)) -> Value {
        let mut edited = config();
        edit(&mut edited);
        edited
    }

    /// Both readings of "the same content", which must never disagree.
    fn same(a: &Value, b: &Value) -> bool {
        let same = fingerprint(a) == fingerprint(b);
        assert_eq!(same, config_diff(a, b).is_empty(), "{a} against {b}");
        same
    }

    #[test]
    fn the_fingerprint_is_blind_to_labels_and_to_how_a_value_is_written() {
        let reordered: Value = serde_json::from_str(
            r#"{"strategy": {"exit": {"steps": [1.0, 2]}, "entry": {"spike": {"days": 3.0, "rise": 0.5}}, "name": "b"},
                "engine": {"major": 1, "name": "pbtb"}}"#,
        )
        .unwrap();
        assert!(same(&config(), &reordered));
        for edit in [
            json!({ "pbtb": { "title": "other" } }),
            json!({ "lab": { "fork": { "parent": "tpl-x" } } }),
            json!({ "optimize": { "iters": 5 } }),
            json!({ "backtest": { "start_date": "2024" } }),
            json!({ "live": { "user": "bot" } }),
            json!({ "live": { "account": { "user": "bot" } } }),
            json!({ "live": { "user": "bot", "real_money": { "leverage": 5 } } }),
        ] {
            let edited = with(|c| {
                for (key, value) in edit.as_object().unwrap() {
                    c[key] = value.clone();
                }
            });
            assert!(same(&config(), &edited), "{edit}");
        }
    }

    #[test]
    fn the_fingerprint_moves_with_any_trading_value() {
        for edited in [
            with(|c| c["strategy"]["entry"]["spike"]["rise"] = json!(0.5000000000000001)),
            with(|c| c["strategy"]["entry"]["spike"]["days"] = json!(4)),
            with(|c| c["strategy"]["exit"]["steps"] = json!([2, 1])),
            with(|c| c["strategy"]["entry"]["spike"]["guard"] = json!({})),
            with(|c| c["paper"] = json!({ "slippage": 0.1 })),
            with(|c| c["live"] = json!({ "user": "bot", "leverage": 3 })),
            with(|c| c["backtest"] = json!({ "limit_order_fill_buffer_fraction": 0.1 })),
            with(|c| c["engine"]["major"] = json!(2)),
        ] {
            assert!(!same(&config(), &edited), "{edited}");
        }
    }

    #[test]
    fn a_diff_names_what_is_new_gone_and_changed() {
        let child = with(|c| {
            let spike = c["strategy"]["entry"]["spike"].as_object_mut().unwrap();
            spike.remove("days");
            spike.insert("guard".into(), json!({ "limit": 1.0 }));
            spike["rise"] = json!(0.25);
            c["strategy"]["exit"]["steps"] = json!([1, 3]);
        });
        let path = |p: &str| p.split('.').map(str::to_owned).collect::<Vec<_>>();
        let change = |p: &str, from: Option<Value>, to: Option<Value>| Change {
            path: path(p),
            from,
            to,
        };
        assert_eq!(
            config_diff(&config(), &child),
            vec![
                change("strategy.entry.spike.days", Some(json!(3)), None),
                change(
                    "strategy.entry.spike.guard",
                    None,
                    Some(json!({ "limit": 1.0 }))
                ),
                change(
                    "strategy.entry.spike.rise",
                    Some(json!(0.5)),
                    Some(json!(0.25))
                ),
                change(
                    "strategy.exit.steps",
                    Some(json!([1, 2])),
                    Some(json!([1, 3]))
                ),
            ]
        );
    }

    fn patch(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn a_patch_merges_objects_replaces_the_rest_and_removes_on_null() {
        let out = patched(
            &config(),
            &patch(json!({
                "strategy": {
                    "entry": { "spike": { "days": null, "guard": { "limit": 1.5, "off": null } } },
                    "exit": { "steps": [4] },
                },
            })),
        )
        .unwrap();
        assert_eq!(
            out["strategy"],
            json!({
                "name": "a",
                "entry": { "spike": { "rise": 0.5, "guard": { "limit": 1.5 } } },
                "exit": { "steps": [4] },
            })
        );
        assert_eq!(out["lab"], config()["lab"]);
    }

    #[test]
    fn a_patch_writes_no_metadata_and_no_per_bot_value() {
        for (refused, path) in [
            (json!({ "pbtb": { "title": "x" } }), "pbtb"),
            (json!({ "lab": null }), "lab"),
            (json!({ "live": { "user": "bot" } }), "live.user"),
            (json!({ "live": null }), "live.user"),
            (json!({ "live": { "account": 1 } }), "live.account.user"),
            (
                json!({ "live": { "real_money": { "leverage": 5 } } }),
                "live.real_money",
            ),
        ] {
            let err = patched(&config(), &patch(refused.clone())).unwrap_err();
            assert!(
                err.to_string().contains(&format!("writes {path},")),
                "{refused}: {err}"
            );
        }
        assert!(patched(&config(), &patch(json!({ "live": { "leverage": 5 } }))).is_ok());
    }

    #[test]
    fn a_diff_applied_to_its_parent_gives_the_child_and_keeps_what_it_leaves_out() {
        let parent = with(|c| {
            c["backtest"] =
                json!({ "start_date": "2024", "limit_order_fill_buffer_fraction": 0.1 });
            c["live"] = json!({ "user": "bot", "leverage": 3 });
        });
        let child = with(|c| {
            c["lab"] = json!({ "label": "child" });
            c["strategy"]["entry"]["spike"] = json!({ "rise": 0.30000000000000004, "guard": {} });
            c["strategy"]["exit"] = json!({});
            c["paper"] = json!({ "slippage": null });
        });
        let out = with_changes(&parent, &config_diff(&parent, &child));
        assert!(same(&out, &child));
        assert_eq!(out["lab"], parent["lab"]);
        assert_eq!(out["backtest"], json!({ "start_date": "2024" }));
        assert_eq!(out["live"], json!({ "user": "bot" }));

        let back = with_changes(&out, &config_diff(&out, &parent));
        assert_eq!(back, parent);
    }

    #[test]
    fn changes_overlap_on_the_same_path_or_on_one_inside_the_other() {
        let of = |path: &[&str]| Change {
            path: path.iter().map(|k| k.to_string()).collect(),
            from: None,
            to: Some(json!(1)),
        };
        let ours = [of(&["a", "b"])];
        assert!(overlap(&ours, &[of(&["a", "b"])]).is_some());
        assert!(overlap(&ours, &[of(&["a"])]).is_some());
        assert!(overlap(&ours, &[of(&["a", "b", "c"])]).is_some());
        assert!(overlap(&ours, &[of(&["a", "bc"]), of(&["b"])]).is_none());
    }
}
