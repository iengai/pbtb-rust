//! `pbtb-bt fp-run`: one config over many starts and seeds, written as an
//! fp1 `runs.csv` + `meta.json` (`docs/FIRST_PASSAGE.md` 4.1, 4.2).

use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::thread;

use anyhow::{Context, Result, bail};
use engine_backtest::first_passage::{RunLabels, blake2b8, csv_cell, header, run_record};
use engine_backtest::{BacktestData, SimParams};
use engine_core::domain::market::{DAY_MS, HOUR_MS, Ms};
use engine_core::domain::strategy::StrategyConfig;
use engine_core::ports::IntrabarSource;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The maintenance margin rate of symbols without a tier table (3.4).
pub const FALLBACK_RATE: f64 = 0.02;

/// Everything about a runs file but its runs.
pub struct Plan<'a> {
    pub cfg: &'a StrategyConfig,
    pub data: &'a BacktestData,
    pub base: SimParams,
    /// `--params` as given, part of the config id.
    pub extra: &'a Value,
    pub starts: Vec<Ms>,
    pub seeds: Vec<u64>,
    pub horizon_days: i64,
    pub warmup_days: i64,
    pub variant: String,
    pub coins: String,
    pub sample: String,
    pub risk_limits: Option<&'a Path>,
    pub funding: bool,
}

