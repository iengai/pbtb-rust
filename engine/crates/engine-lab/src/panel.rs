//! The label panel: one row per (day, coin) with enough history, carrying the
//! tradable-pool flag, the bear-day flag, the research split and the TM-lite
//! labels of both variants. Factors computed at day `t` may use only bars
//! that closed by `t` 00:00 UTC; labels use the `horizon` bars from `t` on (168 by default).

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use arrow_array::builder::{
    BooleanBuilder, Date32Builder, Float64Builder, StringBuilder, UInt8Builder, UInt16Builder,
    UInt32Builder,
};
use arrow_array::{ArrayRef, RecordBatch};
use arrow_schema::{DataType, Field, Schema};
use parquet::arrow::ArrowWriter;
use parquet::basic::{Compression, ZstdLevel};
use parquet::file::properties::WriterProperties;
use rayon::prelude::*;

use crate::calendar::{Split, split_of};
use crate::tm::{Bar, Indicators, Labels, Params, simulate};

pub const DAY_MS: i64 = 86_400_000;
pub const HOUR_MS: i64 = 3_600_000;
pub const HORIZON: usize = 168;
pub const MIN_HISTORY_BARS: usize = 720;
pub const POOL_SIZE: usize = 200;
const POOL_MIN_AGE_DAYS: i64 = 30;
const TURNOVER_DAYS: i64 = 30;

/// One coin's hourly series.
pub struct Series {
    pub symbol: String,
    pub ts: Vec<i64>,
    pub bars: Vec<Bar>,
    pub turnover: Vec<f64>,
    /// Base-asset volume; 0 on a filled bar.
    pub volume: Vec<f64>,
    /// False for an hour the store lacks (a filled flat bar).
    pub real: Vec<bool>,
    pub launch_ms: i64,
    pub delivery_ms: i64,
}

impl Series {
    /// Builds a gap-free hourly series: an hour the store lacks becomes a
    /// flat bar at the previous close with no turnover, so bar indices are
    /// time (168 bars = 7 days) for labels, history counts and indicators.
    pub fn from_rows(symbol: &str, rows: &[[f64; 7]], launch_ms: i64, delivery_ms: i64) -> Series {
        let mut s = Series {
            symbol: symbol.to_string(),
            ts: Vec::with_capacity(rows.len()),
            bars: Vec::with_capacity(rows.len()),
            turnover: Vec::with_capacity(rows.len()),
            volume: Vec::with_capacity(rows.len()),
            real: Vec::with_capacity(rows.len()),
            launch_ms,
            delivery_ms,
        };
        for r in rows {
            let ts = r[0] as i64;
            if let (Some(&last), Some(prev)) = (s.ts.last(), s.bars.last().copied()) {
                let mut t = last + HOUR_MS;
                while t < ts {
                    s.ts.push(t);
                    s.bars.push(Bar {
                        o: prev.c,
                        h: prev.c,
                        l: prev.c,
                        c: prev.c,
                    });
                    s.turnover.push(0.0);
                    s.volume.push(0.0);
                    s.real.push(false);
                    t += HOUR_MS;
                }
            }
            s.ts.push(ts);
            s.bars.push(Bar {
                o: r[1],
                h: r[2],
                l: r[3],
                c: r[4],
            });
            s.turnover.push(r[6]);
            s.volume.push(r[5]);
            s.real.push(true);
        }
        s
    }

    /// The series ends because the coin was delisted (its last bar is within
    /// a day of the delivery time), not because the data stops.
    fn ends_at_delivery(&self) -> bool {
        self.delivery_ms > 0
            && self
                .ts
                .last()
                .is_some_and(|&t| t + HOUR_MS >= self.delivery_ms - DAY_MS)
    }
}

pub struct Row {
    pub day: i64,
    pub symbol: Arc<str>,
    pub eligible: bool,
    pub turnover_30d: f64,
    pub gated: Option<Labels>,
    pub forced: Option<Labels>,
}

