//! `pbtb-bt`: backtests and data top-ups.
//!
//! ```text
//! pbtb-bt backtest --config C --store D --instruments J [--passivbot-root R]
//!     --start 2026-08-16 --end 2026-12-13 --balance 300 --balance 1000 --out O
//! pbtb-bt fill --store D --instruments J [--passivbot-root R] [--symbols A,B]
//!     --start 2021-11-01 [--end now]
//! pbtb-bt fill-1m --minutes M [--passivbot-root R] --need O/1000/missing_1m.csv
//! pbtb-bt fill-funding --funding F --instruments J [--symbols A,B] --start 2021-11-01
//! pbtb-bt fetch-risk-limits --out risk_limits.json
//! pbtb-bt report --runs runs.csv.gz [--runs B.csv] --labels regime_labels.csv
//!     [--horizons 30,90,180] [--pair A,B] [--json]
//! pbtb-bt regime-labels --store D --instruments J --start 2022-01-03 --end 2026-12-21
//!     --out regime_labels.csv
//! ```
//! `report` and `regime-labels` follow `docs/FIRST_PASSAGE.md`: each runs
//! file needs its meta file (`<name>.meta.json` beside it, else
//! `meta.json` in its directory, or `--meta`); files whose definitions
//! differ are never pooled into one table.
//! `backtest --funding F` pays funding from the store that `fill-funding`
//! keeps and lists traded symbols the store has no rates for as
//! `missing_funding` in `summary.json`; `--risk-limits P` gives each instrument Bybit's maintenance-margin
//! tiers (today's table, applied to the whole run). Without them a run pays
//! no funding and keeps `maintenance_margin_rate` of the notional.
//! `--passivbot-root` layers a passivbot checkout's 1m caches under the
//! engine's 1h store: hours the store lacks are read from passivbot, and
//! `fill` downloads only hours neither has.
//!
//! `backtest --minutes M` matches held symbols on 1m candles from the 1m
//! store and lists the symbol-hours it lacked in `missing_1m.csv`; `fill-1m`
//! fetches exactly those (passivbot's caches first). Alternate the two until
//! nothing is missing: a refined run can trade hours the previous one did not.
//!
//! `backtest --seeds 1-200` reruns a config with `entry.sessions` once per
//! seed; each run writes to `<out>/<balance>/seed<k>`, so `fill-1m` takes
//! every seed's `missing_1m.csv` as its own `--need`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use engine_backtest::{BacktestData, Report, SimParams, run_with};
use engine_core::domain::market::{DAY_MS, Ms};
use engine_core::domain::strategy::StrategyConfig;
use engine_core::ports::{HourlySource, IntrabarSource};
use engine_core::usecase::first_passage::{
    LABEL_LOOKBACK_DAYS, daily_closes, labels_csv, mondays, regime_labels,
};
use engine_data::{
    BybitKlines, FundingStore, MinuteStore, PassivbotCache, fetch_risk_limits, fill_funding,
    fill_minutes, fill_missing, load_bars, load_risk_limits, now_ms, parse_time,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

mod fp_run;
mod fp_serve;
mod report;
mod triggers;

#[derive(Parser)]
#[command(
    name = "pbtb-bt",
    about = "Backtests and data top-ups for the pbtb engine"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(clap::Args)]
