//! The fake exchange's replay candles (passivbot v9 `exchanges/fake.py`), for
//! the line 9 check bins.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{anyhow, bail, Result};
use serde_json::Value;

use super::emas::{Candle, LOG_RANGE_REL_TOLERANCE};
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

fn is_log_range(path: &str) -> bool {
    path.contains("/log_range/")
}

/// Compare a recorded value with the rebuilt one leaf by leaf; log-range
/// leaves match within [`LOG_RANGE_REL_TOLERANCE`] (D30). Counts the compared
/// leaves and appends one `(path, message)` per mismatch.
pub fn diff(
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

/// A mismatch path without its leading `/` and with array indices replaced
/// by `*`, so mismatches group by shape: `/symbols/3/emas/m1/close/0/1` ->
/// `symbols/*/emas/m1/close/*/1`.
pub fn path_class(path: &str) -> String {
    path.split('/')
        .map(|p| if p.parse::<usize>().is_ok() { "*" } else { p })
        .collect::<Vec<_>>()
        .join("/")
}
