//! `pbtb-opt`: parameter search over resident scorers.
//!
//! A scorer is any program that reads one JSON request per line on stdin,
//! `{trial_id, params, split, fidelity, seed, ...request_extra}`, and writes
//! one JSON answer per line on stdout,
//! `{trial_id, objectives, baseline, n_events, wall_ms, data_hash,
//! code_version}` (or `{trial_id, error}`). It exits when stdin closes.
//! See `docs/OPTIMIZER.md`.

mod driver;
mod pool;
mod rerank;
mod sampler;
mod select;
mod space;
mod study;

use std::fs::File;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};

#[derive(Parser)]
#[command(name = "pbtb-opt", about = "Parameter search over resident scorers")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Start a study, or resume it (same config) after a stop or crash.
    Run {
        #[arg(long)]
        study: PathBuf,
        /// Study config; may be omitted when resuming.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Print the best plateaus with their val and test results.
    Summary {
        #[arg(long)]
        study: PathBuf,
        #[arg(long, default_value_t = 10)]
        top: usize,
    },
    /// Score up to 3 searched trials on the test split; once per study.
    Test {
        #[arg(long)]
        study: PathBuf,
        #[arg(long = "trial", required = true)]
        trials: Vec<u64>,
    },
    /// Score frozen candidate groups on perf windows, veto, and rank by the
    /// lower quartile of bear-window Calmar; start or resume.
    Rerank {
        #[arg(long)]
        dir: PathBuf,
        /// Rerank config; may be omitted when resuming.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Score up to 3 ranked groups on the holdout window; once per rerank.
    RerankHoldout {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long = "group", required = true)]
        groups: Vec<String>,
    },
    /// A resident scorer for checking the driver: objective `sphere` is
    /// the squared distance of the numeric params from 0.3.
    MockScorer {
        #[arg(long, default_value_t = 0)]
        delay_ms: u64,
        /// Exit without answering when param `a` exceeds this (crash test).
        #[arg(long)]
        die_above: Option<f64>,
    },
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Run { study, config } => {
            let cfg = config
                .map(|p| -> Result<_> {
                    serde_json::from_reader(File::open(&p)?)
                        .with_context(|| format!("reading {}", p.display()))
                })
                .transpose()?;
            driver::run(&study, cfg)
        }
        Cmd::Summary { study, top } => {
            let s = study::Study::open(&study, None)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&driver::summary(&s, top)?)?
            );
            Ok(())
        }
        Cmd::Test { study, trials } => driver::test(&study, &trials),
        Cmd::Rerank { dir, config } => {
            let cfg = config
                .map(|p| -> Result<_> {
                    serde_json::from_reader(File::open(&p)?)
                        .with_context(|| format!("reading {}", p.display()))
                })
                .transpose()?;
            rerank::run(&dir, cfg)
        }
        Cmd::RerankHoldout { dir, groups } => rerank::holdout(&dir, &groups),
        Cmd::MockScorer {
            delay_ms,
            die_above,
        } => mock_scorer(delay_ms, die_above),
    }
}

fn mock_scorer(delay_ms: u64, die_above: Option<f64>) -> Result<()> {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let start = Instant::now();
        let req: Value = serde_json::from_str(&line?)?;
        if let (Some(lim), Some(a)) = (die_above, req["params"]["a"].as_f64())
            && a > lim
        {
            std::process::exit(3);
        }
        if delay_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        }
        let sphere: f64 = req["params"]
            .as_object()
            .map(|p| {
                p.values()
                    .filter_map(Value::as_f64)
                    .map(|x| (x - 0.3).powi(2))
                    .sum()
            })
            .unwrap_or(f64::NAN);
        if req["stage"] == "perf" {
            writeln!(out, "{}", mock_perf(&req))?;
            out.flush()?;
            continue;
        }
        let ans = json!({
            "trial_id": req["trial_id"],
            "objectives": {"sphere": sphere, "split_seen": req["split"]},
            "baseline": {"sphere": 0.0},
            "n_events": 100,
            "wall_ms": start.elapsed().as_millis() as u64,
            "data_hash": "mock",
            "code_version": env!("CARGO_PKG_VERSION"),
        });
        writeln!(out, "{ans}")?;
        out.flush()?;
    }
    Ok(())
}

/// Mock `perf` answer: return `a`, drawdown `b` scaled by the split name's
/// length (so windows differ from the record split), liquidated above 0.9.
fn mock_perf(req: &Value) -> Value {
    let a = req["params"]["a"].as_f64().unwrap_or(0.0);
    let b = req["params"]["b"].as_f64().unwrap_or(0.0);
    let scale = req["split"].as_str().map_or(1.0, |s| s.len() as f64 / 3.0);
    let dd = b * scale;
    json!({
        "trial_id": req["trial_id"],
        "objectives": {"perf": {"ret": a, "max_dd": dd, "intrabar_dd": dd,
            "calmar": if dd > 0.0 { json!(a / dd) } else { Value::Null },
            "entries": 50, "entries_per_week": 2.0}},
        "n_events": 50,
        "liquidated": a > 0.9,
        "minutes": true,
        "missing_minutes": 0,
        "wall_ms": 1,
        "data_hash": "mock",
        "code_version": env!("CARGO_PKG_VERSION"),
    })
}
