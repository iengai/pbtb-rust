//! `pbtb-bt fp-run`: one config over many starts and seeds, written as an
//! fp1 `runs.csv` + `meta.json` (`docs/FIRST_PASSAGE.md` 4.1, 4.2).

use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::thread;

use anyhow::{Context, Result, bail};
use engine_backtest::first_passage::{
    JITTER_HALF_WIDTH, Record, RunLabels, blake2b8, csv_cell, header, run_record,
};
use engine_backtest::{BacktestData, SimParams};
use engine_core::domain::market::{DAY_MS, HOUR_MS, Ms};
use engine_core::domain::strategy::StrategyConfig;
use engine_core::ports::{Fill, IntrabarSource};
use serde_json::{Value, json};

/// The maintenance margin rate of symbols without a tier table (3.4).
pub const FALLBACK_RATE: f64 = 0.02;

/// Everything about a runs file but its runs.
pub struct Plan<'a> {
    pub cfg: &'a StrategyConfig,
    pub data: &'a BacktestData,
    pub base: SimParams,
    pub starts: Vec<Ms>,
    pub seeds: Vec<u64>,
    pub horizon_days: i64,
    pub warmup_days: i64,
    pub variant: String,
    pub coins: String,
    pub sample: String,
    /// SHA-256 of the trigger file, when `data` holds its rows.
    pub triggers_sha: Option<String>,
    /// SHA-256 of the risk-limit file, when tiers were loaded.
    pub risk_limits_sha: Option<String>,
    pub funding: bool,
    /// Runs simulated at once; `None` for every core.
    pub threads: Option<usize>,
    /// Keep every run's fills in [`Records::fills`].
    pub keep_fills: bool,
}

/// The contents of a runs file and its meta, before they are written.
pub struct Records {
    pub config_id: String,
    pub runs_csv: String,
    pub meta: Value,
    pub runs: usize,
    pub starts: usize,
    /// Summed over the runs (`Report::take_profits_after_refused_adds`).
    pub take_profits_after_refused_adds: u64,
    /// Every run's fills, by (start, seed).
    pub fills: Vec<(Ms, u64, Vec<Fill>)>,
}

/// An opaque id of the config and the simulation as it runs: every
/// [`SimParams`] value apart from the start, end and seed (capital and
/// warm-up included), the risk-limit and trigger files and whether funding
/// is booked.
pub fn config_id(
    cfg: &StrategyConfig,
    base: &SimParams,
    risk_limits_sha: Option<&str>,
    triggers_sha: Option<&str>,
    funding: bool,
) -> Result<String> {
    let params = SimParams {
        start_ms: 0,
        end_ms: 0,
        jitter_seed: 0,
        ..base.clone()
    };
    let key = json!({
        "config": serde_json::to_value(cfg)?,
        "params": serde_json::to_value(&params)?,
        "risk_limits": risk_limits_sha,
        "triggers": triggers_sha,
        "funding": funding,
    });
    Ok(format!(
        "{:016x}",
        blake2b8(serde_json::to_string(&key)?.as_bytes())
    ))
}

/// The end of the data: the latest close of any loaded 1h bar.
pub fn data_end(data: &BacktestData) -> Ms {
    data.bars
        .values()
        .filter_map(|b| b.last())
        .map(|b| b.ts + HOUR_MS)
        .max()
        .unwrap_or(0)
}

/// Runs every (start, seed) in parallel and writes `<out>/runs.csv` and
/// `<out>/meta.json`. Starts at or after the end of the data are left out,
/// and their count is printed to stderr.
/// With `fills`, every run's fills also go to `<fills>/<start_ms>_<seed>.csv`.
pub fn run(
    plan: &Plan,
    intrabar: Option<&dyn IntrabarSource>,
    out: &Path,
    fills: Option<&Path>,
) -> Result<()> {
    let r = records(plan, intrabar)?;
    fs::create_dir_all(out)?;
    if let Some(dir) = fills {
        fs::create_dir_all(dir)?;
        for (start, seed, f) in &r.fills {
            fs::write(dir.join(format!("{start}_{seed}.csv")), fills_csv(f)?)?;
        }
    }
    fs::write(out.join("runs.csv"), &r.runs_csv)?;
    fs::write(
        out.join("meta.json"),
        serde_json::to_string_pretty(&r.meta)?,
    )?;
    println!(
        "{} runs ({} starts x {} seeds), config_id {} -> {}",
        r.runs,
        r.starts,
        plan.seeds.len(),
        r.config_id,
        out.display()
    );
    if r.take_profits_after_refused_adds > 0 {
        println!(
            "{} bars took profit after a refused add",
            r.take_profits_after_refused_adds
        );
    }
    Ok(())
}

