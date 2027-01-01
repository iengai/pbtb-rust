//! `triggers.csv` + `triggers.meta.json` (`docs/FIRST_PASSAGE.md` section 9)
//! for `pbtb-bt fp-run --triggers`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use engine_backtest::TriggerRow;
use engine_core::domain::spike::SymbolFacts;
use engine_core::domain::strategy::{CirculatingRatio, SpikeEntry};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::report::read_text;

const REQUIRED: [&str; 5] = ["ts", "symbol", "price", "due_ts", "due_price"];
/// The watch parameters a config must share with the file.
const WATCH: [&str; 4] = ["rise", "window_seconds", "check_seconds", "delay_seconds"];

/// A trigger file with its meta.
pub struct Triggers {
    pub rows: Vec<TriggerRow>,
    pub sha256: String,
    meta: Value,
    columns: Vec<String>,
}

impl Triggers {
    /// Refuses `spec` when its watch parameters differ from the meta's, or
    /// when it turns on a rule whose column the file lacks.
    pub fn admits(&self, spec: &SpikeEntry) -> Result<()> {
        check_watch(&self.meta, spec)?;
        check_columns(&self.columns, spec)
    }
}

/// `triggers.meta.json` beside `path` (for `x.csv` or `x.csv.gz`: `x.meta.json`).
pub fn meta_path(path: &Path) -> PathBuf {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let stem = name
        .strip_suffix(".gz")
        .unwrap_or(name)
        .strip_suffix(".csv")
        .unwrap_or(name);
    path.with_file_name(format!("{stem}.meta.json"))
}

/// Reads the file for `spec`; see [`Triggers::admits`] for what is refused.
pub fn load(path: &Path, spec: &SpikeEntry) -> Result<Triggers> {
    let meta_file = meta_path(path);
    let meta: Value = serde_json::from_str(
        &std::fs::read_to_string(&meta_file)
            .with_context(|| format!("read {}", meta_file.display()))?,
    )
    .with_context(|| format!("parse {}", meta_file.display()))?;
    let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let (columns, rows) = read_rows(&read_text(path)?)?;
    let t = Triggers {
        rows,
        sha256: format!("{:x}", Sha256::digest(&bytes)),
        meta,
        columns,
    };
    t.admits(spec)?;
    Ok(t)
}

fn check_watch(meta: &Value, spec: &SpikeEntry) -> Result<()> {
    if spec.squeeze_guard.is_some() {
        bail!(
            "entry.spike.squeeze_guard needs live index prices and open interest; a trigger file has neither"
        );
    }
    if spec.max_oi_rise_240m.is_some() {
        bail!("entry.spike.max_oi_rise_240m needs live open interest; a trigger file has none");
    }
    if spec.min_turnover_14d.is_some() {
        bail!(
            "entry.spike.min_turnover_14d needs the market-data bucket's turnover table; a trigger file has no turnover"
        );
    }
    let ours = serde_json::to_value(spec)?;
    for k in WATCH {
        let (a, b) = (meta["watch"][k].as_f64(), ours[k].as_f64());
        if a.is_none() || a != b {
            bail!(
                "trigger meta watch.{k} is {:?}, the config's {:?}: they must be equal",
                meta["watch"][k],
                ours[k]
            );
        }
    }
    // `minute_lows_above` shapes the window low too; absent means none.
    let (a, b) = (
        meta["watch"]["minute_lows_above"].as_f64(),
        ours["minute_lows_above"].as_f64(),
    );
    if a != b {
        bail!(
            "trigger meta watch.minute_lows_above is {a:?}, the config's {b:?}: they must be equal"
        );
    }
    Ok(())
}

fn check_columns(columns: &[String], spec: &SpikeEntry) -> Result<()> {
    let needs = [
        (spec.min_change_24h.is_some(), "change_24h"),
        (spec.min_below_ath.is_some(), "ath"),
        (
            spec.min_circulating_ratio.is_some(),
            match spec.circulating {
                CirculatingRatio::CircRatio => "circ_ratio",
                CirculatingRatio::CircFd => "circ_fd",
            },
        ),
        (spec.copy_trading_only, "copy_trading"),
        (spec.crypto_only, "crypto"),
    ];
    for (on, c) in needs {
        if on && !columns.iter().any(|h| h == c) {
            bail!("the config's spike rules need column {c}, which the trigger file lacks");
        }
    }
    Ok(())
}

/// The rows of a trigger file for `spec`, refused as [`check_columns`] does.
#[cfg(test)]
fn parse(text: &str, spec: &SpikeEntry) -> Result<Vec<TriggerRow>> {
    let (columns, rows) = read_rows(text)?;
    check_columns(&columns, spec)?;
    Ok(rows)
}

