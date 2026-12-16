//! Second layer of a replication: candidate groups that already passed the
//! leader-overlap gate are scored by a free-running `perf` scorer on windows
//! outside the leader's record, vetoed on liquidation or on a drawdown far
//! above their own record-period drawdown, and ranked by the lower quartile
//! of Calmar over the bear windows. No sampling happens here; the candidate
//! list is frozen when the rerank starts, and the holdout window is scored
//! once, like a study's test split.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::pool::{Job, Pool};
use crate::study::{MAX_TEST_TRIALS, ScorerSpec, Study, fnv_hash, now_secs, trials, write_line};

/// Candidate groups one rerank may hold.
pub const MAX_GROUPS: usize = 10;

const PROTOCOL_KEYS: [&str; 5] = ["trial_id", "params", "split", "fidelity", "seed"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TrialRef {
    /// Study directory holding the trial.
    pub study: PathBuf,
    pub trial: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct GroupSpec {
    pub id: String,
    /// One searched trial per stage study; their params are merged.
    pub trials: Vec<TrialRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Window {
    /// Split name the scorer maps to a time span.
    pub name: String,
    /// Fixed by the researcher before the run; ranking uses bear windows only.
    pub bear: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RerankConfig {
    pub name: String,
    pub scorer: ScorerSpec,
    /// Split inside the leader's record; its `max_dd` is the group's own
    /// drawdown that the veto compares against.
    pub record_split: String,
    pub windows: Vec<Window>,
    /// Scored only through `pbtb-opt rerank-holdout`, once.
    pub holdout: String,
    #[serde(default = "default_veto_ratio")]
    pub veto_dd_ratio: f64,
    pub groups: Vec<GroupSpec>,
    /// Top-level answer fields that must equal these values for a result to count.
    #[serde(default)]
    pub require: Map<String, Value>,
    /// Merged into every request, for example `{"stage": "perf"}`.
    #[serde(default)]
    pub request_extra: Map<String, Value>,
    #[serde(default)]
    pub ledger: Option<PathBuf>,
}

fn default_veto_ratio() -> f64 {
    1.5
}

/// The stored form: the config plus each group's merged params, resolved
/// once so that later changes to the source studies cannot move a group.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct Frozen {
    config: RerankConfig,
    params: BTreeMap<String, Map<String, Value>>,
}

impl RerankConfig {
    pub fn check(&self) -> Result<()> {
        if self.scorer.cmd.is_empty() || self.scorer.workers == 0 {
            bail!("scorer needs a command and at least one worker");
        }
        if self.groups.is_empty() || self.groups.len() > MAX_GROUPS {
            bail!("groups must be 1..={MAX_GROUPS}");
        }
        let mut ids: Vec<&str> = self.groups.iter().map(|g| g.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        if ids.len() != self.groups.len() {
            bail!("group ids must be unique");
        }
        for g in &self.groups {
            if g.trials.is_empty() {
                bail!("group {} needs at least one trial", g.id);
            }
            let mut studies: Vec<&Path> = g.trials.iter().map(|t| t.study.as_path()).collect();
            studies.sort_unstable();
            studies.dedup();
            if studies.len() != g.trials.len() {
                bail!(
                    "group {} lists a study twice; take one trial per stage study",
                    g.id
                );
            }
        }
        let mut names: Vec<&str> = self.windows.iter().map(|w| w.name.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        if names.len() != self.windows.len() {
            bail!("window names must be unique");
        }
        if !self.windows.iter().any(|w| w.bear) {
            bail!("at least one window must be marked bear");
        }
        for s in [&self.record_split, &self.holdout] {
            if names.contains(&s.as_str()) {
                bail!("{s} is both a window and the record split or holdout");
            }
        }
        if self.record_split == self.holdout {
            bail!("record_split and holdout must differ");
        }
        if !(self.veto_dd_ratio.is_finite() && self.veto_dd_ratio > 0.0) {
            bail!("veto_dd_ratio must be a positive number");
        }
        for k in self.request_extra.keys() {
            if PROTOCOL_KEYS.contains(&k.as_str()) {
                bail!("request_extra may not set {k}");
            }
        }
        Ok(())
    }
}

/// Merges the params of a group's trials. Each trial must be a searched
/// (non-test) trial with a successful result; a key set to two different
/// values is refused.
fn resolve(g: &GroupSpec) -> Result<Map<String, Value>> {
    let mut out = Map::new();
    for r in &g.trials {
        let s = Study::open(&r.study, None)
            .with_context(|| format!("group {}: study {}", g.id, r.study.display()))?;
        let all = trials(&s.records()?);
        let t = all
            .iter()
            .find(|t| t.trial_id == r.trial && t.split != crate::driver::SPLIT_TEST)
            .ok_or_else(|| {
                anyhow!(
                    "group {}: no searched trial {} in {}",
                    g.id,
                    r.trial,
                    r.study.display()
                )
            })?;
        if !matches!(t.result, Some((true, _, _))) {
            bail!("group {}: trial {} has no successful result", g.id, r.trial);
        }
        for (k, v) in &t.params {
            match out.get(k) {
                Some(old) if old != v => {
                    bail!(
                        "group {}: param {k} is {old} in one trial and {v} in another",
                        g.id
                    )
                }
                _ => {
                    out.insert(k.clone(), v.clone());
                }
            }
        }
    }
    Ok(out)
}

struct Rerank {
    dir: PathBuf,
    frozen: Frozen,
    log: File,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    trial_id: u64,
    group: String,
    split: String,
    ok: bool,
    #[serde(default)]
    response: Option<Value>,
    #[serde(default)]
    error: Option<String>,
}

impl Rerank {
    fn open(dir: &Path, config: Option<RerankConfig>) -> Result<Self> {
        let path = dir.join("rerank.json");
        let frozen = match (path.exists(), config) {
            (true, given) => {
                let f: Frozen =
                    serde_json::from_reader(File::open(&path)?).context("reading rerank.json")?;
                if let Some(g) = given
                    && fnv_hash(&g) != fnv_hash(&f.config)
                {
                    bail!(
                        "config differs from {}: a changed candidate list is a new rerank (new directory)",
                        path.display()
                    );
                }
                f
            }
            (false, Some(c)) => {
                c.check()?;
                let params = c
                    .groups
                    .iter()
                    .map(|g| Ok((g.id.clone(), resolve(g)?)))
                    .collect::<Result<_>>()?;
                let f = Frozen { config: c, params };
                fs::create_dir_all(dir)?;
                fs::write(&path, serde_json::to_string_pretty(&f)?)?;
                f
            }
            (false, None) => bail!("no rerank at {}", dir.display()),
        };
        let log_path = dir.join("rerank.jsonl");
        crate::study::repair_tail(&log_path)?;
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)?;
        Ok(Rerank {
            dir: dir.to_path_buf(),
            frozen,
            log,
        })
    }

    fn entries(&self) -> Result<Vec<Entry>> {
        let f = File::open(self.dir.join("rerank.jsonl"))?;
        let mut out = Vec::new();
        for (i, line) in BufReader::new(f).lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            out.push(
                serde_json::from_str(&line)
                    .with_context(|| format!("rerank.jsonl line {} is corrupt", i + 1))?,
            );
        }
        Ok(out)
    }

    fn ledger(&self, event: &str, extra: Map<String, Value>) -> Result<()> {
        let c = &self.frozen.config;
        let Some(path) = &c.ledger else {
            return Ok(());
        };
        let mut line = Map::new();
        line.insert("ts".into(), now_secs().into());
        line.insert("rerank".into(), c.name.clone().into());
        line.insert("dir".into(), self.dir.display().to_string().into());
        line.insert("config_hash".into(), fnv_hash(c).into());
        line.insert("event".into(), event.into());
        line.extend(extra);
        let mut f = OpenOptions::new().create(true).append(true).open(path)?;
        write_line(&mut f, &Value::Object(line).to_string())
    }

    fn request(&self, trial_id: u64, group: &str, split: &str) -> Value {
        let mut r = self.frozen.config.request_extra.clone();
        r.insert("trial_id".into(), trial_id.into());
        r.insert(
            "params".into(),
            Value::Object(self.frozen.params[group].clone()),
        );
        r.insert("split".into(), split.into());
        r.insert("fidelity".into(), Value::Null);
        r.insert("seed".into(), trial_id.into());
        Value::Object(r)
    }

    /// Scores `(group, split)` jobs and logs every answer and every failure.
    fn score(&mut self, jobs: &[(String, String)]) -> Result<usize> {
        if jobs.is_empty() {
            return Ok(0);
        }
        let c = self.frozen.config.clone();
        let first = self
            .entries()?
            .iter()
            .map(|e| e.trial_id + 1)
            .max()
            .unwrap_or(0);
        let pool = Pool::new(&c.scorer.cmd, c.scorer.workers.min(jobs.len()));
        let mut sent = BTreeMap::new();
        for (id, (g, s)) in (first..).zip(jobs) {
            pool.submit(Job {
                trial_id: id,
                request: self.request(id, g, s),
            })?;
            sent.insert(id, (g.clone(), s.clone()));
        }
        for _ in 0..jobs.len() {
            let done = pool.results.recv().context("scorer workers gone")?;
            if done.spawn_failed {
                bail!("scorer failed to start; nothing more is sent");
            }
            let (g, s) = sent[&done.trial_id].clone();
            let (ok, response, error) = match done.response {
                Ok(r) => match check_require(&c.require, &r).and_then(|()| perf(&r).map(|_| ())) {
                    Ok(()) => (true, Some(r), None),
                    Err(e) => (false, Some(r), Some(format!("{e:#}"))),
                },
                Err(e) => (false, None, Some(format!("{e:#}"))),
            };
            let e = Entry {
                trial_id: done.trial_id,
                group: g,
                split: s,
                ok,
                response,
                error,
            };
            write_line(&mut self.log, &serde_json::to_string(&e)?)?;
        }
        Ok(jobs.len())
    }
}

fn check_require(req: &Map<String, Value>, resp: &Value) -> Result<()> {
    for (k, want) in req {
        let got = resp.get(k).unwrap_or(&Value::Null);
        let same = match (got.as_f64(), want.as_f64()) {
            (Some(a), Some(b)) => a == b,
            _ => got == want,
        };
        if !same {
            bail!("required {k} = {want}, got {got}");
        }
    }
    Ok(())
}

/// The fields the ranking reads from a `perf` answer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Perf {
    pub ret: f64,
    pub max_dd: f64,
    /// `ret / max_dd`; `+inf` for a positive return with no drawdown.
    pub calmar: f64,
    pub liquidated: bool,
}

fn perf(resp: &Value) -> Result<Perf> {
    let p = &resp["objectives"]["perf"];
    let num = |k: &str| {
        p[k].as_f64()
            .filter(|x| x.is_finite())
            .ok_or_else(|| anyhow!("objectives.perf.{k} missing or not a number"))
    };
    let ret = num("ret")?;
    let max_dd = num("max_dd")?;
    if max_dd < 0.0 {
        bail!("objectives.perf.max_dd is negative");
    }
    let calmar = match p["calmar"].as_f64() {
        Some(x) if x.is_finite() => x,
        _ if max_dd == 0.0 => {
            if ret > 0.0 {
                f64::INFINITY
            } else {
                0.0
            }
        }
        _ => bail!("objectives.perf.calmar missing with max_dd > 0"),
    };
    let liquidated = resp["liquidated"]
        .as_bool()
        .ok_or_else(|| anyhow!("liquidated missing or not a bool"))?;
    Ok(Perf {
        ret,
        max_dd,
        calmar,
        liquidated,
    })
}

/// Lower quartile with linear interpolation between order statistics, except
/// toward an infinite upper neighbour, where the lower value is taken.
pub fn lower_quartile(xs: &[f64]) -> f64 {
    let mut v = xs.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    let h = 0.25 * (v.len() - 1) as f64;
    let (lo, frac) = (h.floor() as usize, h - h.floor());
    // Interpolating toward +inf would hide a losing window behind one with no
    // drawdown; the pessimistic statistic takes the lower value instead.
    if frac == 0.0 || v[lo] == v[lo + 1] || !v[lo + 1].is_finite() {
        v[lo]
    } else {
        v[lo] + frac * (v[lo + 1] - v[lo])
    }
}

/// Veto reasons for one group: a liquidation anywhere, or a window drawdown
/// above `ratio` times the record-period drawdown.
pub fn vetoes(record: &Perf, windows: &[(String, Perf)], ratio: f64) -> Vec<String> {
    let mut out = Vec::new();
    if record.liquidated {
        out.push("liquidated on the record split".into());
    }
    for (name, p) in windows {
        if p.liquidated {
            out.push(format!("liquidated on {name}"));
        }
        if p.max_dd > ratio * record.max_dd {
            out.push(format!(
                "{name}: max_dd {:.4} > {ratio} x record {:.4}",
                p.max_dd, record.max_dd
            ));
        }
    }
    out
}

fn num_or_inf(x: f64) -> Value {
    if x.is_finite() {
        json!(x)
    } else {
        json!("inf")
    }
}

/// Latest successful answer per `(group, split)`.
fn latest(entries: &[Entry]) -> BTreeMap<(String, String), Value> {
    let mut m = BTreeMap::new();
    for e in entries.iter().filter(|e| e.ok) {
        if let Some(r) = &e.response {
            m.insert((e.group.clone(), e.split.clone()), r.clone());
        }
    }
    m
}

fn ranking(rr: &Rerank) -> Result<Value> {
    let c = &rr.frozen.config;
    let got = latest(&rr.entries()?);
    let mut rows = Vec::new();
    for g in &c.groups {
        let get = |s: &str| {
            got.get(&(g.id.clone(), s.to_string()))
                .map(perf)
                .transpose()
        };
        let record = get(&c.record_split)?;
        let mut wins = Vec::new();
        let mut missing = Vec::new();
        for w in &c.windows {
            match get(&w.name)? {
                Some(p) => wins.push((w.name.clone(), p)),
                None => missing.push(w.name.clone()),
            }
        }
        if record.is_none() {
            missing.insert(0, c.record_split.clone());
        }
        let per_window: Map<String, Value> = wins
            .iter()
            .map(|(n, p)| {
                (
                    n.clone(),
                    json!({"ret": p.ret, "max_dd": p.max_dd, "calmar": num_or_inf(p.calmar), "liquidated": p.liquidated}),
                )
            })
            .collect();
        let mut row =
            json!({"group": g.id, "params": rr.frozen.params[&g.id], "windows": per_window});
        if !missing.is_empty() {
            row["status"] = "incomplete".into();
            row["missing"] = json!(missing);
            rows.push((f64::NEG_INFINITY, f64::NEG_INFINITY, 2, row));
            continue;
        }
        let record = record.expect("checked");
        row["record_max_dd"] = json!(record.max_dd);
        let v = vetoes(&record, &wins, c.veto_dd_ratio);
        let bear: Vec<f64> = c
            .windows
            .iter()
            .filter(|w| w.bear)
            .map(|w| {
                wins.iter()
                    .find(|(n, _)| *n == w.name)
                    .expect("complete")
                    .1
                    .calmar
            })
            .collect();
        let score = lower_quartile(&bear);
        let worst = bear.iter().copied().fold(f64::INFINITY, f64::min);
        row["bear_calmar_q25"] = num_or_inf(score);
        row["bear_calmar_min"] = num_or_inf(worst);
        if v.is_empty() {
            row["status"] = "ranked".into();
            rows.push((score, worst, 0, row));
        } else {
            row["status"] = "vetoed".into();
            row["vetoes"] = json!(v);
            rows.push((score, worst, 1, row));
        }
    }
    // The worst bear window breaks ties in the quartile.
    rows.sort_by(|a, b| {
        a.2.cmp(&b.2)
            .then(b.0.total_cmp(&a.0))
            .then(b.1.total_cmp(&a.1))
    });
    let mut out = Vec::new();
    let mut rank = 0;
    for (_, _, class, mut row) in rows {
        if class == 0 {
            rank += 1;
            row["rank"] = rank.into();
        }
        out.push(row);
    }
    let holdout: Vec<Value> = rr
        .entries()?
        .into_iter()
        .filter(|e| e.split == c.holdout)
        .map(|e| json!({"group": e.group, "ok": e.ok, "perf": e.response.as_ref().map(|r| r["objectives"]["perf"].clone()), "error": e.error}))
        .collect();
    Ok(
        json!({"rerank": c.name, "record_split": c.record_split, "holdout": c.holdout, "groups": out, "holdout_results": holdout}),
    )
}

fn write_ranking(rr: &Rerank) -> Result<Value> {
    let r = ranking(rr)?;
    fs::write(
        rr.dir.join("ranking.json"),
        serde_json::to_string_pretty(&r)?,
    )?;
    Ok(r)
}

/// Scores every group on the record split and the windows that have no
/// successful answer yet, then writes `ranking.json`.
pub fn run(dir: &Path, config: Option<RerankConfig>) -> Result<()> {
    let mut rr = Rerank::open(dir, config)?;
    let c = rr.frozen.config.clone();
    let done = latest(&rr.entries()?);
    let jobs: Vec<(String, String)> = c
        .groups
        .iter()
        .flat_map(|g| {
            std::iter::once(c.record_split.clone())
                .chain(c.windows.iter().map(|w| w.name.clone()))
                .map(move |s| (g.id.clone(), s))
        })
        .filter(|k| !done.contains_key(k))
        .collect();
    let n = rr.score(&jobs)?;
    let mut extra = Map::new();
    extra.insert("evals".into(), n.into());
    extra.insert("groups".into(), c.groups.len().into());
    rr.ledger("rerank", extra)?;
    println!("{}", serde_json::to_string_pretty(&write_ranking(&rr)?)?);
    Ok(())
}

/// Scores up to `MAX_TEST_TRIALS` ranked groups on the holdout window. The
/// lock and the ledger line are written before anything is sent, so a rerank
/// reaches its holdout once even if this run dies halfway.
pub fn holdout(dir: &Path, groups: &[String]) -> Result<()> {
    let mut rr = Rerank::open(dir, None)?;
    let mut ids = groups.to_vec();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() || ids.len() > MAX_TEST_TRIALS {
        bail!("pick 1..={MAX_TEST_TRIALS} groups for the holdout");
    }
    let lock = dir.join("holdout.lock");
    if lock.exists() {
        bail!("holdout already used for this rerank ({})", lock.display());
    }
    let r = ranking(&rr)?;
    for id in &ids {
        let row = r["groups"]
            .as_array()
            .and_then(|a| a.iter().find(|g| g["group"] == id.as_str()))
            .ok_or_else(|| anyhow!("no group {id}"))?;
        if row["status"] != "ranked" {
            bail!(
                "group {id} is {}, only ranked groups go to the holdout",
                row["status"]
            );
        }
    }
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)
        .with_context(|| format!("holdout already used: {}", lock.display()))?;
    f.write_all(
        json!({"ts": now_secs(), "groups": ids})
            .to_string()
            .as_bytes(),
    )?;
    drop(f);
    let mut extra = Map::new();
    extra.insert("evals_holdout".into(), ids.len().into());
    extra.insert("groups".into(), json!(ids));
    rr.ledger("rerank_holdout", extra)?;
    let h = rr.frozen.config.holdout.clone();
    let jobs: Vec<(String, String)> = ids.iter().map(|g| (g.clone(), h.clone())).collect();
    rr.score(&jobs)?;
    println!("{}", serde_json::to_string_pretty(&write_ranking(&rr)?)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(ret: f64, dd: f64, liq: bool) -> Perf {
        Perf {
            ret,
            max_dd: dd,
            calmar: ret / dd,
            liquidated: liq,
        }
    }

    #[test]
    fn lower_quartile_interpolates() {
        assert_eq!(lower_quartile(&[3.0]), 3.0);
        assert_eq!(lower_quartile(&[1.0, 2.0, 3.0, 4.0, 5.0]), 2.0);
        assert!((lower_quartile(&[4.0, 1.0]) - 1.75).abs() < 1e-12);
        assert_eq!(lower_quartile(&[f64::INFINITY, 2.0, 1.0]), 1.5);
        assert_eq!(lower_quartile(&[-1.0, f64::INFINITY]), -1.0);
        assert_eq!(lower_quartile(&[2.0, f64::INFINITY, f64::INFINITY]), 2.0);
        assert_eq!(
            lower_quartile(&[f64::INFINITY, f64::INFINITY]),
            f64::INFINITY
        );
    }

    #[test]
    fn veto_on_liquidation_and_drawdown_ratio() {
        let rec = p(0.2, 0.10, false);
        let ok = vec![("a".to_string(), p(0.1, 0.15, false))];
        assert!(vetoes(&rec, &ok, 1.5).is_empty());
        let deep = vec![("a".to_string(), p(0.1, 0.1501, false))];
        assert_eq!(vetoes(&rec, &deep, 1.5).len(), 1);
        let liq = vec![("a".to_string(), p(0.1, 0.05, true))];
        assert_eq!(vetoes(&rec, &liq, 1.5), vec!["liquidated on a".to_string()]);
        assert_eq!(vetoes(&p(0.2, 0.1, true), &[], 1.5).len(), 1);
    }

    #[test]
    fn perf_reads_null_calmar_only_without_drawdown() {
        let flat = json!({"objectives": {"perf": {"ret": 0.1, "max_dd": 0.0, "calmar": null}}, "liquidated": false});
        assert_eq!(perf(&flat).unwrap().calmar, f64::INFINITY);
        let bad = json!({"objectives": {"perf": {"ret": 0.1, "max_dd": 0.2, "calmar": null}}, "liquidated": false});
        assert!(perf(&bad).is_err());
        let no_liq = json!({"objectives": {"perf": {"ret": 0.1, "max_dd": 0.2, "calmar": 0.5}}});
        assert!(perf(&no_liq).is_err());
    }
}
