//! `pbtb-bt fp-serve`: the resident first-passage scorer
//! (`docs/FIRST_PASSAGE.md` section 10). The data loads once; each stdin
//! line is a trial whose parameters patch the base config, run over a
//! split's starts and seeds, and is answered on stdout with the report's
//! cells as nested objectives.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, Write as _};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use engine_backtest::first_passage::blake2b8;
use engine_core::domain::market::{DAY_MS, Ms};
use engine_core::domain::strategy::{StrategyConfig, set_pointer};
use engine_core::usecase::first_passage::{Cell, Metric, Source, build_report, parse_labels};
use engine_data::{MinuteStore, parse_time};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::report::read_text;
use crate::{DataArgs, FpData, fp_data, fp_run, fp_sim_params, parse_seeds, triggers};

/// The splits a spec may name.
const SPLITS: [&str; 3] = ["fit", "val", "test"];
/// The horizons of the objectives.
const HORIZONS: [u32; 3] = [30, 90, 180];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    pub store: PathBuf,
    pub instruments: PathBuf,
    #[serde(default)]
    pub passivbot_root: Option<PathBuf>,
    #[serde(default)]
    pub symbols: Vec<String>,
    pub minutes: PathBuf,
    #[serde(default)]
    pub funding: Option<PathBuf>,
    #[serde(default)]
    pub risk_limits: Option<PathBuf>,
    #[serde(default)]
    pub triggers: Option<PathBuf>,
    pub labels: PathBuf,
    pub base_config: PathBuf,
    pub capital: f64,
    pub horizon_days: i64,
    #[serde(default = "default_warmup")]
    pub warmup_days: i64,
    pub max_leverage: f64,
    pub slippage: f64,
    /// Further `SimParams` fields, such as fees.
    #[serde(default)]
    pub sim: Map<String, Value>,
    pub coins: String,
    #[serde(default = "default_sample")]
    pub sample: String,
    /// Defaults to the base config's name.
    #[serde(default)]
    pub variant: Option<String>,
    pub splits: BTreeMap<String, SplitSpec>,
    #[serde(default)]
    pub threads: Option<usize>,
    pub records: PathBuf,
    #[serde(default = "default_boot_seed")]
    pub bootstrap_seed: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SplitSpec {
    /// As `fp-run --starts`.
    pub starts: String,
    /// As `fp-run --seeds`.
    pub seeds: String,
}

fn default_warmup() -> i64 {
    45
}

fn default_sample() -> String {
    "mondays".into()
}

fn default_boot_seed() -> u64 {
    1
}

#[derive(Deserialize)]
struct Trial {
    trial_id: Value,
    #[serde(default)]
    params: Map<String, Value>,
    split: String,
}

struct Split {
    starts: Vec<Ms>,
    seeds: Vec<u64>,
}

/// Starts and seeds of each split, refused when a split's last start plus
/// the horizon is later than the next split's first start.
fn splits(spec: &Spec) -> Result<BTreeMap<String, Split>> {
    let mut out = BTreeMap::new();
    for (name, s) in &spec.splits {
        if !SPLITS.contains(&name.as_str()) {
            bail!("split {name}: a split is one of {SPLITS:?}");
        }
        let starts = fp_run::parse_starts(&s.starts, parse_time)
            .with_context(|| format!("split {name}: starts"))?;
        if starts.is_empty() {
            bail!("split {name} has no starts");
        }
        let mut seeds = parse_seeds(&s.seeds).with_context(|| format!("split {name}: seeds"))?;
        seeds.sort_unstable();
        seeds.dedup();
        out.insert(name.clone(), Split { starts, seeds });
    }
    if out.is_empty() {
        bail!("the spec has no splits");
    }
    let mut order: Vec<(&String, &Split)> = out.iter().collect();
    order.sort_by_key(|(_, s)| s.starts[0]);
    for w in order.windows(2) {
        let (a, b) = (w[0], w[1]);
        let last = *a.1.starts.last().unwrap_or(&a.1.starts[0]);
        if last + spec.horizon_days * DAY_MS > b.1.starts[0] {
            bail!(
                "split {}'s last start plus {} days runs past split {}'s first start",
                a.0,
                spec.horizon_days,
                b.0
            );
        }
    }
    Ok(out)
}

fn sha256_of(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    Ok(format!("{:x}", Sha256::digest(&bytes)))
}

