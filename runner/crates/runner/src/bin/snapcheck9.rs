//! L9.1 acceptance (docs/PLAN.md L9.1): rebuild each recorded line-9 `OrchestratorInput` with
//! `v9::snapshot::InputBuilder` and diff it against the recording.
//!
//! Derived here (compared): every config-derived field (`global`,
//! `bot_params`, `strategy_params`, `minimum_coin_age_days`, `exchange` key
//! set), the EMA and RMS bundles (`emas`, `forager_m1`,
//! `rms_directionality_unavailable`), `effective_min_cost`, `tradable`,
//! `peek_hints`, and the loss-gate cap.
//!
//! Taken from the recording (exchange, account and fill-manager state):
//! balances, positions, trailing extrema and availability, mode overrides,
//! last increase fills, order book, market specs, inception, ranking
//! readiness, the realized memory (its drawdown, and `auto_unstuck_allowed`
//! as whether it is exposed), resting entries (forager
//! incumbents), `allow_missing_strategy_inputs`, and which symbols had no EMA
//! bundle this cycle (a non-tradable symbol with empty strategy EMAs).
//!
//! Candles: the fake exchange's replay timeline (`--scenario`'s `.npy` files,
//! union of all symbols' timestamps, gaps filled flat at the previous close);
//! 1h candles are aggregated from 1m starting where the harness' 1h store
//! started before the call (`h1_fetches.json`, D30). The harness drops the EMA
//! cache every step, so every value is folded afresh. Log-range values are
//! compared within `LOG_RANGE_REL_TOLERANCE`, everything else exactly.
//!
//!     cargo run -p pb-runner --no-default-features --features engine-v9 --bin pb-snapcheck9 -- \
//!       --config tests/fixtures/configs/fake_v9/tm.json \
//!       --recordings tests/fixtures/recordings/fake_v9/tm --scenario <run>/scenario.json

use anyhow::{anyhow, bail, Context, Result};
use clap::Parser;
use pb_runner::jsonexact::parse_exact;
use pb_runner::mock_exchange::read_npy_rows;
use pb_runner::v9::bot_params::ConfigV9;
use pb_runner::v9::emas::{Candle, LOG_RANGE_REL_TOLERANCE};
use pb_runner::v9::snapshot::{
    AccountState, ExchangeSpec, InputBuilder, SideState, SymbolState, ONE_HOUR_MS, ONE_MIN_MS,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Parser, Debug)]
struct Args {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    recordings: PathBuf,
    /// Scenario file of the run (`replay.symbols.<symbol>.files`).
    #[arg(long)]
    scenario: PathBuf,
    /// Print every mismatch instead of the first three per path.
    #[arg(long)]
    verbose: bool,
}

fn read_json(path: &Path) -> Result<Value> {
    let text = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
    parse_exact(&text).with_context(|| path.display().to_string())
}

/// Set a dotted `MANIFEST.config_overrides` key.
fn set_dotted(root: &mut Value, key: &str, value: Value) -> Result<()> {
    let mut node = root;
    let parts: Vec<&str> = key.split('.').collect();
    for part in &parts[..parts.len() - 1] {
        node = node
            .as_object_mut()
            .ok_or_else(|| anyhow!("{key}: {part} is not an object"))?
            .entry(part.to_string())
            .or_insert_with(|| Value::Object(Default::default()));
    }
    node.as_object_mut()
        .ok_or_else(|| anyhow!("{key}: parent is not an object"))?
        .insert(parts[parts.len() - 1].to_string(), value);
    Ok(())
}

