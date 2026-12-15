//! `pbtb-lab`: factor-research tools over the engine's 1h store.
//!
//! `labels` writes the TM-lite label panel (spec: the factor lab's
//! `specs/tm_lite_v1.md`) with the tradable-pool rank, the bear-day flag and
//! the research split of every coin-day. `factors` writes the batch-1 coin
//! factors (the factor lab's `prereg/batch1.md`) of every coin-day or, with
//! `--set batch3`, the 40 Alpha158 features of `prereg/batch3.md` on daily bars,
//! `--set batch4` the derivatives state of `prereg/batch4.md`, `--set batch5`
//! the coin's own past stuck rate of `prereg/batch5.md`.

mod alpha;
mod calendar;
mod deriv;
mod factors;
mod panel;
mod tm;

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use engine_data::{InstrumentMeta, NpyDir};
use rayon::prelude::*;
use serde_json::{Value, json};

use crate::panel::{DAY_MS, Series};

#[derive(Parser)]
#[command(name = "pbtb-lab", about = "Factor-research tools")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Write the TM-lite label panel.
    Labels {
        /// The 1h store (`<SYMBOL>.npy`).
        #[arg(long)]
        store: PathBuf,
        #[arg(long)]
        instruments: PathBuf,
        /// passivbot v9 config whose `bot.long` is labelled.
        #[arg(long)]
        config: PathBuf,
        /// Scale from the 1h short-span log range to the 1m log range.
        #[arg(long, default_value_t = 0.16)]
        kappa: f64,
        /// Label horizon in 1h bars from the start day.
        #[arg(long, default_value_t = panel::HORIZON)]
        horizon_bars: usize,
        /// `date,close` CSV of BTC daily closes before the store starts, so
        /// the 200-day SMA is warm from the first day.
        #[arg(long)]
        btc_warmup: Option<PathBuf>,
        #[arg(long, default_value = "2021-11-01")]
        start: String,
        /// Last start day; default: the last day with a full horizon.
        #[arg(long)]
        end: Option<String>,
        /// Only these symbols (comma separated), for checks.
        #[arg(long)]
        symbols: Option<String>,
        /// Commit the binary was built from, recorded in meta.json.
        #[arg(long, default_value = "unknown")]
        code_sha: String,
        #[arg(long)]
        out: PathBuf,
    },
    /// Write a coin factor panel: `batch1` (F01..F37 on 1h bars), `batch3`
    /// (40 Alpha158 features on daily bars), `batch4` (derivatives state) or
    /// `batch5` (own past stuck rate).
    Factors {
        #[arg(long)]
        store: PathBuf,
        #[arg(long)]
        instruments: PathBuf,
        /// passivbot v9 config whose entry EMAs `ema_gap` uses (batch1 only).
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = FactorSet::Batch1)]
        set: FactorSet,
        /// Batch4: tidy Binance tables, `<dir>/<dataset>/<BINANCE SYMBOL>.parquet`.
        #[arg(long)]
        binance: Option<PathBuf>,
        /// Batch4: JSON object Bybit symbol -> Binance symbol (frozen map).
        #[arg(long)]
        binance_map: Option<PathBuf>,
        /// Batch4 / batch5: label panel (`ownl2_84` reads `L2_pnl`,
        /// `own_stuck_*` read `L1_stuck` of past start days).
        #[arg(long)]
        labels: Option<PathBuf>,
        #[arg(long, default_value = "2021-11-01")]
        start: String,
        #[arg(long)]
        end: Option<String>,
        #[arg(long)]
        symbols: Option<String>,
        #[arg(long, default_value = "unknown")]
        code_sha: String,
        #[arg(long)]
        out: PathBuf,
    },
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum FactorSet {
    Batch1,
    Batch3,
    Batch4,
    Batch5,
}