/// A trial id as a file-name part.
fn file_part(id: &Value) -> String {
    let s = match id {
        Value::String(s) => s.clone(),
        v => v.to_string(),
    };
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// `fp.<label>.d<H>.<metric>` of each cell that has complete starts and a
/// horizon within the simulated one, `all` included.
pub fn objectives(cells: &[Cell]) -> Value {
    let mut fp = Map::new();
    for c in cells {
        if c.complete == 0 || c.beyond_horizon.is_some() {
            continue;
        }
        let mut m = Map::new();
        for metric in Metric::ALL {
            let st = c.metrics.get(&metric).copied().unwrap_or_default();
            m.insert(metric.name().into(), json!(st.value()));
            if matches!(metric, Metric::Doubled | Metric::Dead) {
                m.insert(format!("{}_min", metric.name()), json!(st.min));
                m.insert(format!("{}_max", metric.name()), json!(st.max));
            }
        }
        for metric in Metric::INTERVAL {
            let iv = c.intervals.get(&metric);
            m.insert(
                format!("{}_lo", metric.name()),
                json!(iv.and_then(|i| i.lo)),
            );
            m.insert(
                format!("{}_hi", metric.name()),
                json!(iv.and_then(|i| i.hi)),
            );
        }
        m.insert("blocks".into(), json!(c.blocks));
        m.insert("n".into(), json!(c.complete));
        let label = fp
            .entry(c.label.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Value::Object(l) = label {
            l.insert(format!("d{}", c.horizon), Value::Object(m));
        }
    }
    // The report leaves `all` out when one label holds every start; copy
    // that label's cells so that `fp.all.*` is still there for a study.
    if !fp.contains_key("all") && fp.len() == 1 {
        let only = fp.values().next().cloned().unwrap_or_default();
        fp.insert("all".into(), only);
    }
    json!({ "fp": fp })
}

struct Scorer {
    base: Value,
    spec: Spec,
    splits: BTreeMap<String, Split>,
    sim: engine_backtest::SimParams,
    data: FpData,
    triggers: Option<triggers::Triggers>,
    labels: BTreeMap<Ms, String>,
    minutes: MinuteStore,
    data_hash: String,
}

impl Scorer {
    fn score(&self, t: &Trial) -> Result<Value> {
        let split = self
            .splits
            .get(&t.split)
            .with_context(|| format!("unknown split {}", t.split))?;
        let mut cfg_json = self.base.clone();
        for (ptr, v) in &t.params {
            // The spec's `coins` labels the records, so the universe stays fixed.
            if ptr.starts_with("/universe") {
                bail!("param {ptr}: the universe is fixed by the spec");
            }
            set_pointer(&mut cfg_json, ptr, v.clone()).map_err(anyhow::Error::msg)?;
        }
        let cfg = StrategyConfig::from_json(&cfg_json.to_string())?;
        match (cfg.entry.spike.as_ref(), &self.triggers) {
            (Some(spec), Some(tr)) => tr
                .admits(spec)
                .context("a parameter the trigger file fixes")?,
            (None, None) => {}
            (Some(_), None) => bail!("an entry.spike config needs the spec's triggers"),
            (None, Some(_)) => bail!("the spec's triggers need an entry.spike config"),
        }
        let plan = fp_run::Plan {
            cfg: &cfg,
            data: &self.data.data,
            base: self.sim.clone(),
            starts: split.starts.clone(),
            seeds: split.seeds.clone(),
            horizon_days: self.spec.horizon_days,
            warmup_days: self.spec.warmup_days,
            variant: self
                .spec
                .variant
                .clone()
                .unwrap_or_else(|| cfg.name.clone()),
            coins: self.spec.coins.clone(),
            sample: self.spec.sample.clone(),
            risk_limits_sha: self.data.risk_limits_sha.clone(),
            triggers_sha: self.triggers.as_ref().map(|t| t.sha256.clone()),
            funding: self.spec.funding.is_some(),
            threads: self.spec.threads,
            keep_fills: false,
        };
        let rec = fp_run::records(&plan, Some(&self.minutes))?;
        let stem = format!("{}_{}_{}", t.split, rec.config_id, file_part(&t.trial_id));
        let meta_text = serde_json::to_string_pretty(&rec.meta)?;
        fs::write(self.spec.records.join(format!("{stem}.csv")), &rec.runs_csv)?;
        fs::write(
            self.spec.records.join(format!("{stem}.meta.json")),
            &meta_text,
        )?;
        let src = Source::parse(&stem, &meta_text, &rec.runs_csv).map_err(anyhow::Error::msg)?;
        let n_events: u64 = src.runs.iter().filter_map(|r| r.entries).sum();
        let provisional = src.runs.iter().filter(|r| r.provisional).count();
        let report = build_report(
            std::slice::from_ref(&src),
            &self.labels,
            &HORIZONS,
            &[],
            true,
            self.spec.bootstrap_seed,
        )
        .map_err(anyhow::Error::msg)?;
        let cells: Vec<Cell> = report
            .tables
            .iter()
            .flat_map(|t| t.configs.iter())
            .flat_map(|c| c.cells.iter().cloned())
            .collect();
        Ok(json!({
            "objectives": objectives(&cells),
            "n_events": n_events,
            "provisional_runs": provisional,
        }))
    }
}

pub fn serve(spec_path: &Path) -> Result<()> {
    let spec: Spec = serde_json::from_str(
        &fs::read_to_string(spec_path).with_context(|| format!("read {}", spec_path.display()))?,
    )
    .context("spec")?;
    let splits = splits(&spec)?;
    let base: Value = serde_json::from_str(
        &fs::read_to_string(&spec.base_config)
            .with_context(|| format!("read {}", spec.base_config.display()))?,
    )
    .context("base_config")?;
    let base_cfg = StrategyConfig::from_json(&base.to_string())?;
    let triggers = match (base_cfg.entry.spike.as_ref(), &spec.triggers) {
        (Some(s), Some(path)) => Some(triggers::load(path, s)?),
        (None, None) => None,
        (Some(_), None) => bail!("an entry.spike base config needs triggers"),
        (None, Some(_)) => bail!("triggers need an entry.spike base config"),
    };
    let mut extra = spec.sim.clone();
    for k in ["max_leverage", "slippage"] {
        if extra.contains_key(k) {
            bail!("set {k} at the spec's top level, not in sim");
        }
    }
    extra.insert("max_leverage".into(), json!(spec.max_leverage));
    extra.insert("slippage".into(), json!(spec.slippage));
    let sim = fp_sim_params(
        &Value::Object(extra),
        spec.capital,
        spec.horizon_days,
        spec.warmup_days,
    )
    .context("spec")?;
    let labels_text = read_text(&spec.labels)?;
    let labels = parse_labels(&labels_text).map_err(anyhow::Error::msg)?;
    let lo = splits
        .values()
        .map(|s| fp_run::warmup_from(&s.starts, spec.warmup_days))
        .min()
        .unwrap_or(0);
    let data_args = DataArgs {
        store: spec.store.clone(),
        instruments: spec.instruments.clone(),
        passivbot_root: spec.passivbot_root.clone(),
        symbols: spec.symbols.clone(),
    };
    let data = fp_data(
        &data_args,
        lo,
        spec.funding.as_deref(),
        spec.risk_limits.as_deref(),
        triggers.as_ref(),
    )?;
    let symbols: Vec<&str> = data
        .data
        .instruments
        .iter()
        .map(|i| i.symbol.as_str())
        .collect();
    let key = json!({
        "data_end": fp_run::data_end(&data.data),
        "symbols": symbols,
        "risk_limits": data.risk_limits_sha,
        "triggers": triggers.as_ref().map(|t| t.sha256.clone()),
        "labels": sha256_of(&spec.labels)?,
        "funding": spec.funding.is_some(),
    });
    let data_hash = format!("{:016x}", blake2b8(key.to_string().as_bytes()));
    fs::create_dir_all(&spec.records)
        .with_context(|| format!("create {}", spec.records.display()))?;
    let scorer = Scorer {
        minutes: MinuteStore::new(&spec.minutes),
        base,
        splits,
        sim,
        data,
        triggers,
        labels,
        data_hash,
        spec,
    };
    eprintln!(
        "pbtb-bt fp-serve: ready ({} symbols, splits {:?})",
        scorer.data.data.instruments.len(),
        scorer.splits.keys().collect::<Vec<_>>()
    );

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
                        o.insert("split".into(), json!(t.split));
                        o.insert(
                            "wall_ms".into(),
                            json!(started.elapsed().as_millis() as u64),
                        );
                        o.insert("data_hash".into(), json!(scorer.data_hash));
                        o.insert("code_version".into(), json!(env!("CARGO_PKG_VERSION")));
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

#[cfg(test)]
mod tests {
    use super::*;
    use engine_backtest::BacktestData;
    use engine_core::domain::market::{Candle, HOUR_MS, Instrument};

    fn spec(dir: &Path, splits: Value) -> Spec {
        serde_json::from_value(json!({
            "store": "s", "instruments": "i", "minutes": dir.join("m"), "labels": "l",
            "base_config": "c", "capital": 100.0, "horizon_days": 180, "warmup_days": 3,
            "max_leverage": 10, "slippage": 0.0, "coins": "AUSDT",
            "splits": splits, "records": dir.join("records"),
        }))
        .unwrap()
    }

    #[test]
    fn splits_may_not_share_a_horizon() {
        let dir = Path::new("/nonexistent");
        let s = spec(
            dir,
            json!({"fit": {"starts": "2024-01-01..2024-06-24", "seeds": "0"},
                   "val": {"starts": "2024-12-23..2025-03-31", "seeds": "0-2"}}),
        );
        assert_eq!(splits(&s).unwrap()["val"].seeds, vec![0, 1, 2]);
        let s = spec(
            dir,
            json!({"fit": {"starts": "2024-01-01..2024-06-24", "seeds": "0"},
                   "val": {"starts": "2024-12-16..2025-03-31", "seeds": "0"}}),
        );
        assert!(splits(&s).is_err());
        let s = spec(
            dir,
            json!({"train": {"starts": "2024-01-01", "seeds": "0"}}),
        );
        assert!(splits(&s).is_err());
    }

    #[test]
    fn a_trial_answers_nested_objectives_and_keeps_its_records() {
        let dir = std::env::temp_dir().join(format!("pbtb-fp-serve-{}", std::process::id()));
        // Two Monday starts on 80 days of a coin falling 1% a day.
        let monday = 4 * DAY_MS + 2800 * 7 * DAY_MS;
        let bars: Vec<Candle> = (0..80 * 24)
            .map(|h| {
                let px = 100.0 * 0.99f64.powf(h as f64 / 24.0);
                Candle {
                    ts: monday - 10 * DAY_MS + h * HOUR_MS,
                    open: px,
                    high: px,
                    low: px,
                    close: px,
                    turnover: 1.0,
                }
            })
            .collect();
        let data = BacktestData {
            triggers: Vec::new(),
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
        let s = spec(
            &dir,
            json!({"fit": {"starts": format!("{monday},{}", monday + 7 * DAY_MS), "seeds": "0-1"}}),
        );
        fs::create_dir_all(&s.records).unwrap();
        let base = json!({
            "version": 1, "name": "t", "side": "short",
            "features": { "rise": { "kind": "rise_from_low", "hours": 2 } },
            "universe": {},
            "score": { "terms": [ { "feature": "rise", "weight": 1.0 } ] },
            "entry": { "top_n": 1 },
            "ladder": { "initial": { "equity_fraction": 1.0 }, "max_legs": 1 },
            "exit": {},
            "risk": { "max_positions": 1 }
        });
        let sim = fp_sim_params(&json!({"max_leverage": 10}), 100.0, 180, 3).unwrap();
        let scorer = Scorer {
            base,
            splits: splits(&s).unwrap(),
            sim,
            data: FpData {
                data,
                risk_limits_sha: None,
            },
            triggers: None,
            labels: BTreeMap::from([
                (monday, "bear".to_string()),
                (monday + 7 * DAY_MS, "bear".to_string()),
            ]),
            minutes: MinuteStore::new(&s.minutes),
            data_hash: "h".into(),
            spec: s,
        };
        let trial = |v: Value| scorer.score(&serde_json::from_value(v).unwrap());
        let r = trial(
            json!({"trial_id": 7, "split": "fit", "stage": "x", "fidelity": null, "seed": 3,
            "params": {"/ladder/initial/equity_fraction": 5.0}}),
        )
        .unwrap();
        // Short 5x from 100 doubles when the price is down 20%, inside 30 days.
        let d30 = &r["objectives"]["fp"]["bear"]["d30"];
        assert_eq!(d30["doubled"], json!(1.0), "{r}");
        assert_eq!(d30["n"], json!(2));
        assert_eq!(d30["doubled_min"], json!(1.0));
        assert!(r["objectives"]["fp"]["all"]["d30"].is_object(), "{r}");
        // 80 days of data complete no 90-day start.
        assert!(r["objectives"]["fp"]["bear"].get("d90").is_none(), "{r}");
        assert_eq!(r["n_events"], json!(4));
        assert_eq!(r["provisional_runs"], json!(4));
        let files: Vec<String> = fs::read_dir(dir.join("records"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(files.len(), 2, "{files:?}");
        assert!(
            files
                .iter()
                .any(|f| f.starts_with("fit_") && f.ends_with("_7.csv"))
        );

        assert!(trial(json!({"trial_id": 8, "split": "val", "params": {}})).is_err());
        assert!(trial(json!({"trial_id": 9, "split": "fit", "params": {"exit": 1}})).is_err());
        let universe =
            json!({"trial_id": 10, "split": "fit", "params": {"/universe/include": ["B"]}});
        assert!(trial(universe).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }
}
