//! The search loop: replay the log, keep every worker busy until the
//! budget is spent, re-score plateau candidates on `val`, and send at most
//! `MAX_TEST_TRIALS` trials to `test`, once per study.

use std::collections::{HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value, json};

use crate::pool::{Done, Job, Pool};
use crate::sampler::Token;
use crate::select::{default_k, plateau_order, plateau_scores};
use crate::study::{MAX_TEST_TRIALS, Record, Study, StudyConfig, Trial, now_secs, trials};

pub const SPLIT_FIT: &str = "fit";
pub const SPLIT_VAL: &str = "val";
pub const SPLIT_TEST: &str = "test";

fn request(c: &StudyConfig, trial_id: u64, split: &str, params: &Map<String, Value>) -> Value {
    let mut r = c.request_extra.clone();
    r.insert("trial_id".into(), trial_id.into());
    r.insert("params".into(), Value::Object(params.clone()));
    r.insert("split".into(), split.into());
    r.insert("fidelity".into(), c.fidelity.clone().unwrap_or(Value::Null));
    r.insert("seed".into(), trial_id.into());
    Value::Object(r)
}

/// Turns a worker's answer into the result record and the loss to tell.
fn settle(c: &StudyConfig, done: Done) -> (Record, Vec<f64>) {
    let fail = vec![f64::INFINITY; c.objectives.len()];
    let (ok, loss, response, error) = match done.response {
        Ok(r) => match c.loss(&r) {
            Ok(l) => (true, l, Some(r), None),
            Err(e) => (false, fail, Some(r), Some(format!("{e:#}"))),
        },
        Err(e) => (false, fail, None, Some(format!("{e:#}"))),
    };
    let rec = Record::Result {
        trial_id: done.trial_id,
        ok,
        // JSON has no infinity; failures are stored as an empty loss.
        loss: if ok { loss.clone() } else { Vec::new() },
        response,
        error,
    };
    (rec, loss)
}

/// Trial id of probe requests; never logged.
const PROBE_ID: u64 = u64::MAX;

/// Sends one unlogged request and reports whether a scorer answered it at
/// all (an `error` answer counts: the scorer is alive).
fn probe(pool: &Pool, c: &StudyConfig, params: &Map<String, Value>) -> Result<bool> {
    pool.submit(Job {
        trial_id: PROBE_ID,
        request: request(c, PROBE_ID, SPLIT_FIT, params),
    })?;
    let done = pool.results.recv().context("scorer workers gone")?;
    refuse_spawn_failure(&done)?;
    Ok(!done.startup_failure)
}

/// A scorer that cannot even be started is a broken setup: stop before
/// anything is recorded.
fn refuse_spawn_failure(done: &Done) -> Result<()> {
    if done.spawn_failed {
        let e = done
            .response
            .as_ref()
            .err()
            .map(|e| format!("{e:#}"))
            .unwrap_or_default();
        bail!("scorer failed to start (trial {}): {e}", done.trial_id);
    }
    Ok(())
}

fn stored_loss(t: &Trial, m: usize) -> Option<Vec<f64>> {
    t.result.as_ref().map(|(ok, l, _)| {
        if *ok {
            l.clone()
        } else {
            vec![f64::INFINITY; m]
        }
    })
}

fn same_point(a: &[f64], b: &[f64]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-12)
}