struct DataArgs {
    /// The engine's 1h store: `<SYMBOL>.npy` rows `[ts, o, h, l, c, volume, turnover]`.
    #[arg(long)]
    store: PathBuf,
    /// Bybit instruments-info rows; also decides which passivbot directory is which symbol.
    #[arg(long)]
    instruments: PathBuf,
    /// A passivbot checkout whose 1m caches back the store.
    #[arg(long)]
    passivbot_root: Option<PathBuf>,
    /// Comma-separated subset of symbols.
    #[arg(long, value_delimiter = ',')]
    symbols: Vec<String>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run one config at one or more starting balances, in parallel.
    Backtest {
        #[arg(long)]
        config: PathBuf,
        #[command(flatten)]
        data: DataArgs,
        /// `YYYY-MM-DD` (UTC) or epoch ms.
        #[arg(long)]
        start: String,
        #[arg(long)]
        end: String,
        #[arg(long, required = true)]
        balance: Vec<f64>,
        #[arg(long, default_value_t = 45.0)]
        warmup_days: f64,
        /// Extra `SimParams` fields as JSON, e.g. `{"slippage": 0.0005}`, or
        /// `@<path>` to read them from a file (a replay too long for a
        /// command line).
        #[arg(long, default_value = "{}")]
        params: String,
        /// Writes `<out>/<balance>/{summary.json, equity.csv, fills.csv, missing_1m.csv}`.
        #[arg(long)]
        out: Option<PathBuf>,
        /// The engine's 1m store; held symbols are then matched minute by minute.
        #[arg(long)]
        minutes: Option<PathBuf>,
        /// Session seeds to run, e.g. `1-200` or `3,7`; each replaces
        /// `entry.sessions.seed`. Outputs go to `<out>/<balance>/seed<k>`.
        #[arg(long)]
        seeds: Option<String>,
        /// Funding store (`<SYMBOL>.csv` rows `ts,rate`) from `fill-funding`.
        #[arg(long)]
        funding: Option<PathBuf>,
        /// Risk-limit rows from `fetch-risk-limits`.
        #[arg(long)]
        risk_limits: Option<PathBuf>,
    },
    /// Download funding settlements the funding store lacks.
    #[command(name = "fill-funding")]
    FillFunding {
        #[arg(long)]
        funding: PathBuf,
        /// Bybit instruments-info rows; every USDT perpetual unless `--symbols`.
        #[arg(long)]
        instruments: PathBuf,
        #[arg(long, value_delimiter = ',')]
        symbols: Vec<String>,
        #[arg(long)]
        start: String,
        #[arg(long, default_value = "now")]
        end: String,
    },
    /// Save Bybit's current linear risk-limit table.
    #[command(name = "fetch-risk-limits")]
    FetchRiskLimits {
        #[arg(long)]
        out: PathBuf,
    },
    /// Put the symbol-hours listed in `missing_1m.csv` files into the 1m store.
    #[command(name = "fill-1m")]
    FillMinutes {
        #[arg(long)]
        minutes: PathBuf,
        /// A passivbot checkout whose 1m caches are copied before downloading.
        #[arg(long)]
        passivbot_root: Option<PathBuf>,
        /// Bybit instruments-info rows; maps passivbot directories to symbols.
        #[arg(long)]
        instruments: Option<PathBuf>,
        /// `missing_1m.csv` files (`symbol,hour_ms`) from backtests.
        #[arg(long, required = true)]
        need: Vec<PathBuf>,
    },
    /// One config over many starts and seeds, as fp1 run records
    /// (`<out>/runs.csv`, `<out>/meta.json`).
    #[command(name = "fp-run")]
    FpRun {
        #[arg(long)]
        config: PathBuf,
        #[command(flatten)]
        data: DataArgs,
        /// The engine's 1m store; hours it lacks are resolved on the 1h bar
        /// and make the record provisional.
        #[arg(long)]
        minutes: PathBuf,
        /// `FROM..TO` (every Monday 00:00 UTC between) or a comma list.
        #[arg(long)]
        starts: String,
        #[arg(long, default_value = "0")]
        seeds: String,
        #[arg(long, default_value_t = 180)]
        horizon_days: i64,
        #[arg(long, default_value_t = 100.0)]
        capital: f64,
        #[arg(long, default_value_t = 45)]
        warmup_days: i64,
        /// Extra `SimParams` fields as JSON or `@<path>`; `max_leverage` is
        /// required. `maintenance_margin_rate` defaults to 0.02 here.
        #[arg(long)]
        params: String,
        /// The symbol of a single-coin run, else a universe name.
        #[arg(long)]
        coins: String,
        /// Defaults to the config's name.
        #[arg(long)]
        variant: Option<String>,
        #[arg(long, default_value = "mondays")]
        sample: String,
        #[arg(long)]
        funding: Option<PathBuf>,
        #[arg(long)]
        risk_limits: Option<PathBuf>,
        /// `triggers.csv` (`.gz` allowed) for an `entry.spike` config, with
        /// `triggers.meta.json` beside it (FIRST_PASSAGE section 9).
        #[arg(long)]
        triggers: Option<PathBuf>,
        #[arg(long)]
        out: PathBuf,
        /// Also write every run's fills to `<dir>/<start_ms>_<seed>.csv`.
        #[arg(long)]
        fills: Option<PathBuf>,
    },
    /// The resident first-passage scorer: trials as JSONL on stdin,
    /// objectives on stdout (FIRST_PASSAGE section 10).
    #[command(name = "fp-serve")]
    FpServe {
        #[arg(long)]
        spec: PathBuf,
    },
    /// Classes, shares, intervals and pairings from fp1 run records.
    Report {
        /// `runs.csv` files (`.gz` allowed).
        #[arg(long, required = true)]
        runs: Vec<PathBuf>,
        /// Meta files, one per `--runs` in order, when not beside them.
        #[arg(long)]
        meta: Vec<PathBuf>,
        /// `regime_labels.csv`; without it only `all` cells are printed.
        #[arg(long)]
        labels: Option<PathBuf>,
        #[arg(long, value_delimiter = ',', default_value = "30,90,180")]
        horizons: Vec<u32>,
        /// Only these config ids.
        #[arg(long = "config", value_delimiter = ',')]
        configs: Vec<String>,
        /// Only these `coins` values.
        #[arg(long, value_delimiter = ',')]
        coins: Vec<String>,
        /// Paired comparison `A,B` of two config ids on each coins value
        /// they share; repeatable.
        #[arg(long)]
        pair: Vec<String>,
        /// Pool the coins of each config id into one cell (section 7).
        #[arg(long)]
        pool_coins: bool,
        #[arg(long)]
        json: bool,
        /// Seed of the bootstrap's random numbers.
        #[arg(long, default_value_t = 1)]
        boot_seed: u64,
    },
    /// Write the bull/bear label of every Monday start from BTCUSDT daily closes.
    #[command(name = "regime-labels")]
    RegimeLabels {
        #[command(flatten)]
        data: DataArgs,
        /// First and last start (`YYYY-MM-DD`); every Monday between.
        #[arg(long)]
        start: String,
        #[arg(long)]
        end: String,
        #[arg(long)]
        out: PathBuf,
    },
    /// Download the hours of every USDT perpetual that no source holds.
    Fill {
        #[command(flatten)]
        data: DataArgs,
        #[arg(long)]
        start: String,
        #[arg(long, default_value = "now")]
        end: String,
    },
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Backtest {
            config,
            data,
            start,
            end,
            balance,
            warmup_days,
            params,
            out,
            minutes,
            seeds,
            funding,
            risk_limits,
        } => backtest(
            &config,
            &data,
            (parse_time(&start)?, parse_time(&end)?),
            &balance,
            warmup_days,
            &params,
            out.as_deref(),
            minutes.as_deref(),
            seeds.as_deref().map(parse_seeds).transpose()?,
            funding.as_deref(),
            risk_limits.as_deref(),
        ),
        Cmd::FillFunding {
            funding,
            instruments,
            symbols,
            start,
            end,
        } => fill_funding_cmd(
            &funding,
            &instruments,
            &symbols,
            parse_time(&start)?,
            parse_time(&end)?,
        ),
        Cmd::FetchRiskLimits { out } => {
            let rows = fetch_risk_limits(&BybitKlines::default())?;
            fs::write(&out, serde_json::to_string(&rows)?)?;
            println!("{} rows -> {}", rows.len(), out.display());
            Ok(())
        }
        Cmd::Fill { data, start, end } => fill(&data, parse_time(&start)?, parse_time(&end)?),
        Cmd::FpRun {
            config,
            data,
            minutes,
            starts,
            seeds,
            horizon_days,
            capital,
            warmup_days,
            params,
            coins,
            variant,
            sample,
            funding,
            risk_limits,
            triggers,
            out,
            fills,
        } => fp_run_cmd(&FpRunArgs {
            config: &config,
            data: &data,
            minutes: &minutes,
            starts: fp_run::parse_starts(&starts, parse_time)?,
            seeds: {
                let mut s = parse_seeds(&seeds)?;
                s.sort_unstable();
                s.dedup();
                s
            },
            horizon_days,
            capital,
            warmup_days,
            params: &params,
            coins,
            variant,
            sample,
            funding: funding.as_deref(),
            risk_limits: risk_limits.as_deref(),
            triggers: triggers.as_deref(),
            out: &out,
            fills: fills.as_deref(),
        }),
        Cmd::FpServe { spec } => fp_serve::serve(&spec),
        Cmd::Report {
            runs,
            meta,
            labels,
            horizons,
            configs,
            coins,
            pair,
            pool_coins,
            json,
            boot_seed,
        } => report::report(&report::ReportArgs {
            runs: &runs,
            metas: &meta,
            labels: labels.as_deref(),
            horizons: &horizons,
            configs: &configs,
            coins: &coins,
            pairs: &pair,
            pool_coins,
            json,
            boot_seed,
        }),
        Cmd::RegimeLabels {
            data,
            start,
            end,
            out,
        } => regime_labels_cmd(&data, parse_time(&start)?, parse_time(&end)?, &out),
        Cmd::FillMinutes {
            minutes,
            passivbot_root,
            instruments,
            need,
        } => fill_1m(
            &minutes,
            passivbot_root.as_deref(),
            instruments.as_deref(),
            &need,
        ),
    }
}

