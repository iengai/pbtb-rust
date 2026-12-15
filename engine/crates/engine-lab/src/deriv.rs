//! Batch-4 coin factors (factor lab `prereg/batch4.md`): derivatives state
//! from Binance USDT-M public files (premium index, 1h klines, funding,
//! daily metrics) plus the coin's own past label. Batch-5 adds the coin's own
//! past stuck rate (`prereg/batch5.md`).
//!
//! Inputs are tidy tables, one parquet per (dataset, Binance symbol), with
//! the columns the prereg names. A row belongs to the UTC day of its own
//! timestamp; duplicate timestamps keep the last row. The value for day `t`
//! uses rows stamped before `t` 00:00 only. Missing data is NaN, never
//! imputed.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;

use anyhow::{Context, Result, bail};
use arrow_array::cast::AsArray;
use arrow_array::types::{Float64Type, Int64Type, TimestampMillisecondType};
use arrow_array::{Array, RecordBatch};
use arrow_schema::DataType;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;

use crate::panel::DAY_MS;

pub const NAMES: [&str; 18] = [
    "prem_1",
    "prem_7",
    "prem_30",
    "prem_z90",
    "fund_30",
    "fund_neg_7",
    "doi_1",
    "doi_7",
    "doi_30",
    "oi_turn",
    "ls_acct",
    "dls_acct_7",
    "top_pos",
    "top_vs_crowd",
    "tbs_1",
    "tbs_7",
    "tsize_7_30",
    "ownl2_84",
];

const NAN: f64 = f64::NAN;
const MIN_BARS: usize = 22;
const MIN_METRIC_ROWS: usize = 144;
/// Largest |ln(C_binance / C_bybit)| at which both venues' tickers are taken
/// to be the same asset in the same unit.
const IDENTITY_TOL: f64 = 0.03;

/// Minimum valid days of a window of `d` days.
fn min_days(d: usize) -> usize {
    match d {
        3 => 3,
        7 => 6,
        30 => 26,
        90 => 78,
        _ => d,
    }
}

/// Daily aggregates of one Binance symbol; a day absent from a map is not
/// valid for that aggregate.
#[derive(Default)]
pub struct Agg {
    pub p: BTreeMap<i64, f64>,
    /// (QV, TBQ, NT)
    pub flow: BTreeMap<i64, (f64, f64, f64)>,
    /// (FS, FN, FNEG)
    pub fund: BTreeMap<i64, (f64, f64, f64)>,
    pub oi: BTreeMap<i64, f64>,
    pub oiv: BTreeMap<i64, f64>,
    pub lsa: BTreeMap<i64, f64>,
    pub tpp: BTreeMap<i64, f64>,
    /// Close of the last stored kline hour of each day (identity guard).
    pub last_close: BTreeMap<i64, f64>,
}

fn read_batches(path: &Path) -> Result<Vec<RecordBatch>> {
    let f = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let r = ParquetRecordBatchReaderBuilder::try_new(f)?.build()?;
    Ok(r.collect::<Result<Vec<_>, _>>()?)
}

/// Column as f64 (Float64 or Int64 accepted).
fn f64_col(b: &RecordBatch, name: &str) -> Result<Vec<f64>> {
    let c = b
        .column_by_name(name)
        .with_context(|| format!("column {name}"))?;
    let mut v = Vec::with_capacity(c.len());
    match c.data_type() {
        DataType::Float64 => {
            let a = c.as_primitive::<Float64Type>();
            for i in 0..a.len() {
                v.push(if a.is_null(i) { NAN } else { a.value(i) });
            }
        }
        DataType::Int64 => {
            let a = c.as_primitive::<Int64Type>();
            for i in 0..a.len() {
                v.push(if a.is_null(i) { NAN } else { a.value(i) as f64 });
            }
        }
        t => bail!("column {name}: unexpected type {t}"),
    }
    Ok(v)
}

/// Timestamp column in ms (Int64 or Timestamp(ms)); null -> None.
fn ts_col(b: &RecordBatch, name: &str) -> Result<Vec<Option<i64>>> {
    let c = b
        .column_by_name(name)
        .with_context(|| format!("column {name}"))?;
    let mut v = Vec::with_capacity(c.len());
    match c.data_type() {
        DataType::Int64 => {
            let a = c.as_primitive::<Int64Type>();
            for i in 0..a.len() {
                v.push((!a.is_null(i)).then(|| a.value(i)));
            }
        }
        DataType::Timestamp(arrow_schema::TimeUnit::Millisecond, _) => {
            let a = c.as_primitive::<TimestampMillisecondType>();
            for i in 0..a.len() {
                v.push((!a.is_null(i)).then(|| a.value(i)));
            }
        }
        t => bail!("column {name}: unexpected type {t}"),
    }
    Ok(v)
}