/// The fake exchange's replay timeline: the union of every symbol's
/// timestamps, a missing minute being a flat zero-volume candle at the
/// previous close.
fn replay_candles(scenario: &Value) -> Result<BTreeMap<String, Vec<Candle>>> {
    let symbols = scenario
        .pointer("/replay/symbols")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow!("scenario has no replay.symbols"))?;
    let mut raw = BTreeMap::new();
    let mut union = BTreeSet::new();
    for (symbol, spec) in symbols {
        let mut rows = Vec::new();
        for f in spec
            .get("files")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("{symbol}: no files"))?
        {
            let f = f.as_str().ok_or_else(|| anyhow!("{symbol}: bad file"))?;
            rows.extend(read_npy_rows(Path::new(f))?);
        }
        rows.sort_by(|a, b| a[0].total_cmp(&b[0]));
        rows.dedup_by(|a, b| a[0] == b[0]);
        union.extend(rows.iter().map(|r| r[0] as u64));
        raw.insert(symbol.clone(), rows);
    }
    let mut out = BTreeMap::new();
    for (symbol, rows) in raw {
        let mut filled = Vec::with_capacity(union.len());
        let mut it = rows.iter().peekable();
        let mut last: Option<[f64; 6]> = None;
        for &t in &union {
            let row = match it.peek() {
                Some(r) if r[0] as u64 == t => *it.next().expect("peeked"),
                _ => {
                    let Some(prev) = last else {
                        bail!("{symbol}: replay has no candle at or before {t}");
                    };
                    [t as f64, prev[4], prev[4], prev[4], prev[4], 0.0]
                }
            };
            last = Some(row);
            filled.push(Candle::new(row));
        }
        out.insert(symbol, filled);
    }
    Ok(out)
}

fn aggregate_1h(rows: &[Candle]) -> Vec<Candle> {
    let mut out: Vec<Candle> = Vec::new();
    for r in rows {
        let bucket = r.ts / ONE_HOUR_MS * ONE_HOUR_MS;
        match out.last_mut() {
            Some(c) if c.ts == bucket => {
                c.h = c.h.max(r.h);
                c.l = c.l.min(r.l);
                c.c = r.c;
                c.bv += r.bv;
            }
            _ => out.push(Candle { ts: bucket, ..*r }),
        }
    }
    out
}

/// Where the harness' 1h store started for `symbol` before the call recorded
/// at wall time `wall_ms` (0: no fetch yet).
fn h1_start(fetches: &Value, symbol: &str, wall_ms: u64) -> u64 {
    fetches
        .get(symbol)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|e| Some((e.get(0)?.as_u64()?, e.get(1)?.as_u64()?)))
        .filter(|(wall, _)| *wall < wall_ms)
        .map(|(_, since)| since)
        .min()
        .unwrap_or(0)
}

fn f(v: &Value, path: &str) -> Result<f64> {
    v.pointer(path)
        .and_then(Value::as_f64)
        .ok_or_else(|| anyhow!("recording: {path} missing"))
}

fn b(v: &Value, path: &str) -> Result<bool> {
    v.pointer(path)
        .and_then(Value::as_bool)
        .ok_or_else(|| anyhow!("recording: {path} missing"))
}

fn approved_symbols(cfg: &ConfigV9, pside: &str) -> Result<BTreeSet<String>> {
    let universe = cfg
        .side(pside)?
        .get("universe")
        .ok_or_else(|| anyhow!("bot.{pside}.universe missing"))?;
    let coins = |key: &str| -> Vec<String> {
        universe
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|c| format!("{c}/USDT:USDT"))
            .collect()
    };
    let ignored: BTreeSet<String> = coins("ignored_coins").into_iter().collect();
    Ok(coins("approved_coins")
        .into_iter()
        .filter(|s| !ignored.contains(s))
        .collect())
}

fn side_state(rec: &Value, sym: &Value, pside: &str, idx: u64) -> Result<SideState> {
    let s = sym
        .get(pside)
        .ok_or_else(|| anyhow!("recording: no {pside}"))?;
    let incumbents = rec
        .pointer(&format!("/forager_hysteresis/incumbent_{pside}"))
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("recording: no incumbent_{pside}"))?;
    Ok(SideState {
        mode: s.get("mode").and_then(Value::as_str).map(str::to_string),
        prepared_mode: s.get("mode").and_then(Value::as_str).map(str::to_string),
        size: f(s, "/position/size")?,
        price: f(s, "/position/price")?,
        trailing: s.get("trailing").cloned().unwrap_or(Value::Null),
        trailing_available: b(s, "/trailing_available")?,
        last_increase_fill_timestamp_ms: s
            .get("last_increase_fill_timestamp_ms")
            .and_then(Value::as_i64),
        resting_entry: incumbents.iter().any(|i| i.as_u64() == Some(idx)),
    })
}