struct FpRunArgs<'a> {
    config: &'a Path,
    data: &'a DataArgs,
    minutes: &'a Path,
    starts: Vec<Ms>,
    seeds: Vec<u64>,
    horizon_days: i64,
    capital: f64,
    warmup_days: i64,
    params: &'a str,
    coins: String,
    variant: Option<String>,
    sample: String,
    funding: Option<&'a Path>,
    risk_limits: Option<&'a Path>,
    triggers: Option<&'a Path>,
    out: &'a Path,
    fills: Option<&'a Path>,
}

fn fp_run_cmd(a: &FpRunArgs) -> Result<()> {
    let text =
        fs::read_to_string(a.config).with_context(|| format!("read {}", a.config.display()))?;
    let cfg = StrategyConfig::from_json(&text)?;
    let triggers = match (cfg.entry.spike.as_ref(), a.triggers) {
        (Some(spec), Some(path)) => Some(triggers::load(path, spec)?),
        (None, None) => None,
        (Some(_), None) => bail!("an entry.spike config needs --triggers"),
        (None, Some(_)) => bail!("--triggers needs an entry.spike config"),
    };
    if a.horizon_days <= 0 || a.warmup_days < 0 || a.capital <= 0.0 {
        bail!("--horizon-days and --capital must be > 0, --warmup-days >= 0");
    }
    let extra: Value = serde_json::from_str(&params_text(a.params)?).context("--params")?;
    let base =
        fp_sim_params(&extra, a.capital, a.horizon_days, a.warmup_days).context("--params")?;
    let inputs = fp_data(
        a.data,
        fp_run::warmup_from(&a.starts, a.warmup_days),
        a.funding,
        a.risk_limits,
        triggers.as_ref(),
    )?;
    let minute_store = MinuteStore::new(a.minutes);
    let plan = fp_run::Plan {
        cfg: &cfg,
        data: &inputs.data,
        base,
        starts: a.starts.clone(),
        seeds: a.seeds.clone(),
        horizon_days: a.horizon_days,
        warmup_days: a.warmup_days,
        variant: a.variant.clone().unwrap_or_else(|| cfg.name.clone()),
        coins: a.coins.clone(),
        sample: a.sample.clone(),
        risk_limits_sha: inputs.risk_limits_sha,
        triggers_sha: triggers.as_ref().map(|t| t.sha256.clone()),
        funding: a.funding.is_some(),
        threads: None,
        keep_fills: a.fills.is_some(),
    };
    fp_run::run(&plan, Some(&minute_store), a.out, a.fills)
}

