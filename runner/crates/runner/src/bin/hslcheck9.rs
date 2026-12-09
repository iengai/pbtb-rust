//! `pb-hslcheck9`: replays a fake-live HSL recording (`hsl_calls.jsonl`,
//! written by `tools/fake_live_v9.py`) through `v9::hsl` and diffs, call by
//! call, the request metadata and the native output.
//!
//! Each recorded call is one scope's evaluation. Its account facts (balance,
//! positions, fills, marks, fill interval) are read back from the recorded
//! metadata and captured again with the scope as target, so the check covers
//! the capture assembly, the budget observations, the replay owners and the
//! envelope checks; the price grid is projected from the fake exchange's
//! candles. The live candle source can lag the newest minute, so the grid is
//! projected with the newest 0..=3 minutes withheld and the lag whose digest
//! matches the recording is used (reported per lag).
//!
//! ```text
//! cargo run -q -p pb-runner --no-default-features --features engine-v9 --release \
//!   --bin pb-hslcheck9 -- --config <config.json> --calls <hsl_calls.jsonl> \
//!   --scenario <run>/scenario.json
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::io::BufRead;
use std::path::PathBuf;

use anyhow::{anyhow, bail, Context, Result};
use clap::Parser;
use passivbot_rust_v9::hsl_prices::HslCandleSource;
use pb_runner::jsonexact::parse_exact;
use pb_runner::v9::bot_params::ConfigV9;
use pb_runner::v9::emas::Candle;
use pb_runner::v9::hsl::{
    check_supported, CandleRow, CandleSources, CaptureInput, HslState, LedgerFill, Mode, PnlState,
    Quote, Wave,
};
use pb_runner::v9::replay::replay_candles;
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Parser)]
struct Args {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    calls: PathBuf,
    #[arg(long)]
    scenario: PathBuf,
    #[arg(long)]
    verbose: bool,
}

fn read_json(path: &PathBuf) -> Result<Value> {
    parse_exact(&std::fs::read_to_string(path).with_context(|| path.display().to_string())?)
}