/// Rows keyed by timestamp, the last row winning on duplicates.
fn load(path: &Path, ts: &str, cols: &[&str]) -> Result<BTreeMap<i64, Vec<f64>>> {
    let mut out = BTreeMap::new();
    if !path.exists() {
        return Ok(out);
    }
    for b in read_batches(path)? {
        if b.num_rows() == 0 {
            continue;
        }
        let t = ts_col(&b, ts)?;
        let vals: Vec<Vec<f64>> = cols.iter().map(|c| f64_col(&b, c)).collect::<Result<_>>()?;
        for (i, ti) in t.iter().enumerate() {
            if let Some(ti) = ti {
                out.insert(*ti, vals.iter().map(|v| v[i]).collect());
            }
        }
    }
    Ok(out)
}

fn day_of(ts: i64) -> i64 {
    ts.div_euclid(DAY_MS)
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

impl Agg {
    /// Aggregates of one Binance symbol from `<dir>/<dataset>/<symbol>.parquet`.
    pub fn load(dir: &Path, sym: &str) -> Result<Agg> {
        let file = |ds: &str| dir.join(ds).join(format!("{sym}.parquet"));
        let mut a = Agg::default();

        let mut by_day: BTreeMap<i64, Vec<f64>> = BTreeMap::new();
        for (t, r) in load(&file("premium"), "open_time", &["close"])? {
            by_day.entry(day_of(t)).or_default().push(r[0]);
        }
        for (d, v) in by_day {
            if v.len() >= MIN_BARS {
                a.p.insert(d, v.iter().sum::<f64>() / v.len() as f64);
            }
        }

        let mut by_day: BTreeMap<i64, Vec<Vec<f64>>> = BTreeMap::new();
        let kl = load(
            &file("klines"),
            "open_time",
            &["close", "quote_volume", "count", "taker_buy_quote_volume"],
        )?;
        for (t, r) in kl {
            by_day.entry(day_of(t)).or_default().push(r);
        }
        for (d, rows) in by_day {
            a.last_close.insert(d, rows[rows.len() - 1][0]);
            let qv: f64 = rows.iter().map(|r| r[1]).sum();
            let nt: f64 = rows.iter().map(|r| r[2]).sum();
            let tbq: f64 = rows.iter().map(|r| r[3]).sum();
            if rows.len() >= MIN_BARS && qv > 0.0 && nt > 0.0 {
                a.flow.insert(d, (qv, tbq, nt));
            }
        }

        let mut by_day: BTreeMap<i64, Vec<f64>> = BTreeMap::new();
        for (t, r) in load(&file("funding"), "calc_time", &["last_funding_rate"])? {
            by_day.entry(day_of(t)).or_default().push(r[0]);
        }
        for (d, v) in by_day {
            if v.len() >= 2 {
                let neg = v.iter().filter(|x| **x < 0.0).count();
                a.fund
                    .insert(d, (v.iter().sum(), v.len() as f64, neg as f64));
            }
        }

        let fields = [
            "sum_open_interest",
            "sum_open_interest_value",
            "count_long_short_ratio",
            "sum_toptrader_long_short_ratio",
        ];
        let mut by_day: BTreeMap<i64, [Vec<f64>; 4]> = BTreeMap::new();
        for (t, r) in load(&file("metrics"), "create_time", &fields)? {
            let e = by_day.entry(day_of(t)).or_default();
            for (k, v) in r.iter().enumerate() {
                if v.is_finite() && *v > 0.0 {
                    e[k].push(*v);
                }
            }
        }
        for (d, f) in by_day {
            let targets = [&mut a.oi, &mut a.oiv, &mut a.lsa, &mut a.tpp];
            for (vals, m) in f.into_iter().zip(targets) {
                if vals.len() >= MIN_METRIC_ROWS {
                    m.insert(d, median(vals));
                }
            }
        }
        Ok(a)
    }
}

fn finite(x: f64) -> f64 {
    if x.is_finite() { x } else { NAN }
}

/// Values of the valid days among `t-d .. t-1` (day numbers), if at least
/// `min_days(d)` of them are valid.
fn window<V: Copy>(m: &BTreeMap<i64, V>, t: i64, d: usize) -> Option<Vec<V>> {
    let v: Vec<V> = m.range(t - d as i64..t).map(|(_, v)| *v).collect();
    (v.len() >= min_days(d)).then_some(v)
}

fn mean(v: &[f64]) -> f64 {
    v.iter().sum::<f64>() / v.len() as f64
}

fn std1(v: &[f64]) -> f64 {
    let m = mean(v);
    (v.iter().map(|x| (x - m) * (x - m)).sum::<f64>() / (v.len() - 1) as f64).sqrt()
}

fn at(m: &BTreeMap<i64, f64>, d: i64) -> f64 {
    m.get(&d).copied().unwrap_or(NAN)
}

/// F01..F19 for day number `t` (UTC days since epoch); `bybit_close` is the
/// Bybit daily close of day `t - 1` for the identity guard.
pub fn compute_market(a: &Agg, t: i64, bybit_close: Option<f64>) -> [f64; 17] {
    let mut f = [NAN; 17];
    let guard = match (a.last_close.get(&(t - 1)), bybit_close) {
        (Some(&cb), Some(cy)) => (cb / cy).ln().abs() <= IDENTITY_TOL,
        _ => false,
    };
    if !guard {
        return f;
    }
    let mean_p = |d| window(&a.p, t, d).map(|v| mean(&v)).unwrap_or(NAN);
    f[0] = at(&a.p, t - 1);
    f[1] = mean_p(7);
    f[2] = mean_p(30);
    f[3] = window(&a.p, t, 90)
        .map(|v| (mean_p(3) - mean(&v)) / (std1(&v) + 1e-12))
        .unwrap_or(NAN);
    f[4] = window(&a.fund, t, 30)
        .map(|v| v.iter().map(|x| x.0).sum::<f64>() * 30.0 / v.len() as f64)
        .unwrap_or(NAN);
    f[5] = window(&a.fund, t, 7)
        .map(|v| v.iter().map(|x| x.2).sum::<f64>() / v.iter().map(|x| x.1).sum::<f64>())
        .unwrap_or(NAN);
    let oi1 = at(&a.oi, t - 1);
    f[6] = (oi1 / at(&a.oi, t - 2)).ln();
    f[7] = (oi1 / at(&a.oi, t - 8)).ln();
    f[8] = (oi1 / at(&a.oi, t - 31)).ln();
    f[9] = window(&a.flow, t, 7)
        .map(|v| at(&a.oiv, t - 1) / mean(&v.iter().map(|x| x.0).collect::<Vec<_>>()))
        .unwrap_or(NAN);
    let lsa1 = at(&a.lsa, t - 1);
    let tpp1 = at(&a.tpp, t - 1);
    f[10] = lsa1.ln();
    f[11] = (lsa1 / at(&a.lsa, t - 8)).ln();
    f[12] = tpp1.ln();
    f[13] = tpp1.ln() - lsa1.ln();
    f[14] = a
        .flow
        .get(&(t - 1))
        .map(|&(qv, tbq, _)| tbq / qv)
        .unwrap_or(NAN);
    let sums = |d| {
        window(&a.flow, t, d).map(|v| {
            v.iter()
                .fold((0.0, 0.0, 0.0), |s, x| (s.0 + x.0, s.1 + x.1, s.2 + x.2))
        })
    };
    let (s7, s30) = (sums(7), sums(30));
    f[15] = s7.map(|s| s.1 / s.0).unwrap_or(NAN);
    f[16] = match (s7, s30) {
        (Some(a7), Some(a30)) => ((a7.0 / a7.2) / (a30.0 / a30.2)).ln(),
        _ => NAN,
    };
    f.map(finite)
}

/// F20 ownl2_84: mean L2 over start days `t-90 ..= t-7` with a valid label,
/// at least 42 of them.
pub fn own_l2(labels: &BTreeMap<i64, f64>, t: i64) -> f64 {
    let v: Vec<f64> = labels.range(t - 90..=t - 7).map(|(_, v)| *v).collect();
    if v.len() >= 42 { finite(mean(&v)) } else { NAN }
}

/// Batch-5 columns F09 and F10.
pub const OWN_STUCK_NAMES: [&str; 2] = ["own_stuck_28", "own_stuck_84"];

/// Mean of the coin's `L1_stuck` (0 / 1) over start days `t-lo ..= t-7` with
/// a valid label, NaN under `min_n` of them. A 7-day label of start day `t-7`
/// ends at `t` 00:00, so the value is known at `t`.
pub fn own_stuck(stuck: &BTreeMap<i64, f64>, t: i64, lo: i64, min_n: usize) -> f64 {
    let v: Vec<f64> = stuck.range(t - lo..=t - 7).map(|(_, v)| *v).collect();
    if v.len() >= min_n {
        finite(mean(&v))
    } else {
        NAN
    }
}

/// `own_stuck_28` (`t-34 ..= t-7`, at least 14) and `own_stuck_84`
/// (`t-90 ..= t-7`, at least 42).
pub fn own_stuck_pair(stuck: &BTreeMap<i64, f64>, t: i64) -> [f64; 2] {
    [own_stuck(stuck, t, 34, 14), own_stuck(stuck, t, 90, 42)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agg_with_close(t: i64) -> Agg {
        let mut a = Agg::default();
        a.last_close.insert(t - 1, 100.0);
        a
    }

    #[test]
    fn identity_guard_blocks_other_assets() {
        let mut a = agg_with_close(200);
        a.p.insert(199, 0.001);
        assert_eq!(compute_market(&a, 200, Some(101.0))[0], 0.001);
        assert!(compute_market(&a, 200, Some(110.0))[0].is_nan());
        assert!(compute_market(&a, 200, None)[0].is_nan());
    }

    #[test]
    fn windows_need_enough_valid_days_and_exclude_day_t() {
        let mut a = agg_with_close(200);
        for d in 193..200 {
            a.p.insert(d, 1.0);
        }
        a.p.insert(200, 99.0);
        assert_eq!(compute_market(&a, 200, Some(100.0))[1], 1.0);
        a.p.remove(&193);
        a.p.remove(&194);
        assert!(compute_market(&a, 200, Some(100.0))[1].is_nan());
    }

    #[test]
    fn funding_carry_scales_to_30_days() {
        let mut a = agg_with_close(200);
        for d in 170..200 {
            if d != 170 {
                a.fund
                    .insert(d, (0.0003, 3.0, if d % 2 == 0 { 1.0 } else { 0.0 }));
            }
        }
        let f = compute_market(&a, 200, Some(100.0));
        assert!((f[4] - 0.0003 * 30.0).abs() < 1e-12);
        // last 7 days 193..199: negatives on 194, 196, 198 -> 3 of 21 rows.
        assert!((f[5] - 3.0 / 21.0).abs() < 1e-12);
    }

    #[test]
    fn own_label_window_and_minimum() {
        let mut l = BTreeMap::new();
        for d in 110..=193 {
            l.insert(d, 0.01);
        }
        l.insert(194, 5.0); // start day t-6: excluded
        assert!((own_l2(&l, 200) - 0.01).abs() < 1e-12);
        let few: BTreeMap<i64, f64> = (150..=190).map(|d| (d, 0.01)).collect();
        assert!(own_l2(&few, 200).is_nan());
    }

    #[test]
    fn own_stuck_windows_and_minimums() {
        let mut s = BTreeMap::new();
        for d in 110..=193 {
            s.insert(d, if d >= 166 { 1.0 } else { 0.0 });
        }
        s.insert(194, 1.0); // start day t-6: excluded
        let [s28, s84] = own_stuck_pair(&s, 200);
        // 166..=193 are all stuck: 28 of 28; over 110..=193: 28 of 84.
        assert!((s28 - 1.0).abs() < 1e-12);
        assert!((s84 - 28.0 / 84.0).abs() < 1e-12);
        let few: BTreeMap<i64, f64> = (181..=193).map(|d| (d, 0.0)).collect();
        assert!(own_stuck(&few, 200, 34, 14).is_nan());
        let enough: BTreeMap<i64, f64> = (180..=193).map(|d| (d, 0.0)).collect();
        assert_eq!(own_stuck(&enough, 200, 34, 14), 0.0);
        assert!(own_stuck(&enough, 200, 90, 42).is_nan());
    }

    #[test]
    fn median_even_and_odd() {
        assert_eq!(median(vec![3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(vec![4.0, 1.0, 2.0, 3.0]), 2.5);
    }
}