/// The `SimParams` of fp1 runs: `extra` (an object; `max_leverage`
/// required) over the capital, warm-up and a 2% fallback maintenance rate.
fn fp_sim_params(
    extra: &Value,
    capital: f64,
    horizon_days: i64,
    warmup_days: i64,
) -> Result<SimParams> {
    if horizon_days <= 0 || warmup_days < 0 || capital <= 0.0 {
        bail!("the horizon and capital must be > 0, the warm-up >= 0");
    }
    let Some(extra_obj) = extra.as_object() else {
        bail!("the simulation parameters must be a JSON object")
    };
    for k in [
        "start_ms",
        "end_ms",
        "starting_balance",
        "warmup_ms",
        "jitter_seed",
    ] {
        if extra_obj.contains_key(k) {
            bail!("the simulation parameters may not set {k}; fp1 runs set it");
        }
    }
    // Replay fills keep their recorded prices, so the declared jitter would not hold.
    if extra_obj.contains_key("replay") {
        bail!("fp1 runs do not take replay fills");
    }
    if !extra_obj.get("max_leverage").is_some_and(Value::is_number) {
        bail!("max_leverage is required (FIRST_PASSAGE 3.7)");
    }
    let mut p = json!({
        "start_ms": 0,
        "end_ms": 1,
        "starting_balance": capital,
        "maintenance_margin_rate": fp_run::FALLBACK_RATE,
        "warmup_ms": warmup_days * DAY_MS,
    });
    if let Some(o) = p.as_object_mut() {
        o.extend(extra_obj.clone());
    }
    Ok(serde_json::from_value(p)?)
}

