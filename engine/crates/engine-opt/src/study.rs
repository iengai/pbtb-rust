//! A study: its frozen config, its append-only trial log and its line in the
//! trial ledger. The config is fixed when the study starts; any change to it
//! (a wider space, another objective, a bigger budget) is a new study, so
//! every evaluation the search ever made stays counted against one config.

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::sampler::SamplerSpec;
use crate::space::Space;

/// Hard cap on evaluations per study, whatever the config asks for.
pub const MAX_EVALS_CAP: usize = 2000;
/// Plateau candidates one study may re-score on val.
pub const MAX_VAL_TOP_K: usize = 20;
/// Trials one study may send to the test split, once.
pub const MAX_TEST_TRIALS: usize = 3;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ScorerSpec {
    /// Command and arguments of the resident scorer (JSONL on stdin/stdout).
    pub cmd: Vec<String>,
    pub workers: usize,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Max,
    Min,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Objective {
    /// Dotted path inside the response's `objectives`.
    pub key: String,
    pub direction: Direction,
    /// Score the lift over the same key in the response's `baseline`.
    #[serde(default)]
    pub minus_baseline: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Budget {
    pub max_evals: usize,
    #[serde(default)]
    pub max_wall_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct StudyConfig {
    pub name: String,
    pub scorer: ScorerSpec,
    pub space: Space,
    pub objectives: Vec<Objective>,
    pub sampler: SamplerSpec,
    pub budget: Budget,
    /// Fit-split candidates re-scored on `val` after the search, picked by
    /// plateau-smoothed fit loss. 0 skips the val phase.
    #[serde(default = "default_val_top_k")]
    pub val_top_k: usize,
    #[serde(default)]
    pub fidelity: Option<Value>,
    /// Responses with fewer events count as failures.
    #[serde(default)]
    pub min_events: u64,
    /// Top-level answer fields that must equal these values for a result to
    /// count (for example `{"missing_minutes": 0}`); otherwise it fails.
    #[serde(default)]
    pub require: Map<String, Value>,
    /// Merged into every request (for example a scorer's `stage`).
    #[serde(default)]
    pub request_extra: Map<String, Value>,
    /// Append-only JSONL ledger shared by all studies of a research program.
    #[serde(default)]
    pub ledger: Option<PathBuf>,
}

fn default_val_top_k() -> usize {
    5
}

impl StudyConfig {
    pub fn check(&self) -> Result<()> {
        self.space.check()?;
        if self.scorer.cmd.is_empty() || self.scorer.workers == 0 {
            bail!("scorer needs a command and at least one worker");
        }
        if self.objectives.is_empty() {
            bail!("no objectives");
        }
        if self.budget.max_evals == 0 || self.budget.max_evals > MAX_EVALS_CAP {
            bail!("budget.max_evals must be 1..={MAX_EVALS_CAP}");
        }
        if self.val_top_k > MAX_VAL_TOP_K {
            bail!("val_top_k must be 0..={MAX_VAL_TOP_K}");
        }
        self.sampler
            .build(self.space.dim(), self.objectives.len())
            .context("sampler")?;
        for k in self.request_extra.keys() {
            if ["trial_id", "params", "split", "fidelity", "seed"].contains(&k.as_str()) {
                bail!("request_extra may not set {k}");
            }
        }
        Ok(())
    }

    pub fn hash(&self) -> String {
        fnv_hash(self)
    }

    /// Orients a scorer response into the loss vector samplers minimise.
    pub fn loss(&self, resp: &Value) -> Result<Vec<f64>> {
        for (k, want) in &self.require {
            let got = resp.get(k).unwrap_or(&Value::Null);
            let same = match (got.as_f64(), want.as_f64()) {
                (Some(a), Some(b)) => a == b,
                _ => got == want,
            };
            if !same {
                bail!("required {k} = {want}, got {got}");
            }
        }
        if let Some(n) = resp.get("n_events").and_then(Value::as_u64)
            && n < self.min_events
        {
            bail!("too few events: {n} < {}", self.min_events);
        }
        self.objectives
            .iter()
            .map(|o| {
                let mut v = lookup(resp.get("objectives"), &o.key)
                    .with_context(|| format!("objective {} missing or not a number", o.key))?;
                if o.minus_baseline {
                    v -= lookup(resp.get("baseline"), &o.key)
                        .with_context(|| format!("baseline {} missing or not a number", o.key))?;
                }
                Ok(match o.direction {
                    Direction::Max => -v,
                    Direction::Min => v,
                })
            })
            .collect()
    }
}

/// FNV-1a over the canonical JSON (serde_json maps are key-sorted).
pub fn fnv_hash<T: Serialize>(x: &T) -> String {
    let s = serde_json::to_string(&serde_json::to_value(x).expect("config serialises"))
        .expect("value serialises");
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

fn lookup(root: Option<&Value>, key: &str) -> Option<f64> {
    let mut v = root?;
    for part in key.split('.') {
        v = v.get(part)?;
    }
    v.as_f64().filter(|x| x.is_finite())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "record", rename_all = "lowercase")]
pub enum Record {
    Dispatch {
        trial_id: u64,
        split: String,
        /// Sampler token for search trials; val and test re-scores have none.
        #[serde(default)]
        token: Option<u64>,
        u: Vec<f64>,
        params: Map<String, Value>,
    },
    Result {
        trial_id: u64,
        ok: bool,
        loss: Vec<f64>,
        #[serde(default)]
        response: Option<Value>,
        #[serde(default)]
        error: Option<String>,
    },
}

pub struct Study {
    pub dir: PathBuf,
    pub config: StudyConfig,
    log: File,
}

impl Study {
    /// Opens `dir`, creating it from `config` the first time. A study that
    /// exists must be resumed with an identical config.
    pub fn open(dir: &Path, config: Option<StudyConfig>) -> Result<Self> {
        let cfg_path = dir.join("study.json");
        let config = match (cfg_path.exists(), config) {
            (true, given) => {
                let stored: StudyConfig = serde_json::from_reader(File::open(&cfg_path)?)
                    .context("reading study.json")?;
                if let Some(g) = given
                    && g.hash() != stored.hash()
                {
                    bail!(
                        "config differs from {}: a changed config is a new study (new directory)",
                        cfg_path.display()
                    );
                }
                stored
            }
            (false, Some(c)) => {
                c.check()?;
                fs::create_dir_all(dir)?;
                fs::write(&cfg_path, serde_json::to_string_pretty(&c)?)?;
                c
            }
            (false, None) => bail!("no study at {}", dir.display()),
        };
        let log_path = dir.join("trials.jsonl");
        repair_tail(&log_path)?;
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)?;
        Ok(Study {
            dir: dir.to_path_buf(),
            config,
            log,
        })
    }

    pub fn records(&self) -> Result<Vec<Record>> {
        let f = File::open(self.dir.join("trials.jsonl"))?;
        let mut out = Vec::new();
        for (i, line) in BufReader::new(f).lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str(&line) {
                Ok(r) => out.push(r),
                Err(e) => bail!("trials.jsonl line {} is corrupt: {e}", i + 1),
            }
        }
        Ok(out)
    }

    pub fn append(&mut self, r: &Record) -> Result<()> {
        write_line(&mut self.log, &serde_json::to_string(r)?)
    }

    pub fn ledger(&self, event: &str, counts: &Map<String, Value>) -> Result<()> {
        let Some(path) = &self.config.ledger else {
            return Ok(());
        };
        let mut line = Map::new();
        line.insert("ts".into(), now_secs().into());
        line.insert("study".into(), self.config.name.clone().into());
        line.insert("dir".into(), self.dir.display().to_string().into());
        line.insert("config_hash".into(), self.config.hash().into());
        line.insert("event".into(), event.into());
        line.extend(counts.clone());
        let mut f = OpenOptions::new().create(true).append(true).open(path)?;
        write_line(&mut f, &Value::Object(line).to_string())
    }
}

/// One `write` per record, so concurrent appenders never interleave inside
/// a line and a crash leaves at most one torn line at the end.
pub(crate) fn write_line(f: &mut File, line: &str) -> Result<()> {
    let mut s = String::with_capacity(line.len() + 1);
    s.push_str(line);
    s.push('\n');
    f.write_all(s.as_bytes())?;
    f.flush()?;
    Ok(())
}

/// Cuts a log back to its last complete line. A crash mid-append leaves an
/// unterminated tail; appending after it would glue the next record onto it.
pub(crate) fn repair_tail(path: &Path) -> Result<()> {
    let Ok(bytes) = fs::read(path) else {
        return Ok(());
    };
    if bytes.is_empty() || bytes.ends_with(b"\n") {
        return Ok(());
    }
    let keep = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    eprintln!(
        "{}: dropped a torn last line ({} bytes)",
        path.display(),
        bytes.len() - keep
    );
    OpenOptions::new()
        .write(true)
        .open(path)?
        .set_len(keep as u64)?;
    Ok(())
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Every trial of the log with its dispatch and, when present, its result.
#[derive(Debug, Clone)]
pub struct Trial {
    pub trial_id: u64,
    pub split: String,
    pub token: Option<u64>,
    pub u: Vec<f64>,
    pub params: Map<String, Value>,
    pub result: Option<(bool, Vec<f64>, Option<Value>)>,
}

pub fn trials(records: &[Record]) -> Vec<Trial> {
    let mut out: Vec<Trial> = Vec::new();
    for r in records {
        match r {
            Record::Dispatch {
                trial_id,
                split,
                token,
                u,
                params,
            } => {
                if !out.iter().any(|t| t.trial_id == *trial_id) {
                    out.push(Trial {
                        trial_id: *trial_id,
                        split: split.clone(),
                        token: *token,
                        u: u.clone(),
                        params: params.clone(),
                        result: None,
                    });
                }
            }
            Record::Result {
                trial_id,
                ok,
                loss,
                response,
                ..
            } => {
                if let Some(t) = out.iter_mut().find(|t| t.trial_id == *trial_id) {
                    t.result = Some((*ok, loss.clone(), response.clone()));
                }
            }
        }
    }
    out.sort_by_key(|t| t.trial_id);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> StudyConfig {
        serde_json::from_value(serde_json::json!({
            "name": "t",
            "scorer": {"cmd": ["x"], "workers": 1},
            "space": [{"type": "float", "name": "a", "lo": 0, "hi": 1}],
            "objectives": [
                {"key": "skill.entry", "direction": "max", "minus_baseline": true},
                {"key": "err", "direction": "min"}
            ],
            "sampler": {"kind": "sobol"},
            "budget": {"max_evals": 10},
            "min_events": 5
        }))
        .unwrap()
    }

    #[test]
    fn loss_orients_and_subtracts_baseline() {
        let c = cfg();
        let r = serde_json::json!({
            "objectives": {"skill": {"entry": 0.5}, "err": 2.0},
            "baseline": {"skill": {"entry": 0.2}},
            "n_events": 10
        });
        let l = c.loss(&r).unwrap();
        assert!((l[0] + 0.3).abs() < 1e-12);
        assert_eq!(l[1], 2.0);
    }

    #[test]
    fn required_fields_must_match() {
        let mut c = cfg();
        c.require = serde_json::from_str(r#"{"minutes": true, "missing_minutes": 0}"#).unwrap();
        let mut r = serde_json::json!({"objectives": {"skill": {"entry": 1}, "err": 0}, "baseline": {"skill": {"entry": 0}}, "n_events": 9, "minutes": true, "missing_minutes": 0});
        assert!(c.loss(&r).is_ok());
        r["missing_minutes"] = 3.into();
        assert!(c.loss(&r).is_err());
        r["missing_minutes"] = 0.0.into();
        assert!(c.loss(&r).is_ok());
        r.as_object_mut().unwrap().remove("minutes");
        assert!(c.loss(&r).is_err());
    }

    #[test]
    fn too_few_events_fails() {
        let c = cfg();
        let r = serde_json::json!({"objectives": {"skill": {"entry": 1}, "err": 0}, "baseline": {"skill": {"entry": 0}}, "n_events": 2});
        assert!(c.loss(&r).is_err());
    }

    #[test]
    fn budget_cap_enforced() {
        let mut c = cfg();
        c.budget.max_evals = MAX_EVALS_CAP + 1;
        assert!(c.check().is_err());
    }

    #[test]
    fn changed_config_is_refused() {
        let dir = std::env::temp_dir().join(format!("pbtb-opt-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Study::open(&dir, Some(cfg())).unwrap();
        let mut wider = cfg();
        wider.budget.max_evals = 20;
        assert!(Study::open(&dir, Some(wider)).is_err());
        assert!(Study::open(&dir, Some(cfg())).is_ok());
        fs::remove_dir_all(&dir).unwrap();
    }
}