fn parse_day(s: &str) -> Result<i64> {
    let p: Vec<i64> = s
        .split('-')
        .map(|x| x.parse::<i64>())
        .collect::<Result<_, _>>()
        .with_context(|| format!("bad date {s}"))?;
    if p.len() != 3 {
        bail!("bad date {s}");
    }
    let (y, m, d) = (p[0], p[1], p[2]);
    // Civil date to days since 1970-01-01 (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Ok((era * 146_097 + doe - 719_468) * DAY_MS)
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Labels {
            store,
            instruments,
            config,
            kappa,
            horizon_bars,
            btc_warmup,
            start,
            end,
            symbols,
            code_sha,
            out,
        } => labels(
            store,
            instruments,
            config,
            kappa,
            horizon_bars,
            btc_warmup,
            &start,
            end.as_deref(),
            symbols,
            &code_sha,
            out,
        ),
        Cmd::Factors {
            store,
            instruments,
            config,
            set,
            binance,
            binance_map,
            labels,
            start,
            end,
            symbols,
            code_sha,
            out,
        } => match set {
            FactorSet::Batch1 => factor_panel(
                store,
                instruments,
                config.context("--config is required for --set batch1")?,
                &start,
                end.as_deref(),
                symbols,
                &code_sha,
                out,
            ),
            FactorSet::Batch3 => alpha_panel(
                &store,
                &instruments,
                &start,
                end.as_deref(),
                symbols,
                &code_sha,
                out,
            ),
            FactorSet::Batch4 => deriv_panel(
                &store,
                &instruments,
                &binance.context("--binance is required for --set batch4")?,
                &binance_map.context("--binance-map is required for --set batch4")?,
                &labels.context("--labels is required for --set batch4")?,
                &start,
                end.as_deref(),
                symbols,
                &code_sha,
                out,
            ),
            FactorSet::Batch5 => own_stuck_panel(
                &store,
                &instruments,
                &labels.context("--labels is required for --set batch5")?,
                &start,
                end.as_deref(),
                symbols,
                &code_sha,
                out,
            ),
        },
    }
}

/// Past labels of the label panel by symbol and start day number.
struct OwnLabels {
    /// Valid finite `L2_pnl`.
    l2: HashMap<String, BTreeMap<i64, f64>>,
    /// `L1_stuck` as 0 / 1 on valid rows.
    stuck: HashMap<String, BTreeMap<i64, f64>>,
    /// The panel's `meta.json`.
    meta: Value,
}

/// Reads the label panel for the own-label factors. The panel's horizon must
/// be at most 7 days: they read start days up to `t - 7`, so a longer label
/// would end after `t`.
fn own_labels(dir: &Path) -> Result<OwnLabels> {
    use arrow_array::Array;
    use arrow_array::cast::AsArray;
    use arrow_array::types::{Date32Type, Float64Type};
    use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
    let meta: Value = serde_json::from_str(
        &fs::read_to_string(dir.join("meta.json"))
            .with_context(|| format!("{}: meta.json", dir.display()))?,
    )?;
    let horizon = meta["horizon_bars"]
        .as_u64()
        .with_context(|| format!("{}: meta.json has no horizon_bars", dir.display()))?;
    if horizon > 7 * 24 {
        bail!("label horizon {horizon} bars exceeds the 7-day lag of the own-label factors");
    }
    let mut l2_out: HashMap<String, BTreeMap<i64, f64>> = HashMap::new();
    let mut stuck_out: HashMap<String, BTreeMap<i64, f64>> = HashMap::new();
    let mut paths: Vec<PathBuf> = fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "parquet"))
        .collect();
    paths.sort();
    for p in paths {
        let r = ParquetRecordBatchReaderBuilder::try_new(fs::File::open(&p)?)?.build()?;
        for b in r {
            let b = b?;
            let col = |n: &str| {
                b.column_by_name(n)
                    .with_context(|| format!("{}: {n}", p.display()))
            };
            let date = col("date")?.as_primitive::<Date32Type>().clone();
            let sym = col("symbol")?.as_string::<i32>().clone();
            let valid = col("valid")?.as_boolean().clone();
            let l2 = col("L2_pnl")?.as_primitive::<Float64Type>().clone();
            let stuck = col("L1_stuck")?.as_boolean().clone();
            for i in 0..b.num_rows() {
                if !(valid.is_valid(i) && valid.value(i)) {
                    continue;
                }
                let day = date.value(i) as i64;
                if l2.is_valid(i) && l2.value(i).is_finite() {
                    l2_out
                        .entry(sym.value(i).to_string())
                        .or_default()
                        .insert(day, l2.value(i));
                }
                if stuck.is_valid(i) {
                    stuck_out
                        .entry(sym.value(i).to_string())
                        .or_default()
                        .insert(day, if stuck.value(i) { 1.0 } else { 0.0 });
                }
            }
        }
    }
    Ok(OwnLabels {
        l2: l2_out,
        stuck: stuck_out,
        meta,
    })
}