fn exchange_spec(sym: &Value) -> Result<ExchangeSpec> {
    let e = |k: &str| f(sym, &format!("/exchange/{k}"));
    Ok(ExchangeSpec {
        qty_step: e("qty_step")?,
        price_step: e("price_step")?,
        min_qty: e("min_qty")?,
        min_cost: e("min_cost")?,
        c_mult: e("c_mult")?,
        maker_fee_fraction: e("maker_fee_fraction")?,
        taker_fee_fraction: e("taker_fee_fraction")?,
    })
}

fn is_log_range(path: &str) -> bool {
    path.contains("/log_range/")
}

fn diff(
    path: &str,
    want: &Value,
    got: &Value,
    out: &mut Vec<(String, String)>,
    leaves: &mut usize,
) {
    match (want, got) {
        (Value::Object(a), Value::Object(b)) => {
            for k in a.keys().chain(b.keys().filter(|k| !a.contains_key(*k))) {
                let p = format!("{path}/{k}");
                match (a.get(k), b.get(k)) {
                    (Some(x), Some(y)) => diff(&p, x, y, out, leaves),
                    (x, y) => out.push((p, format!("recorded={x:?} rebuilt={y:?}"))),
                }
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                diff(&format!("{path}/{i}"), x, y, out, leaves);
            }
        }
        (Value::Number(x), Value::Number(y)) if is_log_range(path) && x.is_f64() && y.is_f64() => {
            *leaves += 1;
            let (x, y) = (
                x.as_f64().unwrap_or(f64::NAN),
                y.as_f64().unwrap_or(f64::NAN),
            );
            if (x - y).abs() > LOG_RANGE_REL_TOLERANCE * x.abs() {
                out.push((path.into(), format!("recorded={x:?} rebuilt={y:?}")));
            }
        }
        _ if want == got => *leaves += 1,
        _ => out.push((path.into(), format!("recorded={want} rebuilt={got}"))),
    }
}

/// `/symbols/3/emas/m1/close/0/1` -> `symbols/*/emas/m1/close/*/1`.
fn path_class(path: &str) -> String {
    path.split('/')
        .map(|p| if p.parse::<usize>().is_ok() { "*" } else { p })
        .collect::<Vec<_>>()
        .join("/")
}