pub fn run(dir: &Path, config: Option<StudyConfig>) -> Result<()> {
    let mut study = Study::open(dir, config)?;
    let c = study.config.clone();
    let m = c.objectives.len();
    let all = trials(&study.records()?);
    let mut sampler = c.sampler.build(c.space.dim(), m)?;

    // Replay: the sampler hands out the same points in the same order, and
    // dispatched trials without a result are sent again under their id.
    let mut redo: VecDeque<(u64, Token, Vec<f64>)> = VecDeque::new();
    for t in all.iter().filter(|t| t.split == SPLIT_FIT) {
        let (tok, u) = sampler
            .ask()
            .ok_or_else(|| anyhow!("replay stalled at trial {}", t.trial_id))?;
        if t.token != Some(tok) || !same_point(&u, &t.u) {
            bail!(
                "replay diverged at trial {}: the log does not match this sampler",
                t.trial_id
            );
        }
        match stored_loss(t, m) {
            Some(l) => sampler.tell(tok, &l),
            None => redo.push_back((t.trial_id, tok, u)),
        }
    }
    // Params a probe sends to tell a broken setup from crashing trials: the
    // latest trial that scored, else the centre of the space.
    let probe_params = all
        .iter()
        .rfind(|t| t.split == SPLIT_FIT && matches!(t.result, Some((true, _, _))))
        .map(|t| t.params.clone())
        .unwrap_or_else(|| c.space.decode(&vec![0.5; c.space.dim()]));
    let mut next_id = all.iter().map(|t| t.trial_id + 1).max().unwrap_or(0);
    let mut evals = all
        .iter()
        .filter(|t| t.split == SPLIT_FIT && t.result.is_some())
        .count();

    let pool = Pool::new(&c.scorer.cmd, c.scorer.workers);
    let start = Instant::now();
    let wall_ok = |s: &Instant| {
        c.budget
            .max_wall_secs
            .is_none_or(|w| s.elapsed().as_secs() < w)
    };
    let mut inflight: HashMap<u64, (Token, Vec<f64>)> = HashMap::new();
    // Trials whose scorer died before any scorer had answered. Until one
    // answers, the setup may be broken, so they are held unrecorded; after
    // that they are re-sent, and a second death is the trial's own failure.
    let mut deferred: Vec<(u64, Token, Vec<f64>)> = Vec::new();
    let mut best = f64::INFINITY;
    loop {
        if pool.any_answered() && !deferred.is_empty() {
            redo.extend(deferred.drain(..));
        }
        while inflight.len() < c.scorer.workers
            && evals + inflight.len() + deferred.len() < c.budget.max_evals
            && deferred.len() < 2 * c.scorer.workers
            && wall_ok(&start)
        {
            let (id, tok, u) = match redo.pop_front() {
                Some(r) => r,
                None => match sampler.ask() {
                    Some((tok, u)) => {
                        let id = next_id;
                        next_id += 1;
                        study.append(&Record::Dispatch {
                            trial_id: id,
                            split: SPLIT_FIT.into(),
                            token: Some(tok),
                            u: u.clone(),
                            params: c.space.decode(&u),
                        })?;
                        (id, tok, u)
                    }
                    None => break,
                },
            };
            let req = request(&c, id, SPLIT_FIT, &c.space.decode(&u));
            pool.submit(Job {
                trial_id: id,
                request: req,
            })?;
            inflight.insert(id, (tok, u));
        }
        if inflight.is_empty() {
            if !deferred.is_empty() && probe(&pool, &c, &probe_params)? {
                // The setup works, so the held trials crash on their own.
                for (id, tok, _) in deferred.drain(..) {
                    study.append(&Record::Result {
                        trial_id: id,
                        ok: false,
                        loss: Vec::new(),
                        response: None,
                        error: Some("scorer died on this trial; a probe answered".into()),
                    })?;
                    evals += 1;
                    sampler.tell(tok, &vec![f64::INFINITY; m]);
                    eprintln!("trial {id}: failed: scorer died on this trial");
                }
                continue;
            }
            if !deferred.is_empty() {
                // Nothing recorded: the trials are re-sent next run.
                bail!(
                    "scorer died before answering on {} trials and never answered; fix the setup and rerun",
                    deferred.len()
                );
            }
            break;
        }
        let done = pool.results.recv().context("scorer workers gone")?;
        let (tok, u) = inflight
            .remove(&done.trial_id)
            .ok_or_else(|| anyhow!("answer for unknown trial {}", done.trial_id))?;
        let id = done.trial_id;
        let wall = done.wall_ms;
        refuse_spawn_failure(&done)?;
        if done.startup_failure {
            eprintln!("trial {id}: scorer died before any answer; held back");
            deferred.push((id, tok, u));
            continue;
        }
        let (rec, loss) = settle(&c, done);
        if let Record::Result { error: Some(e), .. } = &rec {
            eprintln!("trial {id}: failed: {e}");
        }
        study.append(&rec)?;
        evals += 1;
        sampler.tell(tok, &loss);
        best = best.min(loss[0]);
        eprintln!(
            "[{evals}/{}] trial {id} loss {:?} ({wall} ms) best {best:.6}",
            c.budget.max_evals, loss
        );
    }

    let val_n = run_val(&mut study, &pool)?;
    drop(pool);
    let recs = study.records()?;
    let all = trials(&recs);
    let count = |s: &str| {
        all.iter()
            .filter(|t| t.split == s && t.result.is_some())
            .count()
    };
    let failed = all
        .iter()
        .filter(|t| matches!(t.result, Some((false, _, _))))
        .count();
    let mut counts = Map::new();
    counts.insert("evals_fit".into(), count(SPLIT_FIT).into());
    counts.insert("evals_val".into(), count(SPLIT_VAL).into());
    counts.insert("failed".into(), failed.into());
    counts.insert("val_this_run".into(), val_n.into());
    study.ledger("search", &counts)?;
    let s = summary(&study, 10)?;
    fs::write(dir.join("summary.json"), serde_json::to_string_pretty(&s)?)?;
    println!("{}", serde_json::to_string_pretty(&s)?);
    Ok(())
}