/// An opaque id equal for equal (config, simulation parameters, warm-up).
pub fn config_id(cfg: &StrategyConfig, extra: &Value, warmup_days: i64) -> Result<String> {
    let key =
        json!({"config": serde_json::to_value(cfg)?, "params": extra, "warmup_days": warmup_days});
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
/// `<out>/meta.json`. Starts at or after the end of the data are left out
/// and printed.
pub fn run(plan: &Plan, intrabar: Option<&dyn IntrabarSource>, out: &Path) -> Result<()> {
    let end = data_end(plan.data);
    let config_id = config_id(plan.cfg, plan.extra, plan.warmup_days)?;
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
    let workers = thread::available_parallelism().map_or(4, |n| n.get());
    let mut rows: Vec<(Ms, u64, Vec<String>)> = Vec::with_capacity(jobs.len());
    for batch in jobs.chunks(workers) {
        let done: Vec<Result<(Ms, u64, Vec<String>)>> = thread::scope(|sc| {
            let handles: Vec<_> = batch
                .iter()
                .map(|&(start, seed)| {
                    let labels = &labels;
                    sc.spawn(move || -> Result<(Ms, u64, Vec<String>)> {
                        let row = run_record(
                            plan.cfg, plan.data, &plan.base, labels, start, seed, intrabar,
                        )
                        .with_context(|| format!("start {start} seed {seed}"))?;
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
        let cells: Vec<String> = row.iter().map(|c| csv_cell(c)).collect();
        writeln!(text, "{}", cells.join(","))?;
    }
    fs::create_dir_all(out)?;
    fs::write(out.join("runs.csv"), text)?;
    let meta = meta(plan, end)?;
    fs::write(out.join("meta.json"), serde_json::to_string_pretty(&meta)?)?;
    println!(
        "{} runs ({} starts x {} seeds), config_id {config_id} -> {}",
        rows.len(),
        starts.len(),
        plan.seeds.len(),
        out.display()
    );
    Ok(())
}

fn meta(plan: &Plan, data_end_ms: Ms) -> Result<Value> {
    let p = &plan.base;
    let margin = match plan.risk_limits {
        Some(path) => {
            let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
            let fallback: Vec<&str> = plan
                .data
                .instruments
                .iter()
                .filter(|i| i.margin_tiers.is_empty())
                .map(|i| i.symbol.as_str())
                .collect();
            json!({
                "kind": "tiers",
                "file_sha256": format!("{:x}", Sha256::digest(&bytes)),
                "fallback_rate": p.maintenance_margin_rate,
                "fallback_symbols": fallback,
            })
        }
        None => json!({"kind": "flat", "rate": p.maintenance_margin_rate}),
    };
    let jitter = if plan.seeds.iter().all(|&s| s == 0) {
        json!({"kind": "none"})
    } else {
        json!({"kind": "first_leg_price", "half_width": 0.0005, "hash": "blake2b-8"})
    };
    let mut notes = Vec::new();
    if p.maintenance_margin_rate != FALLBACK_RATE {
        notes.push(format!(
            "maintenance_margin_rate {} instead of {FALLBACK_RATE}",
            p.maintenance_margin_rate
        ));
    }
    Ok(json!({
        "schema": "fp1",
        "engine": {"name": "pbtb-bt", "version": env!("CARGO_PKG_VERSION")},
        "capital": p.starting_balance,
        "horizon_max_days": plan.horizon_days,
        "checks": {
            "equity": "1m_close",
            "liquidation": "1m_extreme",
            "intrabar": "adverse_first",
            "timed_entry": "n/a",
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
        "missing_columns": [],
        "notes": notes,
    }))
}

/// `--starts`: `FROM..TO` for every Monday from FROM to TO, or a comma list
/// of times.
pub fn parse_starts(s: &str, parse_time: impl Fn(&str) -> Result<Ms>) -> Result<Vec<Ms>> {
    let out = match s.split_once("..") {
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
    Ok(out)
}

/// The days of bars a run set needs: warm-up before the first start to
/// the horizon after the last.
pub fn load_window(starts: &[Ms], warmup_days: i64, horizon_days: i64) -> (Ms, Ms) {
    let first = starts.iter().min().copied().unwrap_or(0);
    let last = starts.iter().max().copied().unwrap_or(0);
    (first - warmup_days * DAY_MS, last + horizon_days * DAY_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn written_records_are_read_by_the_report() {
        use engine_core::domain::market::{Candle, Instrument};
        use engine_core::usecase::first_passage::Source;
        use std::collections::BTreeMap;
        // Two Monday starts on 60 days of a coin falling 1% a day.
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
        let data = BacktestData {
            instruments: vec![Instrument {
                symbol: "AUSDT".into(),
                listed_ms: 0,
                min_qty: 0.0,
                qty_step: 0.0,
                margin_tiers: Vec::new(),
            }],
            bars: BTreeMap::from([("AUSDT".to_string(), bars)]),
            funding: BTreeMap::new(),
        };
        let extra = json!({"max_leverage": 10});
        let base: SimParams = serde_json::from_value(json!({
            "start_ms": 0, "end_ms": 1, "starting_balance": 100.0,
            "maintenance_margin_rate": FALLBACK_RATE, "warmup_ms": 3 * DAY_MS,
            "max_leverage": 10, "maker_fee": 0.0, "taker_fee": 0.0
        }))
        .unwrap();
        let cfg = short_cfg();
        let plan = Plan {
            cfg: &cfg,
            data: &data,
            base,
            extra: &extra,
            starts: vec![monday, monday + 7 * DAY_MS],
            seeds: vec![0, 1],
            horizon_days: 180,
            warmup_days: 3,
            variant: "t".into(),
            coins: "AUSDT".into(),
            sample: "test".into(),
            risk_limits: None,
            funding: false,
        };
        let out = std::env::temp_dir().join(format!("pbtb-fp-run-{}", std::process::id()));
        run(&plan, None, &out).unwrap();
        let runs = fs::read_to_string(out.join("runs.csv")).unwrap();
        let meta = fs::read_to_string(out.join("meta.json")).unwrap();
        fs::remove_dir_all(&out).unwrap();
        assert_eq!(runs.lines().count(), 5, "{runs}");
        let src = Source::parse("runs.csv", &meta, &runs).unwrap();
        assert_eq!(src.runs.len(), 4);
        // Short 5x from 100: equity reaches 200 when the price is down 20%.
        assert!(src.runs.iter().all(|r| r.t_200_ms.is_some()), "{runs}");
        let m: Value = serde_json::from_str(&meta).unwrap();
        assert_eq!(m["jitter"]["kind"], "first_leg_price");
        assert_eq!(m["maintenance_margin"]["rate"], FALLBACK_RATE);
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
        assert_eq!(parse_starts("5, 9", t).unwrap(), vec![5, 9]);
        assert!(parse_starts("", t).is_err());
    }

    #[test]
    fn config_id_changes_with_params_but_not_with_order() {
        let cfg = StrategyConfig::from_json(
            &json!({
                "version": 1, "name": "t", "side": "short",
                "features": { "rise": { "kind": "rise_from_low", "hours": 2 } },
                "universe": {},
                "score": { "terms": [ { "feature": "rise", "weight": 1.0 } ] },
                "entry": { "top_n": 1 },
                "ladder": { "initial": { "quote": 100.0 }, "max_legs": 1 },
                "exit": {},
                "risk": { "max_positions": 1 }
            })
            .to_string(),
        )
        .unwrap();
        let a: Value = serde_json::from_str(r#"{"max_leverage": 5, "slippage": 0}"#).unwrap();
        let b: Value = serde_json::from_str(r#"{"slippage": 0, "max_leverage": 5}"#).unwrap();
        let c: Value = serde_json::from_str(r#"{"max_leverage": 3, "slippage": 0}"#).unwrap();
        assert_eq!(
            config_id(&cfg, &a, 45).unwrap(),
            config_id(&cfg, &b, 45).unwrap()
        );
        assert_ne!(
            config_id(&cfg, &a, 45).unwrap(),
            config_id(&cfg, &c, 45).unwrap()
        );
        assert_ne!(
            config_id(&cfg, &a, 45).unwrap(),
            config_id(&cfg, &a, 30).unwrap()
        );
    }
}
