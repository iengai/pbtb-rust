//! The fake exchange's replay candles (passivbot v9 `exchanges/fake.py`), for
//! the line 9 check bins.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{anyhow, bail, Result};
use serde_json::Value;

use super::emas::Candle;
use crate::mock_exchange::read_npy_rows;

/// The fake exchange's replay timeline: the union of every symbol's
/// timestamps, a missing minute being a flat zero-volume candle at the
/// previous close.
pub fn replay_candles(scenario: &Value) -> Result<BTreeMap<String, Vec<Candle>>> {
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