fn run_val(study: &mut Study, pool: &Pool) -> Result<usize> {
    let c = study.config.clone();
    if c.val_top_k == 0 {
        return Ok(0);
    }
    let m = c.objectives.len();
    let all = trials(&study.records()?);
    let fit: Vec<&Trial> = all
        .iter()
        .filter(|t| t.split == SPLIT_FIT && t.result.is_some())
        .collect();
    if fit.is_empty() {
        return Ok(0);
    }
    let us: Vec<Vec<f64>> = fit.iter().map(|t| t.u.clone()).collect();
    let ls: Vec<Vec<f64>> = fit.iter().map(|t| stored_loss(t, m).unwrap()).collect();
    let order = plateau_order(&us, &ls, default_k(fit.len()));
    let mut next_id = all.iter().map(|t| t.trial_id + 1).max().unwrap_or(0);
    let mut sent = 0;
    for &i in order
        .iter()
        .filter(|&&i| matches!(fit[i].result, Some((true, _, _))))
        .take(c.val_top_k)
    {
        let t = fit[i];
        if all.iter().any(|v| {
            v.split == SPLIT_VAL && matches!(v.result, Some((true, _, _))) && same_point(&v.u, &t.u)
        }) {
            continue;
        }
        let id = next_id;
        next_id += 1;
        study.append(&Record::Dispatch {
            trial_id: id,
            split: SPLIT_VAL.into(),
            token: None,
            u: t.u.clone(),
            params: t.params.clone(),
        })?;
        pool.submit(Job {
            trial_id: id,
            request: request(&c, id, SPLIT_VAL, &t.params),
        })?;
        sent += 1;
    }
    for _ in 0..sent {
        let done = pool.results.recv().context("scorer workers gone")?;
        refuse_spawn_failure(&done)?;
        let (rec, _) = settle(&c, done);
        study.append(&rec)?;
    }
    Ok(sent)
}

/// The best plateaus of the fit search with their val results, if any.
pub fn summary(study: &Study, top: usize) -> Result<Value> {
    let c = &study.config;
    let m = c.objectives.len();
    let all = trials(&study.records()?);
    let fit: Vec<&Trial> = all
        .iter()
        .filter(|t| t.split == SPLIT_FIT && t.result.is_some())
        .collect();
    let us: Vec<Vec<f64>> = fit.iter().map(|t| t.u.clone()).collect();
    let ls: Vec<Vec<f64>> = fit.iter().map(|t| stored_loss(t, m).unwrap()).collect();
    let k = default_k(fit.len());
    let scores = plateau_scores(&us, &ls, k);
    let order = plateau_order(&us, &ls, k);
    let other = |split: &str, u: &[f64]| {
        pick(&all, split, u)
            .and_then(|v| v.result.clone())
            .map(|(ok, l, r)| json!({"trial_id": v_id(&all, split, u), "ok": ok, "loss": l, "objectives": r.and_then(|r| r.get("objectives").cloned())}))
    };
    let rows: Vec<Value> = order
        .iter()
        .filter(|&&i| matches!(fit[i].result, Some((true, _, _))))
        .take(top)
        .map(|&i| {
            let t = fit[i];
            json!({
                "trial_id": t.trial_id,
                "params": t.params,
                "fit_loss": ls[i],
                "plateau": scores[i],
                "val": other(SPLIT_VAL, &t.u),
                "test": other(SPLIT_TEST, &t.u),
            })
        })
        .collect();
    Ok(json!({
        "study": c.name,
        "config_hash": c.hash(),
        "objectives": c.objectives,
        "evals_fit": fit.len(),
        "plateau_k": k,
        "test_locked": study.dir.join("test.lock").exists(),
        "top": rows,
    }))
}