/// Batch-4 panel: one row per (day, Bybit coin) whose day `t - 1` lies in
/// the coin's daily range; F01..F19 NaN for a coin without a Binance map.
#[allow(clippy::too_many_arguments)]
fn deriv_panel(
    store: &Path,
    instruments: &Path,
    binance: &Path,
    binance_map: &Path,
    labels: &Path,
    start: &str,
    end: Option<&str>,
    symbols: Option<String>,
    code_sha: &str,
    out: PathBuf,
) -> Result<()> {
    let t0 = Instant::now();
    let map_text = fs::read_to_string(binance_map)?;
    let map: BTreeMap<String, String> = serde_json::from_str(&map_text)?;
    let (_, series) = load_series(store, instruments, symbols.as_ref())?;
    let OwnLabels {
        l2,
        meta: label_meta,
        ..
    } = own_labels(labels)?;
    let first_day = parse_day(start)?;
    let last_ts = series
        .iter()
        .filter_map(|s| s.ts.last().copied())
        .max()
        .context("no data")?;
    let last_day = match end {
        Some(e) => parse_day(e)?,
        None => (last_ts + 3_600_000).div_euclid(DAY_MS) * DAY_MS,
    };
    let empty = BTreeMap::new();
    let rows: Vec<(i64, String, [f64; 18])> = series
        .par_iter()
        .map(|s| -> Result<Vec<(i64, String, [f64; 18])>> {
            let daily = alpha::Daily::new(s);
            let agg = match map.get(&s.symbol) {
                Some(b) => Some(deriv::Agg::load(binance, b)?),
                None => None,
            };
            let own = l2.get(&s.symbol).unwrap_or(&empty);
            let mut v = Vec::new();
            let mut day = first_day;
            while day <= last_day {
                if let Some(close) = daily.close_before(day) {
                    let t = day / DAY_MS;
                    let mut f = [f64::NAN; 18];
                    if let Some(a) = &agg {
                        f[..17].copy_from_slice(&deriv::compute_market(a, t, close));
                    }
                    f[17] = deriv::own_l2(own, t);
                    v.push((day, s.symbol.clone(), f));
                }
                day += DAY_MS;
            }
            Ok(v)
        })
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect();
    let counts = panel::write_factors(&out, &rows, &deriv::NAMES)?;
    let meta_out = json!({
        "spec": "batch4 derivatives state (prereg/batch4.md sections 2-3)",
        "code_sha": code_sha,
        "binance_map_sha256": sha256_hex(map_text.as_bytes()),
        "mapped_symbols": map.len(),
        "labels": {
            "dir": labels.display().to_string(),
            "horizon_bars": label_meta["horizon_bars"],
            "code_sha": label_meta["code_sha"],
            "config_sha256": label_meta["config_sha256"],
        },
        "first_day": start,
        "last_day_ms": last_day,
        "symbols": series.len(),
        "rows_per_year": counts,
        "factors": deriv::NAMES.to_vec(),
    });
    fs::write(
        out.join("meta.json"),
        serde_json::to_string_pretty(&meta_out)?,
    )?;
    eprintln!("{} rows in {:.1}s", rows.len(), t0.elapsed().as_secs_f64());
    Ok(())
}

