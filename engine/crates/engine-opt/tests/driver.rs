//! End-to-end runs of `pbtb-opt` against its own mock scorer.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_pbtb-opt");

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("pbtb-opt-it-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn config(dir: &Path, sampler: Value, max_evals: usize) -> PathBuf {
    let c = json!({
        "name": "it",
        "scorer": {"cmd": [BIN, "mock-scorer"], "workers": 3},
        "space": [
            {"type": "float", "name": "a", "lo": 0, "hi": 1},
            {"type": "float", "name": "b", "lo": 0, "hi": 1},
            {"type": "int", "name": "n", "lo": 1, "hi": 5},
        ],
        "objectives": [{"key": "sphere", "direction": "min", "minus_baseline": true}],
        "sampler": sampler,
        "budget": {"max_evals": max_evals},
        "val_top_k": 2,
        "request_extra": {"stage": "entry"},
        "ledger": dir.join("ledger.jsonl"),
    });
    let p = dir.join("config.json");
    fs::write(&p, c.to_string()).unwrap();
    p
}

fn run(study: &Path, cfg: Option<&Path>) -> std::process::Output {
    let mut c = Command::new(BIN);
    c.arg("run").arg("--study").arg(study);
    if let Some(p) = cfg {
        c.arg("--config").arg(p);
    }
    c.output().unwrap()
}