/// Labels for every day of one coin from `first_day` to `last_day`.
pub fn coin_rows(
    s: &Series,
    p: &Params,
    horizon: usize,
    first_day: i64,
    last_day: i64,
) -> Vec<Row> {
    if s.bars.len() < MIN_HISTORY_BARS + 1 {
        return Vec::new();
    }
    let ind = Indicators::new(&s.bars, p);
    let mut prefix = Vec::with_capacity(s.turnover.len() + 1);
    prefix.push(0.0);
    for t in &s.turnover {
        prefix.push(prefix.last().unwrap() + t.max(0.0));
    }
    let delivered = s.ends_at_delivery();
    let sym: Arc<str> = Arc::from(s.symbol.as_str());
    let launch = if s.launch_ms > 0 {
        s.launch_ms
    } else {
        s.ts[0]
    };
    let mut out = Vec::new();
    let mut day = first_day.max(s.ts[0] - s.ts[0].rem_euclid(DAY_MS));
    while day <= last_day {
        if let Ok(idx) = s.ts.binary_search(&day)
            && idx >= MIN_HISTORY_BARS
        {
            let lo = s.ts.partition_point(|&t| t < day - TURNOVER_DAYS * DAY_MS);
            out.push(Row {
                day,
                symbol: sym.clone(),
                eligible: launch <= day - POOL_MIN_AGE_DAYS * DAY_MS,
                turnover_30d: prefix[idx] - prefix[lo],
                gated: simulate(&s.bars, &ind, p, idx, horizon, false, delivered),
                forced: simulate(&s.bars, &ind, p, idx, horizon, true, delivered),
            });
        }
        day += DAY_MS;
    }
    out
}

/// Rank by 30d turnover among eligible coins of each day (1 = largest).
pub fn pool_ranks(rows: &[Row]) -> Vec<Option<u32>> {
    let mut by_day: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    for (i, r) in rows.iter().enumerate() {
        if r.eligible {
            by_day.entry(r.day).or_default().push(i);
        }
    }
    let mut rank = vec![None; rows.len()];
    for idx in by_day.values_mut() {
        idx.sort_by(|&a, &b| rows[b].turnover_30d.total_cmp(&rows[a].turnover_30d));
        for (k, &i) in idx.iter().enumerate() {
            rank[i] = Some(k as u32 + 1);
        }
    }
    rank
}

pub fn build(
    series: &[Series],
    p: &Params,
    horizon: usize,
    first_day: i64,
    last_day: i64,
) -> Vec<Row> {
    let mut rows: Vec<Row> = series
        .par_iter()
        .flat_map_iter(|s| coin_rows(s, p, horizon, first_day, last_day))
        .collect();
    rows.sort_by(|a, b| a.day.cmp(&b.day).then_with(|| a.symbol.cmp(&b.symbol)));
    rows
}

struct LabelCols {
    valid: BooleanBuilder,
    truncated: BooleanBuilder,
    entered: BooleanBuilder,
    stuck: BooleanBuilder,
    sev: Float64Builder,
    pnl: Float64Builder,
    tip: Float64Builder,
    mae: Float64Builder,
    n_entries: UInt32Builder,
    n_closes: UInt32Builder,
    r_max: Float64Builder,
    r_end: Float64Builder,
    hsl_hit: BooleanBuilder,
}

impl LabelCols {
    fn new() -> Self {
        LabelCols {
            valid: BooleanBuilder::new(),
            truncated: BooleanBuilder::new(),
            entered: BooleanBuilder::new(),
            stuck: BooleanBuilder::new(),
            sev: Float64Builder::new(),
            pnl: Float64Builder::new(),
            tip: Float64Builder::new(),
            mae: Float64Builder::new(),
            n_entries: UInt32Builder::new(),
            n_closes: UInt32Builder::new(),
            r_max: Float64Builder::new(),
            r_end: Float64Builder::new(),
            hsl_hit: BooleanBuilder::new(),
        }
    }

    fn push(&mut self, l: Option<&Labels>) {
        self.valid.append_value(l.is_some());
        match l {
            Some(l) => {
                self.truncated.append_value(l.truncated);
                self.entered.append_value(l.entered);
                self.stuck.append_value(l.stuck);
                self.sev.append_value(l.sev);
                self.pnl.append_value(l.pnl);
                self.tip.append_value(l.tip);
                self.mae.append_value(l.mae);
                self.n_entries.append_value(l.n_entries);
                self.n_closes.append_value(l.n_closes);
                self.r_max.append_value(l.r_max);
                self.r_end.append_value(l.r_end);
                self.hsl_hit.append_value(l.hsl_hit);
            }
            None => {
                self.truncated.append_null();
                self.entered.append_null();
                self.stuck.append_null();
                self.sev.append_null();
                self.pnl.append_null();
                self.tip.append_null();
                self.mae.append_null();
                self.n_entries.append_null();
                self.n_closes.append_null();
                self.r_max.append_null();
                self.r_end.append_null();
                self.hsl_hit.append_null();
            }
        }
    }