/// The header and rows of a trigger file.
fn read_rows(text: &str) -> Result<(Vec<String>, Vec<TriggerRow>)> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let header: Vec<&str> = lines
        .next()
        .context("trigger file is empty")?
        .split(',')
        .map(str::trim)
        .collect();
    let col: BTreeMap<&str, usize> = header.iter().enumerate().map(|(i, c)| (*c, i)).collect();
    if col.len() != header.len() {
        bail!("trigger header names a column twice");
    }
    for c in REQUIRED {
        if !col.contains_key(c) {
            bail!("trigger file lacks column {c}");
        }
    }
    let mut rows = Vec::new();
    for (n, line) in lines.enumerate() {
        let cells: Vec<&str> = line.split(',').map(str::trim).collect();
        if cells.len() != header.len() {
            bail!(
                "trigger row {}: {} cells, header has {}",
                n + 1,
                cells.len(),
                header.len()
            );
        }
        let cell = |c: &str| col.get(c).map(|&i| cells[i]).filter(|v| !v.is_empty());
        let num = |c: &str| -> Result<Option<f64>> {
            cell(c)
                .map(|v| {
                    v.parse::<f64>()
                        .ok()
                        .filter(|x| x.is_finite())
                        .with_context(|| format!("trigger row {}: {c} = {v}", n + 1))
                })
                .transpose()
        };
        let int = |c: &str| -> Result<i64> {
            let v = cell(c).with_context(|| format!("trigger row {}: {c} is empty", n + 1))?;
            v.parse()
                .with_context(|| format!("trigger row {}: {c} = {v}", n + 1))
        };
        let flag = |c: &str| -> Result<Option<bool>> {
            match cell(c) {
                None => Ok(None),
                Some("1") => Ok(Some(true)),
                Some("0") => Ok(Some(false)),
                Some(v) => bail!("trigger row {}: {c} = {v}, not 0 or 1", n + 1),
            }
        };
        let need = |v: Option<f64>, c: &str| {
            v.with_context(|| format!("trigger row {}: {c} is empty", n + 1))
        };
        rows.push(TriggerRow {
            ts: int("ts")?,
            symbol: cell("symbol")
                .with_context(|| format!("trigger row {}: symbol is empty", n + 1))?
                .to_string(),
            price: need(num("price")?, "price")?,
            change_24h: num("change_24h")?,
            facts: SymbolFacts {
                circ_ratio: num("circ_ratio")?,
                circ_fd: num("circ_fd")?,
                ath: num("ath")?,
                copy_trading: flag("copy_trading")?
                    .map(|b| if b { "both" } else { "none" }.to_string()),
                crypto: flag("crypto")?,
            },
            due_ts: int("due_ts")?,
            due_price: need(num("due_price")?, "due_price")?,
        });
    }
    Ok((header.iter().map(|h| h.to_string()).collect(), rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(extra: serde_json::Value) -> SpikeEntry {
        let mut v = serde_json::json!({ "rise": 0.1, "window_seconds": 600, "check_seconds": 3, "delay_seconds": 6 });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(v).unwrap()
    }

    const FILE: &str = "ts,symbol,price,change_24h,ath,crypto,copy_trading,due_ts,due_price,due_source\n\
        1000,AUSDT,1.1,0.3,,1,1,7000,1.12,trades\n\
        2000,BUSDT,2.0,,4.0,0,0,8000,2.02,log\n";

    #[test]
    fn rows_carry_facts_and_empty_cells_stay_unknown() {
        let rows = parse(FILE, &spec(serde_json::json!({}))).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].change_24h, Some(0.3));
        assert_eq!(rows[0].facts.ath, None);
        assert_eq!(rows[0].facts.copy_trading.as_deref(), Some("both"));
        assert_eq!(rows[1].change_24h, None);
        assert_eq!(rows[1].facts.crypto, Some(false));
        assert_eq!((rows[1].due_ts, rows[1].due_price), (8000, 2.02));
    }

    #[test]
    fn a_rule_without_its_column_is_refused() {
        let s = spec(serde_json::json!({ "min_circulating_ratio": 0.6 }));
        let err = parse(FILE, &s).unwrap_err().to_string();
        assert!(err.contains("circ_ratio"), "{err}");
        assert!(parse(FILE, &spec(serde_json::json!({ "min_below_ath": 0.78 }))).is_ok());
        assert!(parse("ts,symbol,price,due_ts\n", &spec(serde_json::json!({}))).is_err());
    }

    #[test]
    fn the_watch_must_match_the_meta() {
        let dir = std::env::temp_dir().join(format!("fp-trig-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let csv = dir.join("triggers.csv");
        std::fs::write(&csv, FILE).unwrap();
        let watch = serde_json::json!({
            "rise": 0.1, "window_seconds": 600, "check_seconds": 3, "delay_seconds": 6
        });
        let write_meta = |w: &serde_json::Value| {
            let m = serde_json::json!({ "watch": w });
            std::fs::write(dir.join("triggers.meta.json"), m.to_string()).unwrap();
        };
        write_meta(&watch);
        let t = load(&csv, &spec(serde_json::json!({}))).unwrap();
        assert_eq!(t.rows.len(), 2);
        let err = load(&csv, &spec(serde_json::json!({ "rise": 0.2 })))
            .err()
            .unwrap();
        assert!(err.to_string().contains("watch.rise"), "{err}");
        let lows = spec(serde_json::json!({ "minute_lows_above": 0.05 }));
        let err = load(&csv, &lows).err().unwrap();
        assert!(err.to_string().contains("minute_lows_above"), "{err}");
        let mut w = watch.clone();
        w["minute_lows_above"] = serde_json::json!(0.05);
        write_meta(&w);
        assert!(load(&csv, &lows).is_ok());
        let guarded = spec(serde_json::json!({
            "minute_lows_above": 0.05, "squeeze_guard": { "max_index_discount": 0.5 }
        }));
        let err = load(&csv, &guarded).err().unwrap();
        assert!(err.to_string().contains("squeeze_guard"), "{err}");
        let floored = spec(serde_json::json!({
            "minute_lows_above": 0.05, "min_turnover_14d": 50.0
        }));
        let err = load(&csv, &floored).err().unwrap();
        assert!(err.to_string().contains("min_turnover_14d"), "{err}");
        let limited = spec(serde_json::json!({
            "minute_lows_above": 0.05, "max_oi_rise_240m": 2.0
        }));
        let err = load(&csv, &limited).err().unwrap();
        assert!(err.to_string().contains("max_oi_rise_240m"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_meta_sits_beside_the_file() {
        assert_eq!(
            meta_path(Path::new("/d/triggers.csv.gz")),
            Path::new("/d/triggers.meta.json")
        );
        assert_eq!(meta_path(Path::new("t.csv")), Path::new("t.meta.json"));
    }
}
