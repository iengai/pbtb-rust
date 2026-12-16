//! End-to-end runs of `pbtb-opt rerank` against the mock scorer's `perf` stage.
//! The mock returns `ret = a` and `max_dd = b * len(split) / 3`, and reports a
//! liquidation when `a > 0.9`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_pbtb-opt");

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("pbtb-opt-rr-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn ok(out: &Output) {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A small finished study whose searched trials the reranks pick from.
fn study(d: &Path) -> (PathBuf, Vec<Value>) {
    let c = json!({
        "name": "src",
        "scorer": {"cmd": [BIN, "mock-scorer"], "workers": 2},
        "space": [
            {"type": "float", "name": "a", "lo": 0, "hi": 1},
            {"type": "float", "name": "b", "lo": 0.05, "hi": 0.5},
        ],
        "objectives": [{"key": "sphere", "direction": "min"}],
        "sampler": {"kind": "sobol", "seed": 3},
        "budget": {"max_evals": 12},
        "val_top_k": 0,
    });
    let cfg = d.join("study.json");
    fs::write(&cfg, c.to_string()).unwrap();
    let s = d.join("study");
    ok(&Command::new(BIN)
        .args(["run", "--study"])
        .arg(&s)
        .arg("--config")
        .arg(&cfg)
        .output()
        .unwrap());
    let recs: Vec<Value> = fs::read_to_string(s.join("trials.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .filter(|r: &Value| r["record"] == "dispatch")
        .collect();
    (s, recs)
}

fn config(d: &Path, s: &Path, trials: &[&Value], windows: Value) -> PathBuf {
    let groups: Vec<Value> = trials
        .iter()
        .map(|t| json!({"id": format!("g{}", t["trial_id"]), "trials": [{"study": s, "trial": t["trial_id"]}]}))
        .collect();
    let c = json!({
        "name": "rr",
        "scorer": {"cmd": [BIN, "mock-scorer"], "workers": 2},
        "record_split": "val",
        "windows": windows,
        "holdout": "hold",
        "groups": groups,
        "require": {"minutes": true, "missing_minutes": 0},
        "request_extra": {"stage": "perf"},
        "ledger": d.join("ledger.jsonl"),
    });
    let p = d.join(format!("rr{}.json", trials.len()));
    fs::write(&p, c.to_string()).unwrap();
    p
}

fn rerank(dir: &Path, cfg: Option<&Path>) -> Output {
    let mut c = Command::new(BIN);
    c.arg("rerank").arg("--dir").arg(dir);
    if let Some(p) = cfg {
        c.arg("--config").arg(p);
    }
    c.output().unwrap()
}

fn log_len(dir: &Path) -> usize {
    fs::read_to_string(dir.join("rerank.jsonl"))
        .unwrap()
        .lines()
        .count()
}

#[test]
fn ranks_by_bear_calmar_quartile_resumes_and_locks_holdout() {
    let d = tmp("main");
    let (s, recs) = study(&d);
    let picks: Vec<&Value> = recs.iter().take(6).collect();
    let windows = json!([{"name": "b1", "bear": true}, {"name": "b22", "bear": true}, {"name": "n1", "bear": false}]);
    let cfg = config(&d, &s, &picks, windows);
    let dir = d.join("rr");
    let out = rerank(&dir, Some(&cfg));
    ok(&out);
    assert_eq!(log_len(&dir), 6 * 4);
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    let groups = r["groups"].as_array().unwrap();
    let mut last = f64::INFINITY;
    for (g, t) in groups.iter().zip(1..) {
        let id: u64 = g["group"].as_str().unwrap()[1..].parse().unwrap();
        let p = &recs.iter().find(|t| t["trial_id"] == id).unwrap()["params"];
        let (a, b) = (p["a"].as_f64().unwrap(), p["b"].as_f64().unwrap());
        if a > 0.9 {
            assert_eq!(g["status"], "vetoed");
            continue;
        }
        assert_eq!(g["status"], "ranked");
        assert_eq!(g["rank"], t);
        // Bear calmars a/(b*2/3) and a/b; the lower quartile of two values.
        let (lo, hi) = (a / b, a / (b * 2.0 / 3.0));
        let q = lo + 0.25 * (hi - lo);
        let got = g["bear_calmar_q25"].as_f64().unwrap();
        assert!((got - q).abs() < 1e-9, "{got} vs {q}");
        assert!(got <= last);
        last = got;
    }

    // A rerun with nothing missing sends nothing; a changed config is refused.
    ok(&rerank(&dir, None));
    assert_eq!(log_len(&dir), 24);
    let other = config(&d, &s, &picks[..2], json!([{"name": "b1", "bear": true}]));
    assert!(!rerank(&dir, Some(&other)).status.success());

    let best = groups.iter().find(|g| g["rank"] == 1).unwrap()["group"]
        .as_str()
        .unwrap()
        .to_string();
    let hold = |g: &str| {
        Command::new(BIN)
            .args(["rerank-holdout", "--dir"])
            .arg(&dir)
            .args(["--group", g])
            .output()
            .unwrap()
    };
    let out = hold(&best);
    ok(&out);
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["holdout_results"].as_array().unwrap().len(), 1);
    assert!(!hold(&best).status.success(), "holdout is once per rerank");
    let ledger: Vec<Value> = fs::read_to_string(d.join("ledger.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let events: Vec<&str> = ledger
        .iter()
        .map(|l| l["event"].as_str().unwrap())
        .collect();
    assert_eq!(events, ["rerank", "rerank", "rerank_holdout"]);
    assert_eq!(ledger[0]["evals"], 24);
    assert_eq!(ledger[1]["evals"], 0);
}

#[test]
fn drawdown_far_above_record_vetoes_and_vetoed_groups_skip_holdout() {
    let d = tmp("veto");
    let (s, recs) = study(&d);
    // "toolong" scales the drawdown by 7/3 > 1.5 against the record split "val".
    let windows = json!([{"name": "toolong", "bear": true}]);
    let cfg = config(&d, &s, &[&recs[0]], windows);
    let dir = d.join("rr");
    let out = rerank(&dir, Some(&cfg));
    ok(&out);
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["groups"][0]["status"], "vetoed");
    let g = r["groups"][0]["group"].as_str().unwrap();
    let out = Command::new(BIN)
        .args(["rerank-holdout", "--dir"])
        .arg(&dir)
        .args(["--group", g])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(!dir.join("holdout.lock").exists());
}

#[test]
fn conflicting_params_and_missing_bear_window_are_refused() {
    let d = tmp("conflict");
    let (s, recs) = study(&d);
    let c = json!({
        "name": "rr",
        "scorer": {"cmd": [BIN, "mock-scorer"], "workers": 1},
        "record_split": "val",
        "windows": [{"name": "b1", "bear": true}],
        "holdout": "hold",
        "groups": [{"id": "g", "trials": [
            {"study": s, "trial": recs[0]["trial_id"]},
            {"study": s, "trial": recs[1]["trial_id"]},
        ]}],
        "request_extra": {"stage": "perf"},
    });
    let p = d.join("bad.json");
    fs::write(&p, c.to_string()).unwrap();
    let out = rerank(&d.join("rr"), Some(&p));
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("study twice"));
    assert!(!d.join("rr").exists());

    // The same params from two copies of the study conflict on merge.
    let copy = d.join("study_copy");
    fs::create_dir_all(&copy).unwrap();
    for f in ["study.json", "trials.jsonl"] {
        fs::copy(s.join(f), copy.join(f)).unwrap();
    }
    let mut c1 = c.clone();
    c1["groups"][0]["trials"][1]["study"] = json!(copy);
    fs::write(&p, c1.to_string()).unwrap();
    let out = rerank(&d.join("rr1"), Some(&p));
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("param"));

    let mut c2 = c.clone();
    c2["windows"] = json!([{"name": "b1", "bear": false}]);
    c2["groups"] = json!([{"id": "g", "trials": [{"study": s, "trial": recs[0]["trial_id"]}]}]);
    fs::write(&p, c2.to_string()).unwrap();
    assert!(
        !rerank(&d.join("rr2"), Some(&p)).status.success(),
        "needs a bear window"
    );
}