    fn finish(mut self, suffix: &str, fields: &mut Vec<Field>, cols: &mut Vec<ArrayRef>) {
        let mut add = |name: &str, dt: DataType, a: ArrayRef| {
            fields.push(Field::new(format!("{name}{suffix}"), dt, true));
            cols.push(a);
        };
        add("valid", DataType::Boolean, Arc::new(self.valid.finish()));
        add(
            "truncated",
            DataType::Boolean,
            Arc::new(self.truncated.finish()),
        );
        add(
            "entered",
            DataType::Boolean,
            Arc::new(self.entered.finish()),
        );
        add("L1_stuck", DataType::Boolean, Arc::new(self.stuck.finish()));
        add("L1_sev", DataType::Float64, Arc::new(self.sev.finish()));
        add("L2_pnl", DataType::Float64, Arc::new(self.pnl.finish()));
        add("L3_tip", DataType::Float64, Arc::new(self.tip.finish()));
        add("L4_mae", DataType::Float64, Arc::new(self.mae.finish()));
        add(
            "n_entries",
            DataType::UInt32,
            Arc::new(self.n_entries.finish()),
        );
        add(
            "n_closes",
            DataType::UInt32,
            Arc::new(self.n_closes.finish()),
        );
        add("r_max", DataType::Float64, Arc::new(self.r_max.finish()));
        add("r_end", DataType::Float64, Arc::new(self.r_end.finish()));
        add(
            "hsl_hit",
            DataType::Boolean,
            Arc::new(self.hsl_hit.finish()),
        );
    }
}

/// Writes `<out>/year=YYYY.parquet`, one file per calendar year of `day`.
pub fn write(
    out: &Path,
    rows: &[Row],
    ranks: &[Option<u32>],
    bear: &BTreeMap<i64, bool>,
    purge_days: i64,
) -> Result<BTreeMap<i32, usize>> {
    fs::create_dir_all(out)?;
    let mut by_year: BTreeMap<i32, Vec<usize>> = BTreeMap::new();
    for (i, r) in rows.iter().enumerate() {
        by_year.entry(year_of(r.day)).or_default().push(i);
    }
    let mut counts = BTreeMap::new();
    for (year, idx) in by_year {
        let mut date = Date32Builder::new();
        let mut symbol = StringBuilder::new();
        let mut in_pool = BooleanBuilder::new();
        let mut rank = UInt16Builder::new();
        let mut is_bear = BooleanBuilder::new();
        let mut split = UInt8Builder::new();
        let mut g = LabelCols::new();
        let mut f = LabelCols::new();
        for &i in &idx {
            let r = &rows[i];
            date.append_value((r.day / DAY_MS) as i32);
            symbol.append_value(&*r.symbol);
            in_pool.append_value(ranks[i].is_some_and(|k| k as usize <= POOL_SIZE));
            match ranks[i] {
                Some(k) => rank.append_value(k.min(u16::MAX as u32) as u16),
                None => rank.append_null(),
            }
            match bear.get(&r.day) {
                Some(&b) => is_bear.append_value(b),
                None => is_bear.append_null(),
            }
            split.append_value(match split_of(r.day, purge_days) {
                Split::Discovery => 0,
                Split::Confirm => 1,
                Split::QuasiVault => 2,
                Split::Vault => 3,
                Split::Purged => 255,
            });
            g.push(r.gated.as_ref());
            f.push(r.forced.as_ref());
        }
        let mut fields = vec![
            Field::new("date", DataType::Date32, false),
            Field::new("symbol", DataType::Utf8, false),
            Field::new("in_pool", DataType::Boolean, false),
            Field::new("turnover_rank_30d", DataType::UInt16, true),
            Field::new("bear", DataType::Boolean, true),
            Field::new("split", DataType::UInt8, false),
        ];
        let mut cols: Vec<ArrayRef> = vec![
            Arc::new(date.finish()),
            Arc::new(symbol.finish()),
            Arc::new(in_pool.finish()),
            Arc::new(rank.finish()),
            Arc::new(is_bear.finish()),
            Arc::new(split.finish()),
        ];
        g.finish("", &mut fields, &mut cols);
        f.finish("_f", &mut fields, &mut cols);
        let batch = RecordBatch::try_new(Arc::new(Schema::new(fields)), cols)?;
        let props = WriterProperties::builder()
            .set_compression(Compression::ZSTD(ZstdLevel::try_new(3)?))
            .build();
        let path = out.join(format!("year={year}.parquet"));
        let file = File::create(&path).with_context(|| format!("create {}", path.display()))?;
        let mut w = ArrowWriter::try_new(file, batch.schema(), Some(props))?;
        w.write(&batch)?;
        w.close()?;
        counts.insert(year, idx.len());
    }
    Ok(counts)
}