/// Batch-5 panel: `own_stuck_28` and `own_stuck_84` on the batch-4 row set
/// (every day whose day `t - 1` lies in the coin's daily range).
#[allow(clippy::too_many_arguments)]
fn own_stuck_panel(
    store: &Path,
    instruments: &Path,
    labels: &Path,
    start: &str,
    end: Option<&str>,
    symbols: Option<String>,
    code_sha: &str,
    out: PathBuf,
) -> Result<()> {
    let t0 = Instant::now();
    let (_, series) = load_series(store, instruments, symbols.as_ref())?;
    let OwnLabels {
        stuck,
        meta: label_meta,
        ..
    } = own_labels(labels)?;
    let first_day = parse_day(start)?;
    let last_ts = series
        .iter()
        .filter_map(|s| s.ts.last().copied())
        .max()
        .context("no data")?;
    let last_day = match end {
        Some(e) => parse_day(e)?,
        None => (last_ts + 3_600_000).div_euclid(DAY_MS) * DAY_MS,
    };
    let empty = BTreeMap::new();
    let rows: Vec<(i64, String, [f64; 2])> = series
        .par_iter()
        .flat_map_iter(|s| {
            let daily = alpha::Daily::new(s);
            let own = stuck.get(&s.symbol).unwrap_or(&empty);
            let mut v = Vec::new();
            let mut day = first_day;
            while day <= last_day {
                if daily.close_before(day).is_some() {
                    v.push((
                        day,
                        s.symbol.clone(),
                        deriv::own_stuck_pair(own, day / DAY_MS),
                    ));
                }
                day += DAY_MS;
            }
            v
        })
        .collect();
    let counts = panel::write_factors(&out, &rows, &deriv::OWN_STUCK_NAMES)?;
    let meta_out = json!({
        "spec": "batch5 own stuck rate F09, F10 (prereg/batch5.md section 2)",
        "code_sha": code_sha,
        "labels": {
            "dir": labels.display().to_string(),
            "horizon_bars": label_meta["horizon_bars"],
            "code_sha": label_meta["code_sha"],
            "config_sha256": label_meta["config_sha256"],
        },
        "first_day": start,
        "last_day_ms": last_day,
        "symbols": series.len(),
        "rows_per_year": counts,
        "factors": deriv::OWN_STUCK_NAMES.to_vec(),
    });
    fs::write(
        out.join("meta.json"),
        serde_json::to_string_pretty(&meta_out)?,
    )?;
    eprintln!("{} rows in {:.1}s", rows.len(), t0.elapsed().as_secs_f64());
    Ok(())
}

/// Batch-3 panel: one row per (day, coin) whose day `t - 1` lies in the
/// coin's daily range, NaN where a factor's window is incomplete.
fn alpha_panel(
    store: &Path,
    instruments: &Path,
    start: &str,
    end: Option<&str>,
    symbols: Option<String>,
    code_sha: &str,
    out: PathBuf,
) -> Result<()> {
    let t0 = Instant::now();
    let (_, series) = load_series(store, instruments, symbols.as_ref())?;
    let first_day = parse_day(start)?;
    let last_ts = series
        .iter()
        .filter_map(|s| s.ts.last().copied())
        .max()
        .context("no data")?;
    let last_day = match end {
        Some(e) => parse_day(e)?,
        None => (last_ts + 3_600_000).div_euclid(DAY_MS) * DAY_MS,
    };
    let rows: Vec<(i64, String, [f64; 40])> = series
        .par_iter()
        .flat_map_iter(|s| {
            let d = alpha::Daily::new(s);
            let mut v = Vec::new();
            let mut day = first_day;
            while day <= last_day {
                if let Some(f) = alpha::compute(&d, day) {
                    v.push((day, s.symbol.clone(), f));
                }
                day += DAY_MS;
            }
            v
        })
        .collect();
    let counts = panel::write_factors(&out, &rows, &alpha::NAMES)?;
    let meta_out = json!({
        "spec": "batch3 Alpha158 F01..F40 (prereg/batch3.md section 3)",
        "code_sha": code_sha,
        "first_day": start,
        "last_day_ms": last_day,
        "symbols": series.len(),
        "rows_per_year": counts,
        "factors": alpha::NAMES.to_vec(),
    });
    fs::write(
        out.join("meta.json"),
        serde_json::to_string_pretty(&meta_out)?,
    )?;
    eprintln!("{} rows in {:.1}s", rows.len(), t0.elapsed().as_secs_f64());
    Ok(())
}