/// The data of fp1 runs and the risk-limit file's SHA-256.
struct FpData {
    data: BacktestData,
    risk_limits_sha: Option<String>,
}

/// Bars from `lo` to the end of the store, so a run's last-bar and gap
/// counts do not depend on the latest start of the set; tiers, funding and
/// trigger rows when given.
fn fp_data(
    data: &DataArgs,
    lo: Ms,
    funding: Option<&Path>,
    risk_limits: Option<&Path>,
    triggers: Option<&triggers::Triggers>,
) -> Result<FpData> {
    let (store, src) = open(data)?;
    let hi = now_ms();
    let mut instruments = src.instruments()?;
    if !data.symbols.is_empty() {
        instruments.retain(|i| data.symbols.contains(&i.symbol));
    }
    let tiers = risk_limits.map(load_risk_limits).transpose()?;
    let risk_limits_sha = risk_limits
        .map(|p| -> Result<String> {
            let bytes = fs::read(p).with_context(|| format!("read {}", p.display()))?;
            Ok(format!("{:x}", Sha256::digest(&bytes)))
        })
        .transpose()?;
    for i in &mut instruments {
        i.min_qty = store.meta.min_qty(&i.symbol);
        i.qty_step = store.meta.qty_step(&i.symbol);
        if let Some(t) = tiers.as_ref().and_then(|t| t.get(&i.symbol)) {
            i.margin_tiers = t.clone();
        }
    }
    let bars = load_bars(&src, &instruments, lo, hi)?;
    instruments.retain(|i| bars.contains_key(&i.symbol));
    let symbols: Vec<String> = instruments.iter().map(|i| i.symbol.clone()).collect();
    let funding = match funding {
        Some(dir) => FundingStore::new(dir).load(&symbols, lo, hi)?,
        None => BTreeMap::new(),
    };
    Ok(FpData {
        data: BacktestData {
            triggers: triggers.map(|t| t.rows.clone()).unwrap_or_default(),
            instruments,
            bars,
            funding,
        },
        risk_limits_sha,
    })
}

/// `regime_labels.csv` for the Mondays from `start` to `end`, from the
/// store's BTCUSDT hours.
fn regime_labels_cmd(data: &DataArgs, start: Ms, end: Ms, out: &Path) -> Result<()> {
    let (_, src) = open(data)?;
    let mut instruments = src.instruments()?;
    instruments.retain(|i| i.symbol == "BTCUSDT");
    if instruments.is_empty() {
        bail!("BTCUSDT is not in the instruments file");
    }
    let bars = load_bars(
        &src,
        &instruments,
        start - LABEL_LOOKBACK_DAYS * DAY_MS,
        end,
    )?;
    let hourly = bars.get("BTCUSDT").map_or(&[][..], Vec::as_slice);
    let (daily, skipped) = daily_closes(hourly);
    let starts = mondays(start, end);
    let text = labels_csv(&regime_labels(&daily, &starts));
    let rows = text.lines().count() - 1;
    fs::write(out, &text).with_context(|| format!("write {}", out.display()))?;
    println!(
        "{rows} of {} starts labelled -> {} ({skipped} days without their 23:00 bar left out)",
        starts.len(),
        out.display()
    );
    Ok(())
}

/// `--params` as given, or the contents of the file after a leading `@`.
fn params_text(arg: &str) -> Result<String> {
    match arg.strip_prefix('@') {
        Some(path) => fs::read_to_string(path).with_context(|| format!("read --params {path}")),
        None => Ok(arg.to_string()),
    }
}

/// `a-b` ranges and single seeds, comma-separated.
fn parse_seeds(s: &str) -> Result<Vec<u64>> {
    let mut out = Vec::new();
    for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b): (u64, u64) = (a.parse()?, b.parse()?);
                if a > b {
                    bail!("bad seed range {part}");
                }
                out.extend(a..=b);
            }
            None => out.push(part.parse()?),
        }
    }
    if out.is_empty() {
        bail!("--seeds is empty");
    }
    Ok(out)
}

