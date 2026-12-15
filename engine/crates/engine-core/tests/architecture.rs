//! Architecture rules from `engine/AGENTS.md`, checked on every `cargo test`.
//! A failure here means a change crossed a layer boundary: fix the change, or
//! change the rule in AGENTS.md first and then this table.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

/// Every crate in the workspace and the workspace crates it may depend on.
/// A crate missing from this table fails the test, so a new crate's place in
/// the layering is decided on purpose.
const LAYERS: &[(&str, &[&str])] = &[
    ("engine-core", &[]),
    ("engine-backtest", &["engine-core"]),
    ("engine-data", &["engine-core"]),
    ("engine-live", &["engine-core"]),
    ("engine-opt", &[]),
    ("engine-lab", &["engine-data"]),
    ("engine-recorder", &[]),
    (
        "engine-cli",
        &["engine-core", "engine-backtest", "engine-data"],
    ),
    (
        "engine-bc",
        &["engine-core", "engine-backtest", "engine-data"],
    ),
];

/// External crates `engine-core` may use: data types and errors only.
const CORE_EXTERNAL: &[&str] = &["serde", "serde_json", "thiserror"];

/// `std` modules that mean I/O, a clock or threads inside `engine-core`.
const CORE_FORBIDDEN_STD: &[&str] = &["fs", "net", "env", "process", "thread", "io", "time"];

/// Other names that mean the same, outside `std` paths.
const CORE_FORBIDDEN: &[&str] = &["SystemTime", "Instant::", "tokio", "reqwest", "ureq"];

fn crates_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// Normal (non-dev, non-build) dependencies of every workspace package, by
/// real package name, from `cargo metadata`: renamed, target-specific and
/// table-form dependencies are all seen.
fn workspace_dependencies() -> Vec<(String, Vec<String>)> {
    let out = Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
        ])
        .current_dir(crates_dir())
        .output()
        .expect("run cargo metadata");
    assert!(
        out.status.success(),
        "cargo metadata: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    v["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            let deps = p["dependencies"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|d| d["kind"].is_null())
                .map(|d| d["name"].as_str().unwrap().to_string())
                .collect();
            (p["name"].as_str().unwrap().to_string(), deps)
        })
        .collect()
}

/// Source with `//` comments removed, so doc text can name anything.
fn code_only(text: &str) -> String {
    text.lines()
        .map(|l| l.split("//").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `std` modules named in `std::x` paths, including `std::{x, y::z}` groups.
fn std_modules(code: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (i, _) in code.match_indices("std::") {
        let rest = &code[i + 5..];
        let group = if let Some(g) = rest.strip_prefix('{') {
            &g[..g.find('}').unwrap_or(g.len())]
        } else {
            &rest[..rest
                .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                .unwrap_or(rest.len())]
        };
        for item in group.split(',') {
            let m = item
                .trim()
                .split(|c: char| c.is_whitespace() || c == ':')
                .next()
                .unwrap_or("");
            if !m.is_empty() {
                out.push(m.to_string());
            }
        }
    }
    out
}

/// Whether code names module `m` of the crate through `crate::` or `super::`
/// paths, including grouped imports.
fn names_module(code: &str, m: &str) -> bool {
    let compact: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    [
        "crate::",
        "super::",
        "crate::{",
        "super::{",
        "super::super::",
    ]
    .iter()
    .any(|p| compact.contains(&format!("{p}{m}")))
        || compact
            .split(['{', ','])
            .any(|seg| seg == m || seg.starts_with(&format!("{m}::")))
            && (compact.contains("crate::{") || compact.contains("super::{"))
}

fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(rust_files(&p));
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
    out
}

#[test]
fn workspace_crates_depend_only_inward() {
    let pkgs = workspace_dependencies();
    assert!(pkgs.iter().any(|(n, _)| n == "engine-core"));
    for (name, deps) in &pkgs {
        let allowed = LAYERS
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, a)| *a)
            .unwrap_or_else(|| {
                panic!(
                    "crate {name} is not in the LAYERS table of engine-core/tests/architecture.rs"
                )
            });
        for dep in deps {
            if pkgs.iter().any(|(n, _)| n == dep) {
                assert!(
                    allowed.contains(&dep.as_str()),
                    "{name} may not depend on {dep}"
                );
            }
        }
    }
}

#[test]
fn core_has_no_io_dependencies() {
    let pkgs = workspace_dependencies();
    let (_, deps) = pkgs.iter().find(|(n, _)| n == "engine-core").unwrap();
    for dep in deps {
        assert!(
            CORE_EXTERNAL.contains(&dep.as_str()),
            "engine-core may not depend on {dep}"
        );
    }
}

#[test]
fn core_source_does_no_io_and_respects_module_layers() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for f in rust_files(&src) {
        let code = code_only(&fs::read_to_string(&f).unwrap());
        let rel = f
            .strip_prefix(&src)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        for m in std_modules(&code) {
            assert!(
                !CORE_FORBIDDEN_STD.contains(&m.as_str()),
                "{rel} uses std::{m}: engine-core does no I/O"
            );
        }
        for bad in CORE_FORBIDDEN {
            assert!(
                !code.contains(bad),
                "{rel} uses {bad}: engine-core does no I/O"
            );
        }
        let forbidden: &[&str] = if rel.starts_with("domain/") {
            &["usecase", "ports"]
        } else if rel.starts_with("usecase/") || rel == "ports.rs" {
            &[if rel == "ports.rs" {
                "usecase"
            } else {
                "ports"
            }]
        } else {
            &[]
        };
        for m in forbidden {
            assert!(!names_module(&code, m), "{rel} may not use the {m} layer");
        }
    }
}

#[test]
fn the_checks_catch_what_they_claim() {
    assert_eq!(
        std_modules("use std::{fs, io::Read, collections::BTreeMap};"),
        ["fs", "io", "collections"]
    );
    assert_eq!(
        std_modules("let t = std::time::SystemTime::now();"),
        ["time"]
    );
    assert!(names_module("use crate::{usecase::decide};", "usecase"));
    assert!(names_module("use super::super::ports::Fill;", "ports"));
    assert!(!names_module("use crate::domain::market::Ms;", "ports"));
    assert!(
        code_only("/// see crate::ports and Instant fills\nfn x() {}")
            .find("Instant")
            .is_none()
    );
}