fn load_series(
    store: &Path,
    instruments: &Path,
    symbols: Option<&String>,
) -> Result<(NpyDir, Vec<Series>)> {
    let meta = InstrumentMeta::load(instruments)?;
    let dir = NpyDir::new(store, meta.clone());
    let stored = dir.stored()?;
    let mut syms: Vec<String> = meta
        .usdt_perps()
        .into_iter()
        .filter(|s| stored.contains(s))
        .collect();
    if let Some(only) = symbols {
        let only: Vec<&str> = only.split(',').collect();
        syms.retain(|s| only.contains(&s.as_str()));
    }
    let series: Vec<Series> = syms
        .par_iter()
        .map(|s| -> Result<Series> {
            let rows = dir.rows(s)?;
            Ok(Series::from_rows(
                s,
                &rows,
                meta.launch_ms(s),
                meta.delivery_ms(s),
            ))
        })
        .collect::<Result<_>>()?;
    Ok((dir, series))
}

#[allow(clippy::too_many_arguments)]
fn factor_panel(
    store: PathBuf,
    instruments: PathBuf,
    config: PathBuf,
    start: &str,
    end: Option<&str>,
    symbols: Option<String>,
    code_sha: &str,
    out: PathBuf,
) -> Result<()> {
    let t0 = Instant::now();
    let cfg: Value = serde_json::from_str(&fs::read_to_string(&config)?)?;
    let params = tm::Params::from_v9_config(&cfg, 0.0)?;
    let (dir, mut series) = load_series(&store, &instruments, symbols.as_ref())?;
    // BETA factors regress on BTCUSDT even when it is not among `--symbols`.
    let btc = match series.iter().position(|s| s.symbol == "BTCUSDT") {
        Some(i) => Some(series.swap_remove(i)),
        None => dir
            .rows("BTCUSDT")
            .ok()
            .map(|r| Series::from_rows("BTCUSDT", &r, 0, 0)),
    };
    let include_btc = symbols
        .as_ref()
        .is_none_or(|s| s.split(',').any(|x| x == "BTCUSDT"));
    let first_day = parse_day(start)?;
    let last_ts = series
        .iter()
        .chain(btc.iter())
        .filter_map(|s| s.ts.last().copied())
        .max()
        .context("no data")?;
    let last_day = match end {
        Some(e) => parse_day(e)?,
        None => (last_ts + 3_600_000).div_euclid(DAY_MS) * DAY_MS,
    };
    let mut all: Vec<&Series> = series.iter().collect();
    if include_btc && let Some(b) = &btc {
        all.push(b);
    }
    let rows: Vec<(i64, String, [f64; 37])> = all
        .par_iter()
        .flat_map_iter(|s| {
            let ind = tm::Indicators::new(&s.bars, &params);
            let mut v = Vec::new();
            let mut day = first_day;
            while day <= last_day {
                if let Some(f) = factors::compute(s, &ind, btc.as_ref(), day) {
                    v.push((day, s.symbol.clone(), f));
                }
                day += DAY_MS;
            }
            v
        })
        .collect();
    let counts = panel::write_factors(&out, &rows, &factors::NAMES)?;
    let meta_out = json!({
        "spec": "batch1 F01..F37",
        "config": config.display().to_string(),
        "code_sha": code_sha,
        "first_day": start,
        "last_day_ms": last_day,
        "symbols": all.len(),
        "rows_per_year": counts,
        "factors": factors::NAMES.to_vec(),
    });
    fs::write(
        out.join("meta.json"),
        serde_json::to_string_pretty(&meta_out)?,
    )?;
    eprintln!("{} rows in {:.1}s", rows.len(), t0.elapsed().as_secs_f64());
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn labels(
    store: PathBuf,
    instruments: PathBuf,
    config: PathBuf,
    kappa: f64,
    horizon_bars: usize,
    btc_warmup: Option<PathBuf>,
    start: &str,
    end: Option<&str>,
    symbols: Option<String>,
    code_sha: &str,
    out: PathBuf,
) -> Result<()> {
    let t0 = Instant::now();
    let cfg_text = fs::read_to_string(&config)?;
    let cfg: Value = serde_json::from_str(&cfg_text)?;
    let params = tm::Params::from_v9_config(&cfg, kappa)?;
    let (dir, series) = load_series(&store, &instruments, symbols.as_ref())?;
    eprintln!(
        "loaded {} series in {:.1}s",
        series.len(),
        t0.elapsed().as_secs_f64()
    );

    let last_ts = series
        .iter()
        .filter_map(|s| s.ts.last().copied())
        .max()
        .context("no data")?;
    let first_day = parse_day(start)?;
    if horizon_bars == 0 {
        bail!("--horizon-bars must be at least 1");
    }
    // Whole days the label window spans: the split purge and the default
    // last start day both use it.
    let purge_days = (horizon_bars as i64 * panel::HOUR_MS + DAY_MS - 1).div_euclid(DAY_MS);
    let last_day = match end {
        Some(e) => parse_day(e)?,
        None => (last_ts + 3_600_000).div_euclid(DAY_MS) * DAY_MS - purge_days * DAY_MS,
    };

    let bear = bear_calendar(&dir, btc_warmup.as_ref())?;
    let rows = panel::build(&series, &params, horizon_bars, first_day, last_day);
    let ranks = panel::pool_ranks(&rows);
    eprintln!("{} rows in {:.1}s", rows.len(), t0.elapsed().as_secs_f64());
    let counts = panel::write(&out, &rows, &ranks, &bear, purge_days)?;

    let n_bear = bear.values().filter(|&&b| b).count();
    let meta_out = json!({
        "spec": "tm_lite_v1",
        "config": config.display().to_string(),
        "config_sha256": sha256_hex(cfg_text.as_bytes()),
        "code_sha": code_sha,
        "kappa": kappa,
        "w": params.w,
        "maker_fee": params.maker_fee,
        "taker_fee": params.taker_fee,
        "horizon_bars": horizon_bars,
        "purge_days": purge_days,
        "pool_size": panel::POOL_SIZE,
        "first_day": start,
        "last_day_ms": last_day,
        "symbols": series.len(),
        "rows_per_year": counts,
        "bear_days": n_bear,
        "calendar_days": bear.len(),
    });
    fs::write(
        out.join("meta.json"),
        serde_json::to_string_pretty(&meta_out)?,
    )?;
    println!("{}", serde_json::to_string_pretty(&meta_out)?);
    Ok(())
}

/// BTC daily closes: the store's BTCUSDT (close of the 23:00 bar), with the
/// warm-up CSV filling days before it.
fn bear_calendar(dir: &NpyDir, warmup: Option<&PathBuf>) -> Result<BTreeMap<i64, bool>> {
    let mut closes: BTreeMap<i64, f64> = BTreeMap::new();
    if let Some(p) = warmup {
        for line in fs::read_to_string(p)?.lines().skip(1) {
            let mut it = line.split(',');
            if let (Some(d), Some(c)) = (it.next(), it.next()) {
                closes.insert(parse_day(d.trim())?, c.trim().parse()?);
            }
        }
    }
    // The dense series carries the last close over a missing 23:00 bar.
    let btc = Series::from_rows("BTCUSDT", &dir.rows("BTCUSDT")?, 0, 0);
    for (ts, b) in btc.ts.iter().zip(&btc.bars) {
        if ts.rem_euclid(DAY_MS) == 23 * panel::HOUR_MS {
            closes.insert(ts - 23 * panel::HOUR_MS, b.c);
        }
    }
    Ok(calendar::bear_days(&closes))
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(parse_day("1970-01-01").unwrap(), 0);
        assert_eq!(parse_day("2024-07-01").unwrap(), 1_719_792_000_000);
        assert_eq!(parse_day("2026-12-16").unwrap(), 1_797_379_200_000);
    }
}