/// One fill per row: `ts,symbol,reason,side,order_side,qty,price,fee`.
fn fills_csv(fills: &[Fill]) -> Result<String> {
    let name = |v: Value| v.as_str().unwrap_or_default().to_string();
    let mut text = String::from("ts,symbol,reason,side,order_side,qty,price,fee\n");
    for f in fills {
        writeln!(
            text,
            "{},{},{},{},{},{},{},{}",
            f.ts,
            csv_cell(&f.symbol),
            name(serde_json::to_value(f.reason)?),
            name(serde_json::to_value(f.side)?),
            name(serde_json::to_value(f.order_side)?),
            f.qty,
            f.price,
            f.fee
        )?;
    }
    Ok(text)
}

/// Runs every (start, seed) in parallel, in memory. Starts at or after the
/// end of the data are left out, and their count is printed to stderr.
pub fn records(plan: &Plan, intrabar: Option<&dyn IntrabarSource>) -> Result<Records> {
    let end = data_end(plan.data);
    let config_id = config_id(
        plan.cfg,
        &plan.base,
        plan.risk_limits_sha.as_deref(),
        plan.triggers_sha.as_deref(),
        plan.funding,
    )?;
    let labels = RunLabels {
        variant: plan.variant.clone(),
        config_id: config_id.clone(),
        coins: plan.coins.clone(),
        sample: plan.sample.clone(),
        horizon_max_days: plan.horizon_days,
        data_end_ms: end,
    };
    let (starts, late): (Vec<Ms>, Vec<Ms>) = plan.starts.iter().partition(|&&s| s < end);
    if !late.is_empty() {
        eprintln!(
            "{} starts at or after the end of the data left out",
            late.len()
        );
    }
    let jobs: Vec<(Ms, u64)> = starts
        .iter()
        .flat_map(|&s| plan.seeds.iter().map(move |&k| (s, k)))
        .collect();
    let workers = plan
        .threads
        .unwrap_or_else(|| thread::available_parallelism().map_or(4, |n| n.get()))
        .max(1);
    let mut rows: Vec<(Ms, u64, Record)> = Vec::with_capacity(jobs.len());
    for batch in jobs.chunks(workers) {
        let done: Vec<Result<(Ms, u64, Record)>> = thread::scope(|sc| {
            let handles: Vec<_> = batch
                .iter()
                .map(|&(start, seed)| {
                    let labels = &labels;
                    sc.spawn(move || -> Result<(Ms, u64, Record)> {
                        let mut row = run_record(
                            plan.cfg, plan.data, &plan.base, labels, start, seed, intrabar,
                        )
                        .with_context(|| format!("start {start} seed {seed}"))?;
                        if !plan.keep_fills {
                            row.fills = Vec::new();
                        }
                        Ok((start, seed, row))
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("fp-run thread"))
                .collect()
        });
        for r in done {
            rows.push(r?);
        }
    }
    rows.sort_by_key(|r| (r.0, r.1));
    let mut text = header(plan.horizon_days).join(",");
    text.push('\n');
    for (_, _, row) in &rows {
        let cells: Vec<String> = row.cells.iter().map(|c| csv_cell(c)).collect();
        writeln!(text, "{}", cells.join(","))?;
    }
    let runup_without: u64 = rows.iter().map(|r| r.2.runup_checks_without_minutes).sum();
    let refused_adds = rows
        .iter()
        .map(|r| r.2.take_profits_after_refused_adds)
        .sum();
    let meta = meta(plan, end, runup_without)?;
    let runs = rows.len();
    Ok(Records {
        config_id,
        runs_csv: text,
        meta,
        runs,
        starts: starts.len(),
        take_profits_after_refused_adds: refused_adds,
        fills: if plan.keep_fills {
            rows.into_iter().map(|(s, k, r)| (s, k, r.fills)).collect()
        } else {
            Vec::new()
        },
    })
}

fn meta(plan: &Plan, data_end_ms: Ms, runup_checks_without_minutes: u64) -> Result<Value> {
    let p = &plan.base;
    let margin = match &plan.risk_limits_sha {
        Some(sha) => {
            let fallback: Vec<&str> = plan
                .data
                .instruments
                .iter()
                .filter(|i| i.margin_tiers.is_empty())
                .map(|i| i.symbol.as_str())
                .collect();
            json!({
                "kind": "tiers",
                "file_sha256": sha,
                "fallback_rate": p.maintenance_margin_rate,
                "fallback_symbols": fallback,
            })
        }
        None => json!({"kind": "flat", "rate": p.maintenance_margin_rate}),
    };
    let jitter = if plan.seeds.iter().all(|&s| s == 0) {
        json!({"kind": "none"})
    } else {
        json!({"kind": "first_leg_price", "half_width": JITTER_HALF_WIDTH, "hash": "blake2b-8"})
    };
    let mut notes = Vec::new();
    if p.maintenance_margin_rate != FALLBACK_RATE {
        notes.push(format!(
            "maintenance_margin_rate {} instead of {FALLBACK_RATE}",
            p.maintenance_margin_rate
        ));
    }
    let mut meta = json!({
        "schema": "fp1",
        "engine": {"name": "pbtb-bt", "version": env!("CARGO_PKG_VERSION")},
        "capital": p.starting_balance,
        "horizon_max_days": plan.horizon_days,
        "checks": {
            "equity": "1m_close",
            "liquidation": "1m_extreme",
            "intrabar": "adverse_first",
            "timed_entry": if plan.triggers_sha.is_some() { "after_test" } else { "n/a" },
        },
        "maintenance_margin": margin,
        "fees": {"maker": p.maker_fee, "taker": p.taker_fee},
        "funding": if plan.funding { "history" } else { "none" },
        "slippage": p.slippage,
        "margin_refusal": "notional_cap",
        "stale_close_hours": p.stale_close_hours,
        "warmup_days": plan.warmup_days,
        "jitter": jitter,
        "data": {"source": "bybit-linear", "end_ms": data_end_ms},
        "ended_symbols": engine_backtest::ended_symbols(plan.data, p.stale_close_hours),
        "missing_columns": [],
        "notes": notes,
    });
    if let (Some(sha), Some(o)) = (&plan.triggers_sha, meta.as_object_mut()) {
        o.insert(
            "triggers".into(),
            json!({"file_sha256": sha, "runup_checks_without_minutes": runup_checks_without_minutes}),
        );
    }
    Ok(meta)
}

/// `--starts`: `FROM..TO` for every Monday from FROM to TO, or a comma list
/// of Mondays 00:00 UTC; sorted, each once.
pub fn parse_starts(s: &str, parse_time: impl Fn(&str) -> Result<Ms>) -> Result<Vec<Ms>> {
    let mut out = match s.split_once("..") {
        Some((a, b)) => {
            engine_core::usecase::first_passage::mondays(parse_time(a)?, parse_time(b)?)
        }
        None => s
            .split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(&parse_time)
            .collect::<Result<Vec<_>>>()?,
    };
    if out.is_empty() {
        bail!("--starts names no start");
    }
    // 1970-01-05 was a Monday.
    if let Some(t) = out
        .iter()
        .find(|&&t| (t - 4 * DAY_MS).rem_euclid(7 * DAY_MS) != 0)
    {
        bail!("start {t} is not a Monday 00:00 UTC");
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// The first bar a run set needs: the warm-up before its first start.
pub fn warmup_from(starts: &[Ms], warmup_days: i64) -> Ms {
    starts.iter().min().copied().unwrap_or(0) - warmup_days * DAY_MS
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn short_cfg() -> StrategyConfig {
        StrategyConfig::from_json(
            &json!({
                "version": 1, "name": "t", "side": "short",
                "features": { "rise": { "kind": "rise_from_low", "hours": 2 } },
                "universe": {},
                "score": { "terms": [ { "feature": "rise", "weight": 1.0 } ] },
                "entry": { "top_n": 1 },
                "ladder": { "initial": { "equity_fraction": 5.0 }, "max_legs": 1 },
                "exit": {},
                "risk": { "max_positions": 1 }
            })
            .to_string(),
        )
        .unwrap()
    }

    /// 80 days of hourly bars of a coin falling 1% a day, with BUSDT stopped
    /// before the warm-up of either start of [`falling_coin_plan`]: the data,
    /// the first Monday start, BUSDT's end and the simulation's base parameters.
    fn falling_coin() -> (BacktestData, Ms, Ms, SimParams) {
        use engine_core::domain::market::{Candle, Instrument};
        let monday = 4 * DAY_MS + 2800 * 7 * DAY_MS;
        let bars: Vec<Candle> = (0..80 * 24)
            .map(|h| {
                let ts = monday - 10 * DAY_MS + h * HOUR_MS;
                let px = 100.0 * 0.99f64.powf(h as f64 / 24.0);
                Candle {
                    ts,
                    open: px,
                    high: px,
                    low: px,
                    close: px,
                    turnover: 1.0,
                }
            })
            .collect();
        // BUSDT stopped trading before the warm-up of either start.
        let ended_at = monday - 6 * DAY_MS;
        let b_bars: Vec<Candle> = bars.iter().filter(|b| b.ts <= ended_at).copied().collect();
        let instrument = |symbol: &str| Instrument {
            symbol: symbol.into(),
            listed_ms: 0,
            min_qty: 0.0,
            qty_step: 0.0,
            margin_tiers: Vec::new(),
        };
        let data = BacktestData {
            triggers: Vec::new(),
            instruments: vec![instrument("AUSDT"), instrument("BUSDT")],
            bars: BTreeMap::from([("AUSDT".to_string(), bars), ("BUSDT".to_string(), b_bars)]),
            funding: BTreeMap::new(),
        };
        let base: SimParams = serde_json::from_value(json!({
            "start_ms": 0, "end_ms": 1, "starting_balance": 100.0,
            "maintenance_margin_rate": FALLBACK_RATE, "warmup_ms": 3 * DAY_MS,
            "max_leverage": 10, "maker_fee": 0.0, "taker_fee": 0.0
        }))
        .unwrap();
        (data, monday, ended_at, base)
    }

    /// Two Monday starts a week apart, two seeds each.
    fn falling_coin_plan<'a>(
        cfg: &'a StrategyConfig,
        data: &'a BacktestData,
        monday: Ms,
        base: SimParams,
        threads: Option<usize>,
    ) -> Plan<'a> {
        Plan {
            cfg,
            data,
            base,
            starts: vec![monday, monday + 7 * DAY_MS],
            seeds: vec![0, 1],
            horizon_days: 180,
            warmup_days: 3,
            variant: "t".into(),
            coins: "AUSDT".into(),
            sample: "test".into(),
            risk_limits_sha: None,
            triggers_sha: None,
            funding: false,
            threads,
            keep_fills: true,
        }
    }

    #[test]
    fn written_records_are_read_by_the_report() {
        use engine_core::usecase::first_passage::Source;
        let (data, monday, ended_at, base) = falling_coin();
        let cfg = short_cfg();
        let plan = falling_coin_plan(&cfg, &data, monday, base, None);
        let out = std::env::temp_dir().join(format!("pbtb-fp-run-{}", std::process::id()));
        let fills_dir = out.join("fills");
        run(&plan, None, &out, Some(&fills_dir)).unwrap();
        let runs = fs::read_to_string(out.join("runs.csv")).unwrap();
        let meta = fs::read_to_string(out.join("meta.json")).unwrap();
        let fills = fs::read_to_string(fills_dir.join(format!("{monday}_1.csv"))).unwrap();
        let fill_files = fs::read_dir(&fills_dir).unwrap().count();
        fs::remove_dir_all(&out).unwrap();
        assert_eq!(fill_files, 4);
        let mut rows = fills.lines();
        assert_eq!(
            rows.next(),
            Some("ts,symbol,reason,side,order_side,qty,price,fee")
        );
        let first: Vec<&str> = rows.next().unwrap().split(',').collect();
        assert_eq!(&first[1..5], &["AUSDT", "entry", "short", "sell"]);
        assert_eq!(runs.lines().count(), 5, "{runs}");
        let src = Source::parse("runs.csv", &meta, &runs).unwrap();
        assert_eq!(src.runs.len(), 4);
        // Short 5x from 100: equity reaches 200 when the price is down 20%.
        assert!(src.runs.iter().all(|r| r.t_200_ms.is_some()), "{runs}");
        let m: Value = serde_json::from_str(&meta).unwrap();
        assert_eq!(m["jitter"]["kind"], "first_leg_price");
        assert_eq!(m["maintenance_margin"]["rate"], FALLBACK_RATE);
        assert_eq!(m["ended_symbols"], json!([["BUSDT", ended_at]]));
    }

    /// Every file of an output directory, by name.
    fn files_of(dir: &Path) -> BTreeMap<String, Vec<u8>> {
        let mut out = BTreeMap::new();
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            if p.is_dir() {
                for (k, v) in files_of(&p) {
                    out.insert(format!("{name}/{k}"), v);
                }
            } else {
                out.insert(name, fs::read(&p).unwrap());
            }
        }
        out
    }

    #[test]
    fn the_same_input_writes_the_same_bytes_whatever_the_threads() {
        let (data, monday, _, base) = falling_coin();
        let cfg = short_cfg();
        let root = std::env::temp_dir().join(format!("pbtb-fp-repeat-{}", std::process::id()));
        let mut outputs = Vec::new();
        for (k, threads) in [None, None, Some(1), Some(3)].into_iter().enumerate() {
            let plan = falling_coin_plan(&cfg, &data, monday, base.clone(), threads);
            let out = root.join(k.to_string());
            run(&plan, None, &out, Some(&out.join("fills"))).unwrap();
            outputs.push(files_of(&out));
        }
        fs::remove_dir_all(&root).unwrap();
        assert!(outputs[0].contains_key("runs.csv") && outputs[0].contains_key("meta.json"));
        assert_eq!(
            outputs[0]
                .keys()
                .filter(|k| k.starts_with("fills/"))
                .count(),
            4
        );
        for o in &outputs[1..] {
            assert_eq!(o, &outputs[0]);
        }
    }

    #[test]
    fn starts_are_mondays_of_a_range_or_a_list() {
        let t = |s: &str| -> Result<Ms> { Ok(s.parse()?) };
        let week = 7 * DAY_MS;
        // 1970-01-05 was a Monday.
        let from = 4 * DAY_MS;
        let range = format!("{}..{}", from - 1, from + 2 * week);
        assert_eq!(
            parse_starts(&range, t).unwrap(),
            vec![from, from + week, from + 2 * week]
        );
        let list = format!("{}, {from}, {from}", from + week);
        assert_eq!(parse_starts(&list, t).unwrap(), vec![from, from + week]);
        assert!(parse_starts(&(from + 1).to_string(), t).is_err());
        assert!(parse_starts("", t).is_err());
    }

    #[test]
    fn config_id_follows_the_simulation_not_the_spelling() {
        let cfg = short_cfg();
        let p = |v: Value| -> SimParams {
            let mut base = json!({"start_ms": 0, "end_ms": 1, "starting_balance": 100.0});
            base.as_object_mut()
                .unwrap()
                .extend(v.as_object().unwrap().clone());
            serde_json::from_value(base).unwrap()
        };
        let id = |b: &SimParams| config_id(&cfg, b, None, None, false).unwrap();
        let a = p(json!({"max_leverage": 5, "maintenance_margin_rate": 0.01}));
        let same = p(json!({"max_leverage": 5.0}));
        assert_eq!(id(&a), id(&same));
        assert_ne!(id(&a), id(&p(json!({"max_leverage": 3}))));
        let later = SimParams {
            start_ms: 9,
            end_ms: 99,
            jitter_seed: 4,
            ..a.clone()
        };
        assert_eq!(id(&a), id(&later));
        assert_ne!(id(&a), config_id(&cfg, &a, Some("x"), None, false).unwrap());
        assert_ne!(id(&a), config_id(&cfg, &a, None, None, true).unwrap());
        let richer = SimParams {
            starting_balance: 300.0,
            ..a.clone()
        };
        assert_ne!(id(&a), id(&richer));
    }
}