/// Writes `<out>/year=YYYY.parquet` of (date, symbol, one f64 column per
/// name); NaN marks a factor that is not defined for that coin-day.
pub fn write_factors<const N: usize>(
    out: &Path,
    rows: &[(i64, String, [f64; N])],
    names: &[&str; N],
) -> Result<BTreeMap<i32, usize>> {
    fs::create_dir_all(out)?;
    let mut by_year: BTreeMap<i32, Vec<usize>> = BTreeMap::new();
    for (i, r) in rows.iter().enumerate() {
        by_year.entry(year_of(r.0)).or_default().push(i);
    }
    let mut counts = BTreeMap::new();
    for (year, idx) in by_year {
        let mut date = Date32Builder::new();
        let mut symbol = StringBuilder::new();
        let mut cols: Vec<Float64Builder> =
            (0..names.len()).map(|_| Float64Builder::new()).collect();
        for &i in &idx {
            let (day, sym, f) = &rows[i];
            date.append_value((day / DAY_MS) as i32);
            symbol.append_value(sym);
            for (b, v) in cols.iter_mut().zip(f) {
                b.append_value(*v);
            }
        }
        let mut fields = vec![
            Field::new("date", DataType::Date32, false),
            Field::new("symbol", DataType::Utf8, false),
        ];
        let mut arrays: Vec<ArrayRef> = vec![Arc::new(date.finish()), Arc::new(symbol.finish())];
        for (name, mut b) in names.iter().zip(cols) {
            fields.push(Field::new(*name, DataType::Float64, false));
            arrays.push(Arc::new(b.finish()));
        }
        let batch = RecordBatch::try_new(Arc::new(Schema::new(fields)), arrays)?;
        let props = WriterProperties::builder()
            .set_compression(Compression::ZSTD(ZstdLevel::try_new(3)?))
            .build();
        let path = out.join(format!("year={year}.parquet"));
        let file = File::create(&path).with_context(|| format!("create {}", path.display()))?;
        let mut w = ArrowWriter::try_new(file, batch.schema(), Some(props))?;
        w.write(&batch)?;
        w.close()?;
        counts.insert(year, idx.len());
    }
    Ok(counts)
}

/// Gregorian year of a UTC day start in ms.
pub fn year_of(day_ms: i64) -> i32 {
    // Days since 1970-01-01 to civil date (Howard Hinnant's algorithm).
    let z = day_ms.div_euclid(DAY_MS) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2)) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gaps_become_flat_bars() {
        let rows = [
            [0.0, 1.0, 2.0, 0.5, 1.5, 1.0, 10.0],
            [3.0 * HOUR_MS as f64, 2.0, 3.0, 1.0, 2.5, 1.0, 20.0],
        ];
        let s = Series::from_rows("X", &rows, 0, 0);
        assert_eq!(s.ts, vec![0, HOUR_MS, 2 * HOUR_MS, 3 * HOUR_MS]);
        assert_eq!(s.bars[1].h, 1.5);
        assert_eq!(s.turnover, vec![10.0, 0.0, 0.0, 20.0]);
    }

    #[test]
    fn years() {
        assert_eq!(year_of(0), 1970);
        assert_eq!(year_of(1_704_067_200_000), 2024); // 2024-01-01
        assert_eq!(year_of(1_704_067_200_000 - DAY_MS), 2023);
    }

    #[test]
    fn ranks_per_day() {
        let mk = |day, sym: &str, eligible, t| Row {
            day,
            symbol: Arc::from(sym),
            eligible,
            turnover_30d: t,
            gated: None,
            forced: None,
        };
        let rows = vec![
            mk(0, "A", true, 5.0),
            mk(0, "B", true, 9.0),
            mk(0, "C", false, 99.0),
            mk(DAY_MS, "A", true, 1.0),
        ];
        assert_eq!(pool_ranks(&rows), vec![Some(2), Some(1), None, Some(1)]);
    }
}
