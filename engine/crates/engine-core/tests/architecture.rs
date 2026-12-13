//! Architecture rules from `engine/AGENTS.md`, checked on every `cargo test`.
//! A failure here means a change crossed a layer boundary: fix the change, or
//! change the rule in AGENTS.md first and then this table.

use std::fs;
use std::path::{Path, PathBuf};

/// Every crate in the workspace and the workspace crates it may depend on.
/// A crate missing from this table fails the test, so a new crate's place in
/// the layering is decided on purpose.
const LAYERS: &[(&str, &[&str])] = &[
    ("engine-core", &[]),
    ("engine-backtest", &["engine-core"]),
    ("engine-data", &["engine-core"]),
    (
        "engine-cli",
        &["engine-core", "engine-backtest", "engine-data"],
    ),
];

/// External crates `engine-core` may use: data types and errors only.
const CORE_EXTERNAL: &[&str] = &["serde", "serde_json", "thiserror"];

/// Text that means I/O, a clock or threads inside `engine-core`.
const CORE_FORBIDDEN: &[&str] = &[
    "std::fs",
    "std::net",
    "std::env",
    "std::process",
    "std::thread",
    "std::io",
    "SystemTime",
    "Instant",
    "tokio",
    "reqwest",
    "ureq",
];

fn crates_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// `[dependencies]` names of a crate's manifest (dev-dependencies excluded).
fn dependencies(manifest: &Path) -> Vec<String> {
    let text = fs::read_to_string(manifest).unwrap();
    let mut out = Vec::new();
    let mut in_deps = false;
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_deps = l == "[dependencies]";
            continue;
        }
        if in_deps && !l.is_empty() && !l.starts_with('#') {
            let name = l.split(['=', '.', ' ']).next().unwrap().trim();
            out.push(name.to_string());
        }
    }
    out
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
    let mut seen = Vec::new();
    for e in fs::read_dir(crates_dir()).unwrap() {
        let dir = e.unwrap().path();
        let manifest = dir.join("Cargo.toml");
        if !manifest.exists() {
            continue;
        }
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        let allowed = LAYERS
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, a)| *a)
            .unwrap_or_else(|| {
                panic!(
                    "crate {name} is not in the LAYERS table of engine-core/tests/architecture.rs"
                )
            });
        for dep in dependencies(&manifest) {
            if dep.starts_with("engine-") {
                assert!(
                    allowed.contains(&dep.as_str()),
                    "{name} may not depend on {dep}"
                );
            }
        }
        seen.push(name);
    }
    assert!(seen.iter().any(|n| n == "engine-core"));
}

#[test]
fn core_has_no_io_dependencies() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    for dep in dependencies(&manifest) {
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
        let text = fs::read_to_string(&f).unwrap();
        let rel = f
            .strip_prefix(&src)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        for bad in CORE_FORBIDDEN {
            assert!(
                !text.contains(bad),
                "{rel} uses {bad}: engine-core does no I/O"
            );
        }
        if rel.starts_with("domain/") {
            for up in ["crate::usecase", "crate::ports"] {
                assert!(!text.contains(up), "{rel}: domain may not use {up}");
            }
        }
        if rel.starts_with("usecase/") {
            assert!(
                !text.contains("crate::ports"),
                "{rel}: usecase may not use crate::ports"
            );
        }
    }
}