fn lines(p: &Path) -> Vec<Value> {
    fs::read_to_string(p)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn results(study: &Path, split: &str) -> usize {
    let recs = lines(&study.join("trials.jsonl"));
    let ids: Vec<u64> = recs
        .iter()
        .filter(|r| r["record"] == "dispatch" && r["split"] == split)
        .map(|r| r["trial_id"].as_u64().unwrap())
        .collect();
    recs.iter()
        .filter(|r| r["record"] == "result" && ids.contains(&r["trial_id"].as_u64().unwrap()))
        .count()
}

#[test]
fn search_val_ledger_and_single_test() {
    let d = tmp("main");
    let cfg = config(&d, json!({"kind": "cmaes", "seed": 1}), 40);
    let study = d.join("study");
    let out = run(&study, Some(&cfg));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(results(&study, "fit"), 40);
    assert_eq!(results(&study, "val"), 2);

    // A second run of a finished study spends nothing.
    let out = run(&study, None);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(results(&study, "fit"), 40);
    assert_eq!(results(&study, "val"), 2);

    let ledger = lines(&d.join("ledger.jsonl"));
    assert_eq!(ledger.len(), 2);
    assert_eq!(ledger[0]["evals_fit"], 40);

    let summary: Value = serde_json::from_slice(&run(&study, None).stdout).unwrap();
    let best = summary["top"][0]["trial_id"].as_u64().unwrap();
    let test = |id: u64| {
        Command::new(BIN)
            .args(["test", "--study"])
            .arg(&study)
            .args(["--trial", &id.to_string()])
            .output()
            .unwrap()
    };
    let out = test(best);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(results(&study, "test"), 1);
    // The test split opens once per study.
    assert!(!test(best).status.success());

    // Requests carry the split and the extra fields.
    let recs = lines(&study.join("trials.jsonl"));
    let test_res = recs.iter().rev().find(|r| r["record"] == "result").unwrap();
    assert_eq!(test_res["response"]["objectives"]["split_seen"], "test");
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn resumes_after_crash_without_diverging() {
    let d = tmp("resume");
    let cfg = config(&d, json!({"kind": "nsga2", "seed": 2, "popsize": 8}), 30);
    let study = d.join("study");
    assert!(run(&study, Some(&cfg)).status.success());
    // Drop the val phase and the last fit result, as if the run died.
    let log = study.join("trials.jsonl");
    let mut recs = lines(&log);
    recs.retain(|r| r["split"] != "val");
    let val_ids: Vec<u64> = lines(&log)
        .iter()
        .filter(|r| r["split"] == "val")
        .map(|r| r["trial_id"].as_u64().unwrap())
        .collect();
    recs.retain(|r| {
        !(r["record"] == "result" && val_ids.contains(&r["trial_id"].as_u64().unwrap()))
    });
    let last = recs.iter().rposition(|r| r["record"] == "result").unwrap();
    recs.remove(last);
    fs::write(
        &log,
        recs.iter().map(|r| format!("{r}\n")).collect::<String>(),
    )
    .unwrap();
    assert_eq!(results(&study, "fit"), 29);

    let out = run(&study, Some(&cfg));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(results(&study, "fit"), 30);
    assert_eq!(results(&study, "val"), 2);

    // Changing the config of an existing study is refused.
    let wider = config(&d, json!({"kind": "nsga2", "seed": 2, "popsize": 8}), 60);
    assert!(!run(&study, Some(&wider)).status.success());
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn broken_scorer_spends_no_budget() {
    let d = tmp("broken");
    let cfg = config(&d, json!({"kind": "sobol"}), 10);
    let mut c: Value = serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
    c["scorer"]["cmd"] = json!(["/nonexistent/scorer"]);
    fs::write(&cfg, c.to_string()).unwrap();
    let study = d.join("study");
    assert!(!run(&study, Some(&cfg)).status.success());
    assert_eq!(results(&study, "fit"), 0);
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn torn_last_line_is_cut_on_resume() {
    let d = tmp("torn");
    let cfg = config(&d, json!({"kind": "cmaes", "seed": 4}), 20);
    let study = d.join("study");
    assert!(run(&study, Some(&cfg)).status.success());
    let log = study.join("trials.jsonl");
    let mut s = fs::read_to_string(&log).unwrap();
    s.push_str("{\"record\":\"dispa");
    fs::write(&log, s).unwrap();
    let out = run(&study, Some(&cfg));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(results(&study, "fit"), 20);
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn trial_that_kills_the_scorer_fails_only_itself() {
    let d = tmp("crash");
    let cfg = config(&d, json!({"kind": "sobol", "seed": 1}), 24);
    let mut c: Value = serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
    c["scorer"]["cmd"] = json!([BIN, "mock-scorer", "--die-above", "0.5"]);
    fs::write(&cfg, c.to_string()).unwrap();
    let study = d.join("study");
    let out = run(&study, Some(&cfg));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(results(&study, "fit"), 24);
    let failed = lines(&study.join("trials.jsonl"))
        .iter()
        .filter(|r| r["record"] == "result" && r["ok"] == false)
        .count();
    assert!(failed > 0 && failed < 24, "failed {failed}");
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn scorer_that_dies_at_once_records_nothing_across_reruns() {
    let d = tmp("dies");
    let cfg = config(&d, json!({"kind": "sobol"}), 10);
    let mut c: Value = serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
    c["scorer"]["cmd"] = json!(["false"]);
    fs::write(&cfg, c.to_string()).unwrap();
    let study = d.join("study");
    for _ in 0..3 {
        assert!(!run(&study, Some(&cfg)).status.success());
    }
    assert_eq!(results(&study, "fit"), 0);
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn single_worker_with_crashing_prefix_finishes() {
    for seed in 0..8 {
        let d = tmp(&format!("prefix{seed}"));
        let cfg = config(&d, json!({"kind": "sobol", "seed": seed}), 12);
        let mut c: Value = serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
        // The probe's centre point (a = 0.5) survives; a > 0.6 crashes.
        c["scorer"] = json!({"cmd": [BIN, "mock-scorer", "--die-above", "0.6"], "workers": 1});
        fs::write(&cfg, c.to_string()).unwrap();
        let study = d.join("study");
        let out = run(&study, Some(&cfg));
        assert!(
            out.status.success(),
            "seed {seed}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(results(&study, "fit"), 12);
        fs::remove_dir_all(&d).unwrap();
    }
}