fn open(data: &DataArgs) -> Result<(std::sync::Arc<engine_data::NpyDir>, engine_data::Layered)> {
    engine_data::open(
        &data.store,
        &data.instruments,
        data.passivbot_root.as_deref(),
    )
}

#[allow(clippy::too_many_arguments)]
fn backtest(
    config: &Path,
    data: &DataArgs,
    (start, end): (Ms, Ms),
    balances: &[f64],
    warmup_days: f64,
    params: &str,
    out: Option<&Path>,
    minutes: Option<&Path>,
    seeds: Option<Vec<u64>>,
    funding: Option<&Path>,
    risk_limits: Option<&Path>,
) -> Result<()> {
    let text = fs::read_to_string(config).with_context(|| format!("read {}", config.display()))?;
    let cfg = StrategyConfig::from_json(&text)?;
    if cfg.entry.spike.is_some() {
        bail!("entry.spike needs a trigger file: use pbtb-bt fp-run --triggers");
    }
    if seeds.is_some() && cfg.entry.sessions.is_none() {
        bail!("--seeds needs entry.sessions in the config");
    }
    let extra: Value = serde_json::from_str(&params_text(params)?).context("--params")?;
    let Some(extra_obj) = extra.as_object() else {
        bail!("--params must be a JSON object")
    };
    for k in ["start_ms", "end_ms", "starting_balance"] {
        if extra_obj.contains_key(k) {
            bail!("--params may not set {k}; use --start/--end/--balance");
        }
    }
    let (store, src) = open(data)?;
    let lo = start - (warmup_days * DAY_MS as f64) as Ms;
    let mut instruments = src.instruments()?;
    if !data.symbols.is_empty() {
        instruments.retain(|i| data.symbols.contains(&i.symbol));
    }
    let tiers = risk_limits.map(load_risk_limits).transpose()?;
    for i in &mut instruments {
        i.min_qty = store.meta.min_qty(&i.symbol);
        i.qty_step = store.meta.qty_step(&i.symbol);
        if let Some(t) = tiers.as_ref().and_then(|t| t.get(&i.symbol)) {
            i.margin_tiers = t.clone();
        }
    }
    let minute_store = minutes.map(MinuteStore::new);
    let intrabar = minute_store.as_ref().map(|m| m as &dyn IntrabarSource);
    let bars = load_bars(&src, &instruments, lo, end)?;
    instruments.retain(|i| bars.contains_key(&i.symbol));
    let symbols: Vec<String> = instruments.iter().map(|i| i.symbol.clone()).collect();
    let has_funding = funding.is_some();
    let funding = match funding {
        Some(dir) => FundingStore::new(dir).load(&symbols, lo, end)?,
        None => BTreeMap::new(),
    };
    let bt = BacktestData {
        triggers: Vec::new(),
        instruments,
        bars,
        funding,
    };
    let jobs: Vec<(f64, Option<u64>)> = balances
        .iter()
        .flat_map(|&b| match &seeds {
            Some(ss) => ss.iter().map(|&k| (b, Some(k))).collect::<Vec<_>>(),
            None => vec![(b, None)],
        })
        .collect();
    let workers = thread::available_parallelism().map_or(4, |n| n.get());
    for batch in jobs.chunks(workers) {
        let results: Vec<Result<(f64, Option<u64>, Report)>> = thread::scope(|s| {
            let handles: Vec<_> = batch
                .iter()
                .map(|&(b, seed)| {
                    let (cfg, bt, extra) = (&cfg, &bt, &extra);
                    s.spawn(move || -> Result<(f64, Option<u64>, Report)> {
                        let mut p =
                            json!({"start_ms": start, "end_ms": end, "starting_balance": b});
                        if let (Some(p), Some(e)) = (p.as_object_mut(), extra.as_object()) {
                            p.extend(e.clone());
                        }
                        let params: SimParams = serde_json::from_value(p).context("--params")?;
                        let mut cfg = cfg.clone();
                        if let (Some(k), Some(sess)) = (seed, cfg.entry.sessions.as_mut()) {
                            sess.seed = k;
                        }
                        Ok((b, seed, run_with(&cfg, bt, &params, intrabar)?))
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("backtest thread"))
                .collect()
        });
        for r in results {
            let (b, seed, report) = r?;
            let mut summary = summary(&report, start, end);
            if has_funding && let Some(o) = summary.as_object_mut() {
                o.insert(
                    "missing_funding".into(),
                    json!(missing_funding(&report, &bt)),
                );
            }
            println!(
                "{}",
                serde_json::to_string(&json!({"balance": b, "seed": seed, "summary": summary}))?
            );
            if let Some(out) = out {
                let mut dir = out.join(format!("{b}"));
                if let Some(k) = seed {
                    dir = dir.join(format!("seed{k}"));
                }
                write_outputs(&dir, &report, &summary)?;
            }
        }
    }
    Ok(())
}

/// Traded symbols the funding store had no settlement for inside the run.
fn missing_funding(r: &Report, bt: &BacktestData) -> Vec<String> {
    let traded: BTreeSet<&str> = r.fills.iter().map(|f| f.symbol.as_str()).collect();
    traded
        .into_iter()
        .filter(|s| !bt.funding.contains_key(*s))
        .map(str::to_string)
        .collect()
}

fn summary(r: &Report, start: Ms, end: Ms) -> Value {
    let mut v = serde_json::to_value(r).expect("report serializes");
    if let Some(o) = v.as_object_mut() {
        o.remove("fills");
        o.remove("equity");
        o.remove("balance");
        o.remove("low");
        o.insert(
            "missing_minutes".into(),
            json!(r.missing_minutes.len() as u64),
        );
        let days = ((end - start) as f64 / DAY_MS as f64).max(1e-9);
        if r.multiple > 0.0 {
            o.insert(
                "annualized".into(),
                json!(r.multiple.powf(365.0 / days) - 1.0),
            );
        }
    }
    v
}

fn label(v: &impl serde::Serialize) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn write_outputs(dir: &Path, r: &Report, summary: &Value) -> Result<()> {
    fs::create_dir_all(dir)?;
    fs::write(
        dir.join("summary.json"),
        serde_json::to_string_pretty(summary)?,
    )?;
    let mut eq = String::from("ts,equity,balance,low\n");
    for (((t, e), (_, b)), (_, l)) in r.equity.iter().zip(&r.balance).zip(&r.low) {
        writeln!(eq, "{t},{e},{b},{l}")?;
    }
    fs::write(dir.join("equity.csv"), eq)?;
    let mut f = String::from("ts,symbol,side,order_side,qty,price,fee,reason\n");
    for x in &r.fills {
        writeln!(
            f,
            "{},{},{},{},{},{},{},{}",
            x.ts,
            x.symbol,
            label(&x.side),
            label(&x.order_side),
            x.qty,
            x.price,
            x.fee,
            label(&x.reason)
        )?;
    }
    fs::write(dir.join("fills.csv"), f)?;
    let mut m = String::from("symbol,hour_ms\n");
    for (s, h) in &r.missing_minutes {
        writeln!(m, "{s},{h}")?;
    }
    fs::write(dir.join("missing_1m.csv"), m)?;
    Ok(())
}

/// `symbol,hour_ms` rows from every `need` file, by symbol.
fn read_needs(need: &[PathBuf]) -> Result<BTreeMap<String, BTreeSet<Ms>>> {
    let mut out: BTreeMap<String, BTreeSet<Ms>> = BTreeMap::new();
    for p in need {
        let text = fs::read_to_string(p).with_context(|| format!("read {}", p.display()))?;
        for (n, line) in text.lines().enumerate().skip(1) {
            if line.trim().is_empty() {
                continue;
            }
            let (s, h) = line
                .split_once(',')
                .with_context(|| format!("{}:{}: bad row", p.display(), n + 1))?;
            let h: Ms = h
                .trim()
                .parse()
                .with_context(|| format!("{}:{}: bad hour", p.display(), n + 1))?;
            out.entry(s.trim().to_string()).or_default().insert(h);
        }
    }
    Ok(out)
}

fn fill_1m(
    minutes: &Path,
    passivbot_root: Option<&Path>,
    instruments: Option<&Path>,
    need: &[PathBuf],
) -> Result<()> {
    let needs = read_needs(need)?;
    let store = MinuteStore::new(minutes);
    let cache = match (passivbot_root, instruments) {
        (Some(root), Some(inst)) => {
            let meta = engine_data::InstrumentMeta::load(inst)?;
            Some(PassivbotCache::new(
                root,
                "bybit",
                meta.symbols().map(str::to_string),
            ))
        }
        (Some(_), None) => bail!("--passivbot-root needs --instruments"),
        _ => None,
    };
    let fetch = BybitKlines::default();
    let now = now_ms();
    let mut failed = Vec::new();
    for (s, hours) in &needs {
        let c = cache
            .as_ref()
            .map(|c| c as &dyn engine_core::ports::MinuteSource);
        match fill_minutes(&store, c, &fetch, s, hours, now) {
            Ok(r) => println!(
                "{s}: {} hours, +{} cached, +{} downloaded, {} still missing",
                hours.len(),
                r.from_cache,
                r.downloaded,
                r.still_missing
            ),
            Err(e) => {
                println!("{s}: failed: {e:#}");
                failed.push(s.as_str());
            }
        }
    }
    if !failed.is_empty() {
        bail!("failed: {}", failed.join(","));
    }
    Ok(())
}

fn fill_funding_cmd(
    dir: &Path,
    instruments: &Path,
    symbols: &[String],
    start: Ms,
    end: Ms,
) -> Result<()> {
    let meta = engine_data::InstrumentMeta::load(instruments)?;
    let symbols = if symbols.is_empty() {
        meta.usdt_perps()
    } else {
        symbols.to_vec()
    };
    let store = FundingStore::new(dir);
    let client = BybitKlines::default();
    let mut failed = Vec::new();
    for s in &symbols {
        let lo = start.max(meta.launch_ms(s));
        let delivery = meta.delivery_ms(s);
        let hi = if delivery > 0 { end.min(delivery) } else { end };
        match fill_funding(&store, &client, s, lo, hi) {
            Ok(n) => println!("{s}: +{n}"),
            Err(e) => {
                println!("{s}: failed: {e:#}");
                failed.push(s.as_str());
            }
        }
    }
    if !failed.is_empty() {
        bail!("failed: {}", failed.join(","));
    }
    Ok(())
}

fn fill(data: &DataArgs, start: Ms, end: Ms) -> Result<()> {
    let (store, have) = open(data)?;
    let symbols = if data.symbols.is_empty() {
        store.meta.usdt_perps()
    } else {
        data.symbols.clone()
    };
    let fetch = BybitKlines::default();
    let now = now_ms();
    let mut failed = Vec::new();
    for s in &symbols {
        // A delisted symbol prints nothing after its delivery time.
        let delivery = store.meta.delivery_ms(s);
        let hi = if delivery > 0 { end.min(delivery) } else { end };
        match fill_missing(
            &store,
            &have,
            &fetch,
            s,
            (start, hi),
            store.meta.launch_ms(s),
            now,
        ) {
            Ok(n) => println!("{s}: +{n}"),
            Err(e) => {
                println!("{s}: failed: {e:#}");
                failed.push(s.as_str());
            }
        }
    }
    if !failed.is_empty() {
        bail!("failed: {}", failed.join(","));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_come_inline_or_from_a_file() {
        assert_eq!(params_text("{}").unwrap(), "{}");
        let path = std::env::temp_dir().join(format!("pbtb-params-{}.json", std::process::id()));
        fs::write(&path, r#"{"slippage": 0.001}"#).unwrap();
        let got = params_text(&format!("@{}", path.display())).unwrap();
        assert_eq!(got, r#"{"slippage": 0.001}"#);
        fs::remove_file(&path).unwrap();
        assert!(params_text("@/no/such/file").is_err());
    }

    #[test]
    fn parses_seed_lists_and_ranges() {
        assert_eq!(parse_seeds("1-3,7").unwrap(), vec![1, 2, 3, 7]);
        assert!(parse_seeds("3-1").is_err());
        assert!(parse_seeds("").is_err());
        assert!(parse_seeds("x").is_err());
    }

    #[test]
    fn parses_dates_and_ms() {
        assert_eq!(parse_time("1970-01-01").unwrap(), 0);
        assert_eq!(parse_time("2026-12-13").unwrap(), 1_797_120_000_000);
        assert_eq!(parse_time("2000-03-01").unwrap(), 951_868_800_000);
        assert_eq!(parse_time("12345").unwrap(), 12_345);
        assert!(parse_time("2026-13-01").is_err());
        assert!(parse_time("2026-02-29").is_err());
        assert_eq!(parse_time("2024-02-29").unwrap(), 1_709_164_800_000);
        assert!(parse_time("x").is_err());
    }
}
