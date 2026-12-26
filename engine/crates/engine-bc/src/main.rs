//! `pbtb-bc`: scores strategy parameters by how closely they reproduce a
//! leader's recorded trades, stage by stage.
//!
//! ```text
//! pbtb-bc serve --spec S --store D --instruments J [--passivbot-root R] [--minutes M]
//! pbtb-bc segments --leader L [--min-len 15] [--penalty P]
//! ```
//! `serve` loads the data once, then reads one trial per stdin line and
//! writes one result per stdout line (see `docs/BC_SCORER.md`). `segments`
//! finds where the leader's per-position behaviour changes.

mod leader;
mod score;

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use engine_backtest::BacktestData;
use engine_core::domain::market::{DAY_MS, Ms};
use engine_core::ports::{HourlySource, IntrabarSource};
use engine_core::usecase::segments::{SegmentParams, breakpoints};
use engine_data::{MinuteStore, load_bars, parse_time};
use serde_json::{Value, json};

use score::{Scorer, Spec, Trial};

#[derive(Parser)]
#[command(
    name = "pbtb-bc",
    about = "Behaviour-cloning scorer for the pbtb engine"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Score trials from stdin (JSONL) until it closes.
    Serve {
        #[arg(long)]
        spec: PathBuf,
        /// The engine's 1h store.
        #[arg(long)]
        store: PathBuf,
        #[arg(long)]
        instruments: PathBuf,
        #[arg(long)]
        passivbot_root: Option<PathBuf>,
        /// The engine's 1m store; results count only with it.
        #[arg(long)]
        minutes: Option<PathBuf>,
    },
    /// Breakpoints in the leader's closed positions (profit, hold, legs, first notional).
    Segments {
        #[arg(long)]
        leader: PathBuf,
        #[arg(long, default_value_t = 15)]
        min_len: usize,
        #[arg(long)]
        penalty: Option<f64>,
    },
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Serve {
            spec,
            store,
            instruments,
            passivbot_root,
            minutes,
        } => serve(
            &spec,
            &store,
            &instruments,
            passivbot_root.as_deref(),
            minutes,
        ),
        Cmd::Segments {
            leader,
            min_len,
            penalty,
        } => segments(&leader, min_len, penalty),
    }
}