fn main() -> Result<()> {
    let args = Args::parse();
    let manifest = read_json(&args.recordings.join("MANIFEST.json"))?;
    let mut config = read_json(&args.config)?;
    if let Some(o) = manifest.get("config_overrides").and_then(Value::as_object) {
        for (k, v) in o {
            set_dotted(&mut config, k, v.clone())?;
        }
    }
    let mut cfg = ConfigV9::new(config)?;
    let candles = replay_candles(&read_json(&args.scenario)?)?;
    let known: BTreeSet<String> = candles.keys().cloned().collect();
    cfg.resolve_coin_overrides(|coin| {
        let s = format!("{coin}/USDT:USDT");
        known.contains(&s).then_some(s)
    })?;
    let fetches_path = args.recordings.join("h1_fetches.json");
    let fetches = if fetches_path.exists() {
        read_json(&fetches_path)?
    } else {
        Value::Object(Default::default())
    };
    let approved = [
        approved_symbols(&cfg, "long")?,
        approved_symbols(&cfg, "short")?,
    ];

    let mut files: Vec<PathBuf> = std::fs::read_dir(&args.recordings)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.to_string_lossy().ends_with(".in.json"))
        .collect();
    files.sort();
    let mut builder = InputBuilder::new();
    let mut by_class: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let (mut compared, mut bad_files, mut leaves) = (0usize, 0usize, 0usize);
    for path in &files {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let wall_ms: u64 = name
            .split('_')
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| anyhow!("{name}: stem is not wall-ms"))?;
        let rec = read_json(path)?;
        let now = rec
            .get("timestamp_ms")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("{name}: no timestamp_ms"))?;
        let end_m1 = now / ONE_MIN_MS * ONE_MIN_MS - ONE_MIN_MS;
        let end_h1 = now / ONE_HOUR_MS * ONE_HOUR_MS - ONE_HOUR_MS;
        let rec_symbols = rec
            .get("symbols")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("{name}: no symbols"))?;
        let mut windows = Vec::new();
        for sym in rec_symbols {
            let symbol = sym
                .get("symbol")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("{name}: symbol without name"))?;
            let rows = candles
                .get(symbol)
                .ok_or_else(|| anyhow!("{symbol}: not in the scenario"))?;
            let m1 = &rows[..rows.partition_point(|r| r.ts <= end_m1)];
            let start = h1_start(&fetches, symbol, wall_ms);
            let lo = m1.partition_point(|r| r.ts < start);
            let hi = rows.partition_point(|r| r.ts < end_h1 + ONE_HOUR_MS);
            windows.push((m1, aggregate_1h(&rows[lo..hi.max(lo)])));
        }
        let mut symbols = Vec::new();
        for (i, (sym, (m1, h1))) in rec_symbols.iter().zip(&windows).enumerate() {
            let idx = i as u64;
            let strategy_emas_empty = sym
                .pointer("/emas/m1/close")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty);
            let tradable = b(sym, "/tradable")?;
            let bid = f(sym, "/order_book/bid")?;
            symbols.push(SymbolState {
                symbol: sym["symbol"].as_str().unwrap_or_default().to_string(),
                inception_timestamp_ms: sym.get("inception_timestamp_ms").and_then(Value::as_i64),
                bid,
                ask: f(sym, "/order_book/ask")?,
                last_price: bid,
                exchange: exchange_spec(sym)?,
                active: true,
                exchange_cooldown_blocked: false,
                ema_unavailable: !tradable && strategy_emas_empty,
                allow_missing_strategy_inputs: b(sym, "/allow_missing_strategy_inputs")?,
                m1,
                h1,
                ranking_max_age_ms: 0,
                long: side_state(&rec, sym, "long", idx)?,
                short: side_state(&rec, sym, "short", idx)?,
            });
        }
        let memory_exposed = b(&rec, "/global/auto_unstuck_allowed")?;
        let account = AccountState {
            timestamp_ms: now as i64,
            balance: f(&rec, "/balance")?,
            balance_raw: f(&rec, "/balance_raw")?,
            forager_ranking_ready: [
                b(&rec, "/forager_ranking_ready/long")?,
                b(&rec, "/forager_ranking_ready/short")?,
            ],
            realized_pnl_drawdown: memory_exposed
                .then(|| f(&rec, "/global/realized_pnl_drawdown"))
                .transpose()?,
            auto_unstuck_configured: memory_exposed,
            exchange_hedge_mode: true,
            approved: approved.clone(),
            prepared_symbols: symbols.len(),
        };
        builder.clear_caches();
        let got = builder.build(&cfg, &account, &symbols)?;
        let mut mismatches = Vec::new();
        diff("", &rec, &got, &mut mismatches, &mut leaves);
        for sym in rec_symbols {
            let symbol = sym["symbol"].as_str().unwrap_or_default();
            if sym["allow_missing_strategy_inputs"] == true
                && !builder.missing_required().contains_key(symbol)
            {
                mismatches.push((
                    format!("/missing_required/{symbol}"),
                    "recording allows missing inputs, rebuilt bundle is complete".into(),
                ));
            }
        }
        for (symbol, missing) in builder.missing_required() {
            let allowed = rec_symbols.iter().any(|s| {
                s["symbol"] == symbol.as_str() && s["allow_missing_strategy_inputs"] == true
            });
            if !allowed {
                mismatches.push((
                    format!("/missing_required/{symbol}"),
                    format!("rebuilt bundle lacks {missing:?}, recording does not allow it"),
                ));
            }
        }
        compared += 1;
        if !mismatches.is_empty() {
            bad_files += 1;
        }
        for (p, m) in mismatches {
            by_class
                .entry(path_class(&p))
                .or_default()
                .push(format!("{name} {p}: {m}"));
        }
    }
    if compared == 0 {
        bail!("{}: no *.in.json recordings", args.recordings.display());
    }
    for (class, lines) in &by_class {
        println!("MISMATCH {class}: {}", lines.len());
        let n = if args.verbose { lines.len() } else { 3 };
        for l in lines.iter().take(n) {
            println!("    {l}");
        }
    }
    println!(
        "files={compared} values={leaves} ok={} mismatching={bad_files}",
        compared - bad_files
    );
    if bad_files > 0 {
        std::process::exit(1);
    }
    Ok(())
}