/// SHA-256 of the grid's (i64 ts, f64 price) little-endian rows.
fn digest(values: &BTreeMap<String, f64>) -> String {
    let mut rows: Vec<(i64, f64)> = values
        .iter()
        .map(|(t, p)| (t.parse().unwrap_or_default(), *p))
        .collect();
    rows.sort_by_key(|r| r.0);
    let mut h = Sha256::new();
    for (t, p) in rows {
        h.update(t.to_le_bytes());
        h.update(p.to_le_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn source_rows(candles: &[Candle], start: i64, last_open: i64) -> Vec<CandleRow> {
    candles
        .iter()
        .filter(|c| (c.ts as i64) >= start - 60_000 && (c.ts as i64) <= last_open)
        .map(|c| {
            let ts = c.ts as i64;
            (
                ts,
                1,
                Some(c.o as f64),
                Some(c.h as f64),
                Some(c.l as f64),
                Some(c.c as f64),
                Some(ts + 60_000),
            )
        })
        .collect()
}

/// Ledger rows that `capture_fills` turns back into the recorded tape rows.
fn ledger(pair: &Value, side: &str) -> Result<Vec<LedgerFill>> {
    let symbol = pair["symbol"].as_str().unwrap_or_default();
    let mult = pair["position"]["multiplier"].as_f64().unwrap_or(f64::NAN);
    pair["fills"]
        .as_array()
        .ok_or_else(|| anyhow!("pair fills"))?
        .iter()
        .map(|f| {
            let delta = f["delta"].as_f64();
            Ok(LedgerFill {
                symbol: symbol.to_string(),
                position_side: side.to_string(),
                id: f["identity"].as_str().unwrap_or_default().to_string(),
                timestamp_ms: f["timestamp"].as_i64().unwrap_or_default(),
                side: match delta {
                    Some(d) if d < 0.0 => "sell",
                    _ => "buy",
                }
                .to_string(),
                qty: delta.unwrap_or(f64::NAN),
                c_mult: mult,
                price: f["price"].as_f64().unwrap_or(f64::NAN),
                pnl: f["realized"].as_f64().unwrap_or(f64::NAN),
                fee_paid: f["fee"].as_f64().unwrap_or(f64::NAN),
                current_contract: true,
                pnl_state: PnlState::Authoritative,
                fee_exact: true,
                aggregate: false,
            })
        })
        .collect()
}

fn main() -> Result<()> {
    let args = Args::parse();
    let mut cfg = ConfigV9::new(read_json(&args.config)?)?;
    cfg.resolve_coin_overrides(|c| Some(format!("{c}/USDT:USDT")))?;
    check_supported(&cfg, &[Mode::Coin])?;
    let candles = replay_candles(&read_json(&args.scenario)?)?;
    let file = std::fs::File::open(&args.calls)?;
    let mut state = HslState::default();
    let (mut calls, mut meta_bad, mut out_bad, mut owner_bad, mut lag_bad) =
        (0usize, 0usize, 0usize, 0usize, 0usize);
    let mut lags: BTreeMap<i64, usize> = BTreeMap::new();
    let mut actions: BTreeMap<String, usize> = BTreeMap::new();
    let mut replay_of: BTreeMap<String, i64> = BTreeMap::new();
    for line in std::io::BufReader::new(file).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let rec = parse_exact(&line)?;
        calls += 1;
        let meta = &rec["metadata"];
        let snap = &meta["snapshot"];
        let now = snap["now"].as_i64().ok_or_else(|| anyhow!("now"))?;
        let start = snap["start"].as_i64().ok_or_else(|| anyhow!("start"))?;
        let symbol = snap["symbol"].as_str().map(str::to_string);
        let pside: &'static str = match snap["pside"].as_str() {
            Some("long") => "long",
            Some("short") => "short",
            _ => bail!("call {calls}: only coin scopes are replayed"),
        };
        let symbol = symbol.ok_or_else(|| anyhow!("call {calls}: coin scope without symbol"))?;
        let side_index = usize::from(pside == "short");

        let mut positions = BTreeMap::new();
        let mut fills = Vec::new();
        let mut quotes = BTreeMap::new();
        let mut c_mults = BTreeMap::new();
        let mut qty_steps = BTreeMap::new();
        let mut sources = BTreeMap::new();
        let mut lag_used = None;
        let mut position_at = snap["balance_at"].as_i64().unwrap_or(now);
        let mut revision = 0u64;
        let mut fill_interval = None;
        for (pair, grid) in snap["pairs"]
            .as_array()
            .ok_or_else(|| anyhow!("pairs"))?
            .iter()
            .zip(rec["grids"].as_array().ok_or_else(|| anyhow!("grids"))?)
        {
            let sym = pair["symbol"].as_str().unwrap_or_default().to_string();
            let pos = &pair["position"];
            let size = pos["size"].as_f64().unwrap_or_default();
            if size != 0.0 {
                positions.insert(
                    (sym.clone(), pside),
                    (size, pos["basis"].as_f64().unwrap_or_default()),
                );
            }
            position_at = pair["position_at"].as_i64().unwrap_or(position_at);
            revision = pair["revisions"][0].as_u64().unwrap_or_default();
            if let (Some(a), Some(b)) =
                (pair["fills_started_at"].as_i64(), pair["fills_at"].as_i64())
            {
                fill_interval = Some((a, b));
            }
            fills.extend(ledger(pair, pside)?);
            c_mults.insert(sym.clone(), pos["multiplier"].as_f64().unwrap_or(f64::NAN));
            if let Some(q) = pos["quantity_step"].as_f64() {
                qty_steps.insert(sym.clone(), q);
            }
            if grid["len"].as_u64().unwrap_or(0) > 0 {
                let rows = candles
                    .get(&sym)
                    .ok_or_else(|| anyhow!("no candles for {sym}"))?;
                let want = grid["sha256"].as_str().unwrap_or_default();
                for lag in 0..=3i64 {
                    let r = source_rows(rows, start, now - 60_000 * (lag + 1));
                    let (g, _, _) = HslCandleSource::new(r.clone())
                        .project_native(start, now, 0)
                        .map_err(|e| anyhow!(e))?;
                    if digest(&g.values()) == want {
                        lag_used = Some(lag);
                        sources.insert(sym.clone(), CandleSources::new(r, BTreeSet::new()));
                        break;
                    }
                }
                if lag_used.is_none() {
                    lag_bad += 1;
                    println!("call {calls} {sym} @ {now}: no candle lag reproduces the grid");
                }
            }
            // A flat pair without a quote is marked from the source's last
            // close or its newest fill price; anything else came from a quote.
            let mark = pos["mark"].as_f64().unwrap_or(f64::NAN);
            let mark_at = pair["mark_at"].as_i64().unwrap_or_default();
            let from_close = size == 0.0
                && sources.get(&sym).is_some_and(|s: &CandleSources| {
                    HslCandleSource::new(s.rows.clone())
                        .project_native(start, now, 0)
                        .is_ok_and(|(_, last, _)| last == Some((mark, mark_at)))
                });
            let from_fill = size == 0.0
                && grid["len"].as_u64().unwrap_or(0) == 0
                && pair["fills"].as_array().is_some_and(|f| {
                    f.iter().any(|f| {
                        f["timestamp"].as_i64() == Some(mark_at)
                            && f["price"].as_f64() == Some(mark)
                    })
                });
            if !from_close && !from_fill {
                quotes.insert(
                    sym.clone(),
                    Quote {
                        last: mark,
                        fetched_ms: mark_at,
                        valid: true,
                    },
                );
            }
        }
        if let Some(flat) = snap.get("flat_coin") {
            position_at = flat["position_at"].as_i64().unwrap_or(position_at);
            if let (Some(b), None) = (flat["fills_at"].as_i64(), fill_interval) {
                fill_interval = Some((b, b));
            }
        }
        if let Some(lag) = lag_used {
            *lags.entry(lag).or_default() += 1;
        }
        let mut eligible = [BTreeSet::new(), BTreeSet::new()];
        eligible[side_index].insert(symbol.clone());
        let open_orders = BTreeSet::new();
        let input = CaptureInput {
            now_ms: now,
            max_current_age_ms: snap["max_current_age_ms"].as_i64().unwrap_or_default(),
            balance: snap["balance"].as_f64().unwrap_or(f64::NAN),
            balance_observed_ms: snap["balance_at"].as_i64().unwrap_or_default(),
            balance_invalidated: false,
            positions: &positions,
            positions_observed_ms: position_at,
            positions_revision: revision,
            positions_invalidated: false,
            open_order_pairs: &open_orders,
            eligible: &eligible,
            fills: &fills,
            fill_interval,
            quotes: &quotes,
            sources: &sources,
            c_mults: &c_mults,
            qty_steps: &qty_steps,
            target: Some((symbol.as_str(), pside)),
        };
        let replay_id = rec["replay"].as_i64().unwrap_or(-1);
        let key = format!("{symbol}|{pside}");
        let new_owner_recorded = replay_of.get(&key) != Some(&replay_id);
        let had_owner = {
            let scope = pb_runner::v9::hsl::Scope {
                mode: Mode::Coin,
                pside: Some(pside),
                symbol: Some(symbol.clone()),
            };
            state.replays.prune(now);
            state.replays.get_mut(&scope).is_some()
        };
        replay_of.insert(key, replay_id);
        let (requests, unavailable) = state.capture(&cfg, &input)?;
        if new_owner_recorded == had_owner {
            owner_bad += 1;
            println!(
                "call {calls} {symbol} @ {now}: replay owner {} recorded, {} here",
                if new_owner_recorded { "new" } else { "kept" },
                if had_owner { "kept" } else { "new" }
            );
        }
        if !unavailable.is_empty() || requests.len() != 1 {
            meta_bad += 1;
            println!(
                "call {calls} {symbol} @ {now}: {} requests, unavailable {unavailable:?}",
                requests.len()
            );
            continue;
        }
        if let Ok(dir) = std::env::var("HSLCHECK_DUMP") {
            std::fs::write(format!("{dir}/{calls}.json"), &requests[0].metadata)?;
        }
        let ours: Value = parse_exact(&requests[0].metadata)?;
        if ours != *meta {
            meta_bad += 1;
            if meta_bad <= 5 || args.verbose {
                println!("call {calls} {symbol} @ {now}: metadata differs");
                diff("", &ours, meta);
            }
        }
        let (decisions, unavail) = state.evaluate(&requests)?;
        let wave = Wave {
            decisions,
            unavailable: unavail,
        };
        let got = wave
            .decisions
            .first()
            .map(|d| d.output.clone())
            .unwrap_or(Value::Null);
        if got != rec["output"] {
            out_bad += 1;
            if out_bad <= 5 || args.verbose {
                println!("call {calls} {symbol} @ {now}: output differs");
                diff("", &got, &rec["output"]);
            }
        }
        let action = wave
            .decisions
            .first()
            .and_then(|d| d.action.clone())
            .unwrap_or_else(|| "unavailable".into());
        *actions.entry(action).or_default() += 1;
    }
    println!(
        "calls={calls} metadata_mismatch={meta_bad} output_mismatch={out_bad} owner_mismatch={owner_bad} grid_unmatched={lag_bad} lags={lags:?} actions={actions:?}"
    );
    if calls == 0 {
        bail!("no calls in {}", args.calls.display());
    }
    if meta_bad + out_bad + owner_bad + lag_bad > 0 {
        bail!("mismatches");
    }
    Ok(())
}

fn diff(path: &str, a: &Value, b: &Value) {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let keys: BTreeSet<&String> = x.keys().chain(y.keys()).collect();
            for k in keys {
                diff(
                    &format!("{path}/{k}"),
                    x.get(k).unwrap_or(&Value::Null),
                    y.get(k).unwrap_or(&Value::Null),
                );
            }
        }
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                diff(&format!("{path}/{i}"), p, q);
            }
        }
        _ if a != b => println!("  {path}: ours {a} recorded {b}"),
        _ => {}
    }
}