fn v_id(all: &[Trial], split: &str, u: &[f64]) -> Option<u64> {
    pick(all, split, u).map(|v| v.trial_id)
}

/// The latest successful score of a point on a split, else its latest failure.
fn pick<'a>(all: &'a [Trial], split: &str, u: &[f64]) -> Option<&'a Trial> {
    let at = |v: &&Trial| v.split == split && same_point(&v.u, u);
    all.iter()
        .filter(at)
        .rfind(|v| matches!(v.result, Some((true, _, _))))
        .or_else(|| all.iter().filter(at).rfind(|v| v.result.is_some()))
}

/// Scores up to `MAX_TEST_TRIALS` searched trials on the test split. The
/// lock is written before anything is sent, so a study reaches test once
/// even if this run dies halfway.
pub fn test(dir: &Path, ids: &[u64]) -> Result<()> {
    let mut study = Study::open(dir, None)?;
    let c = study.config.clone();
    let mut ids = ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() || ids.len() > MAX_TEST_TRIALS {
        bail!("pick 1..={MAX_TEST_TRIALS} trials for test");
    }
    let lock = dir.join("test.lock");
    if lock.exists() {
        bail!(
            "test split already used for this study ({}); a new test needs a new study",
            lock.display()
        );
    }
    let all = trials(&study.records()?);
    let mut picked = Vec::new();
    for id in &ids {
        let t = all
            .iter()
            .find(|t| t.trial_id == *id && t.split != SPLIT_TEST)
            .ok_or_else(|| anyhow!("no searched trial {id}"))?;
        if !matches!(t.result, Some((true, _, _))) {
            bail!("trial {id} has no successful result");
        }
        picked.push(t.clone());
    }
    // create_new makes the lock atomic against a concurrent `test`; the
    // ledger line goes with it, so tested trials count even if scoring dies.
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)
        .with_context(|| format!("test split already used: {}", lock.display()))?;
    f.write_all(serde_json::to_string(&json!({"ts": now_secs(), "trials": ids}))?.as_bytes())?;
    drop(f);
    let mut counts = Map::new();
    counts.insert("evals_test".into(), picked.len().into());
    counts.insert("trials".into(), json!(ids));
    study.ledger("test", &counts)?;
    let pool = Pool::new(&c.scorer.cmd, c.scorer.workers.min(picked.len()));
    let first_id = all.iter().map(|t| t.trial_id + 1).max().unwrap_or(0);
    for (id, t) in (first_id..).zip(&picked) {
        study.append(&Record::Dispatch {
            trial_id: id,
            split: SPLIT_TEST.into(),
            token: None,
            u: t.u.clone(),
            params: t.params.clone(),
        })?;
        pool.submit(Job {
            trial_id: id,
            request: request(&c, id, SPLIT_TEST, &t.params),
        })?;
    }
    for _ in 0..picked.len() {
        let done = pool.results.recv().context("scorer workers gone")?;
        let (rec, _) = settle(&c, done);
        study.append(&rec)?;
    }
    drop(pool);
    let s = summary(&study, 10)?;
    fs::write(dir.join("summary.json"), serde_json::to_string_pretty(&s)?)?;
    println!("{}", serde_json::to_string_pretty(&s)?);
    Ok(())
}