fn serve(
    spec_path: &std::path::Path,
    store: &std::path::Path,
    instruments: &std::path::Path,
    passivbot_root: Option<&std::path::Path>,
    minutes: Option<PathBuf>,
) -> Result<()> {
    let spec: Spec = serde_json::from_str(
        &fs::read_to_string(spec_path).with_context(|| format!("read {}", spec_path.display()))?,
    )
    .context("spec")?;
    let base: Value = serde_json::from_str(
        &fs::read_to_string(&spec.base_config)
            .with_context(|| format!("read {}", spec.base_config.display()))?,
    )
    .context("base_config")?;
    let leader_text = fs::read_to_string(&spec.leader_events)
        .with_context(|| format!("read {}", spec.leader_events.display()))?;
    let leader = leader::parse(&leader_text)?;
    let mut splits = BTreeMap::new();
    for (name, [a, b]) in &spec.splits {
        let (a, b) = (parse_time(a)?, parse_time(b)?);
        if a >= b {
            bail!("split {name}: start must be before end");
        }
        splits.insert(name.clone(), (a, b));
    }
    let (Some(lo), Some(hi)) = (
        splits.values().map(|s| s.0).min(),
        splits.values().map(|s| s.1).max(),
    ) else {
        bail!("spec has no splits");
    };
    score::sim_params(&spec, lo, hi)?;
    let hi = hi + (spec.tail_days * DAY_MS as f64) as Ms;
    let lo = lo - (spec.warmup_days * DAY_MS as f64) as Ms;

    let (store, src) = engine_data::open(store, instruments, passivbot_root)?;
    let mut instruments = src.instruments()?;
    for i in &mut instruments {
        i.min_qty = store.meta.min_qty(&i.symbol);
        i.qty_step = store.meta.qty_step(&i.symbol);
    }
    let bars = load_bars(&src, &instruments, lo, hi)?;
    let data_end = bars
        .values()
        .filter_map(|b| {
            b.last()
                .map(|c| c.ts + engine_core::domain::market::HOUR_MS)
        })
        .max()
        .unwrap_or(hi)
        .min(hi);
    let mut perf_windows = BTreeMap::new();
    for (name, [a, b]) in &spec.perf_windows {
        perf_windows.insert(name.clone(), (parse_time(a)?, parse_time(b)?));
    }
    score::check_perf_windows(&perf_windows, &splits, &leader, spec.perf_buffer_days)?;
    let all_instruments = instruments.clone();
    instruments.retain(|i| bars.contains_key(&i.symbol));
    let load = move |lo: Ms, hi: Ms| -> Result<BacktestData> {
        let bars = load_bars(&src, &all_instruments, lo, hi)?;
        let instruments = all_instruments
            .iter()
            .filter(|i| bars.contains_key(&i.symbol))
            .cloned()
            .collect();
        Ok(BacktestData {
            triggers: Vec::new(),
            instruments,
            bars,
            funding: BTreeMap::new(),
        })
    };
    let minute_store = minutes.map(MinuteStore::new);
    let scorer = Scorer {
        base,
        leader,
        data: BacktestData {
            triggers: Vec::new(),
            instruments,
            bars,
            funding: BTreeMap::new(),
        },
        intrabar: minute_store.as_ref().map(|m| m as &dyn IntrabarSource),
        splits,
        data_end,
        data_hash: fnv(leader_text.as_bytes()),
        perf_windows,
        load: Box::new(load),
        perf_cache: Default::default(),
        spec,
    };
    eprintln!("pbtb-bc: ready ({} leader events)", scorer.leader.len());

    let mut stdin = std::io::stdin().lock();
    let mut out = std::io::stdout().lock();
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if stdin.read_until(b'\n', &mut buf)? == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&buf);
        if line.trim().is_empty() {
            continue;
        }
        let started = Instant::now();
        let reply = match serde_json::from_str::<Trial>(&line) {
            Err(e) => {
                let id = serde_json::from_str::<Value>(&line)
                    .ok()
                    .and_then(|v| v.get("trial_id").cloned())
                    .unwrap_or(Value::Null);
                json!({"trial_id": id, "error": format!("bad trial: {e}")})
            }
            Ok(t) => match scorer.score(&t) {
                Ok(mut v) => {
                    if let Some(o) = v.as_object_mut() {
                        o.insert("trial_id".into(), t.trial_id.clone());
                        o.insert("stage".into(), json!(t.stage));
                        o.insert("split".into(), json!(t.split));
                        o.insert(
                            "wall_ms".into(),
                            json!(started.elapsed().as_millis() as u64),
                        );
                        o.insert("data_hash".into(), json!(scorer.data_hash));
                        o.insert("code_version".into(), json!(code_version()));
                    }
                    v
                }
                Err(e) => json!({"trial_id": t.trial_id, "error": format!("{e:#}")}),
            },
        };
        writeln!(out, "{reply}")?;
        out.flush()?;
    }
    Ok(())
}

fn segments(path: &std::path::Path, min_len: usize, penalty: Option<f64>) -> Result<()> {
    let ev = leader::read(path)?;
    let rows = leader::position_features(&ev);
    if rows.is_empty() {
        println!(
            "{}",
            json!({"closed_positions": 0, "breakpoints_ts": [], "segments": []})
        );
        return Ok(());
    }
    let feats: Vec<Vec<f64>> = rows.iter().map(|r| r.1.clone()).collect();
    let cuts = breakpoints(&feats, SegmentParams { min_len, penalty })?;
    let mut bounds = vec![0];
    bounds.extend(&cuts);
    bounds.push(rows.len());
    let segs: Vec<Value> = bounds
        .windows(2)
        .map(|w| {
            let part = &feats[w[0]..w[1]];
            let mean = |k: usize| part.iter().map(|r| r[k]).sum::<f64>() / part.len() as f64;
            json!({
                "from_ts": rows[w[0]].0,
                "positions": part.len(),
                "mean_profit": mean(0),
                "mean_hold_h": mean(1),
                "mean_legs": mean(2),
                "mean_first_notional": mean(3),
            })
        })
        .collect();
    println!(
        "{}",
        json!({"closed_positions": rows.len(), "breakpoints_ts": cuts.iter().map(|&i| rows[i].0).collect::<Vec<_>>(), "segments": segs})
    );
    Ok(())
}

fn code_version() -> &'static str {
    option_env!("PBTB_BC_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// FNV-1a, a stable fingerprint of the leader data a result was scored on.
fn fnv(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}
