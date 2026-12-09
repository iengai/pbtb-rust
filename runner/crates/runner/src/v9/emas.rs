//! Line-9 EMA inputs (D30): passivbot v9's candle manager
//! `_ema_from_completed_window`, `_ema_metric_series` and the RMS reader.
//!
//! - Candles are stored as the candle manager's `CANDLE_DTYPE` (OHLCV
//!   float32): [`Candle::new`] rounds through `f32`.
//! - A value folds the last `ceil(2 * span)` rows of the window it is given.
//!   [`Fold::Last`] is `ema_last` (close, quote volume, forager log range);
//!   [`Fold::BiasCorrected`] the numerator/denominator fold (strategy log
//!   range, 1m and 1h).
//! - [`EmaCache`] continues a cached value with the rows after its last end
//!   when the rows it already folded are unchanged, exactly like the live
//!   candle manager; otherwise it folds the window afresh.

use passivbot_rust::rms_directionality::{signed_rms, warmup_returns};
use passivbot_rust::utils::ema_last_f64;
use std::collections::HashMap;

/// How far a log-range EMA may differ from passivbot's. numpy's `np.log` is
/// CPU-dispatched (its AVX-512F kernel differs from libm in the last bit for a
/// few percent of inputs), so two Python hosts already disagree at this level;
/// the runner uses `f64::ln` (D30).
pub const LOG_RANGE_REL_TOLERANCE: f64 = 1e-13;

/// One candle as the candle manager stores it: `ts` and float32 OHLCV.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Candle {
    pub ts: u64,
    pub o: f32,
    pub h: f32,
    pub l: f32,
    pub c: f32,
    pub bv: f32,
}

impl Candle {
    /// `[ts, o, h, l, c, v]` narrowed to float32 like `CANDLE_DTYPE`.
    pub fn new(row: [f64; 6]) -> Self {
        Self {
            ts: row[0] as u64,
            o: row[1] as f32,
            h: row[2] as f32,
            l: row[3] as f32,
            c: row[4] as f32,
            bv: row[5] as f32,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Metric {
    Close,
    /// `bv * (h + l + c) / 3` (`qv`).
    QuoteVolume,
    /// `ln(max(h, 1e-12) / max(l, 1e-12))`.
    LogRange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Fold {
    /// `ema_last`: normalised bootstrap, then `(1 - a) * v + a * x` per new sample.
    Last,
    /// Bias-corrected numerator / denominator (metric `log_range`).
    BiasCorrected,
}

/// `_ema_metric_series`, in the candle manager's f64 arithmetic.
pub fn series(metric: Metric, rows: &[Candle]) -> Vec<f64> {
    rows.iter()
        .map(|r| {
            let (h, l, c) = (r.h as f64, r.l as f64, r.c as f64);
            match metric {
                Metric::Close => c,
                Metric::QuoteVolume => r.bv as f64 * (h + l + c) / 3.0,
                Metric::LogRange => (np_maximum(h, 1e-12) / np_maximum(l, 1e-12)).ln(),
            }
        })
        .collect()
}

/// `np.maximum`: a NaN operand gives NaN (`f64::max` would drop it), so a NaN
/// high or low makes the sample NaN and the fold skips it.
fn np_maximum(x: f64, floor: f64) -> f64 {
    if x.is_nan() {
        x
    } else {
        x.max(floor)
    }
}

pub fn window_len(span: f64) -> usize {
    ((2.0 * span).ceil() as usize).max(1)
}

fn alpha(span: f64) -> f64 {
    (2.0 / (span + 1.0)).min(1.0)
}

/// Bias-corrected fold of `samples` continuing from `(numerator, denominator)`.
fn fold_bias(samples: &[f64], alpha: f64, mut num: f64, mut den: f64) -> (f64, f64) {
    for &x in samples {
        if x.is_finite() {
            num = alpha * x + (1.0 - alpha) * num;
            den = alpha + (1.0 - alpha) * den;
        }
    }
    (num, den)
}

/// The fresh fold of a window (no cached state).
pub fn fresh(values: &[f64], span: f64, fold: Fold) -> f64 {
    let start = values.len().saturating_sub(window_len(span));
    match fold {
        Fold::Last => ema_last_f64(values, span),
        Fold::BiasCorrected => {
            let (num, den) = fold_bias(&values[start..], alpha(span), 0.0, 0.0);
            if den != 0.0 {
                num / den
            } else {
                f64::NAN
            }
        }
    }
}

/// Signed RMS directionality over the last `warmup_returns(span) + 1` closes
/// of `rows` (`CandlestickManager.get_rms_emas`). `None` while that history
/// is short or has a gap: Python only scores a run of consecutive 1m
/// candles, and choosing an older complete run is the caller's business.
pub fn signed_rms_directionality(rows: &[Candle], span: f64) -> Option<f64> {
    const ONE_MIN_MS: u64 = 60_000;
    let count = warmup_returns(span).ok()? + 1;
    if rows.len() < count {
        return None;
    }
    let run = &rows[rows.len() - count..];
    if run.windows(2).any(|w| w[1].ts != w[0].ts + ONE_MIN_MS) {
        return None;
    }
    let closes: Vec<f64> = run.iter().map(|r| r.c as f64).collect();
    signed_rms(&closes, span).ok()
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EmaKey {
    pub metric: Metric,
    pub fold: Fold,
    span_bits: u64,
    pub period_ms: u64,
}

impl EmaKey {
    pub fn new(metric: Metric, fold: Fold, span: f64, period_ms: u64) -> Self {
        Self {
            metric,
            fold,
            span_bits: span.to_bits(),
            period_ms,
        }
    }

    pub fn span(&self) -> f64 {
        f64::from_bits(self.span_bits)
    }
}

#[derive(Debug, Clone)]
struct Entry {
    value: f64,
    end_ts: u64,
    /// The last `ceil(2 * span)` rows of the window last folded (`_ema_inputs`).
    inputs: Vec<Candle>,
    /// Numerator / denominator of the bias-corrected fold (`_ema_bias_state`).
    bias: Option<(f64, f64)>,
}

/// Per-symbol EMA cache with the live candle manager's continuation rule.
#[derive(Debug, Default, Clone)]
pub struct EmaCache {
    entries: HashMap<EmaKey, Entry>,
}

impl EmaCache {
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn retain(&mut self, keep: impl Fn(&EmaKey) -> bool) {
        self.entries.retain(|k, _| keep(k));
    }

    /// The value of `key` for the window `rows` (ascending, ending at the last
    /// completed bucket `end_ts`), continuing the cached value when the rows
    /// it already folded are unchanged. Rows before the last discontinuity of
    /// the window are dropped first, as the candle manager does off the fake
    /// exchange. A non-finite result is returned but not cached.
    pub fn value(&mut self, key: &EmaKey, rows: &[Candle], end_ts: u64) -> f64 {
        let period = key.period_ms;
        let rows = match rows.windows(2).rposition(|w| w[1].ts != w[0].ts + period) {
            Some(i) => &rows[i + 1..],
            None => rows,
        };
        let span = key.span();
        let a = alpha(span);
        let values = series(key.metric, rows);
        let n = window_len(span);
        let mut continued: Option<(f64, Option<(f64, f64)>)> = None;
        if let (Some(prev), Some(first)) = (self.entries.get(key), rows.first()) {
            if prev.value.is_finite() && end_ts >= prev.end_ts && !prev.inputs.is_empty() {
                let old_prefix: Vec<&Candle> = prev
                    .inputs
                    .iter()
                    .filter(|r| r.ts >= first.ts && r.ts <= prev.end_ts)
                    .collect();
                let prefix: Vec<&Candle> = rows.iter().filter(|r| r.ts <= prev.end_ts).collect();
                let unchanged = !old_prefix.is_empty()
                    && !prefix.is_empty()
                    && (end_ts > prev.end_ts || first.ts == prev.inputs[0].ts)
                    && prefix.last().map(|r| r.ts) == Some(prev.end_ts)
                    && old_prefix == prefix;
                let suffix_start = rows.partition_point(|r| r.ts <= prev.end_ts);
                let suffix = &rows[suffix_start..];
                let contiguous = suffix.first().is_none_or(|r| r.ts == prev.end_ts + period)
                    && suffix.windows(2).all(|w| w[1].ts == w[0].ts + period);
                if unchanged && contiguous {
                    let new = &values[suffix_start..];
                    continued = match (key.fold, prev.bias) {
                        (Fold::BiasCorrected, Some((num, den))) => {
                            let (num, den) = fold_bias(new, a, num, den);
                            Some((num / den, Some((num, den))))
                        }
                        (Fold::BiasCorrected, None) => None,
                        (Fold::Last, _) => {
                            let mut v = prev.value;
                            for &x in new.iter().filter(|x| x.is_finite()) {
                                v = (1.0 - a) * v + a * x;
                            }
                            Some((v, None))
                        }
                    };
                }
            }
        }
        let (value, bias) = continued.unwrap_or_else(|| match key.fold {
            Fold::Last => (fresh(&values, span, Fold::Last), None),
            Fold::BiasCorrected => {
                let start = values.len().saturating_sub(n);
                let (num, den) = fold_bias(&values[start..], a, 0.0, 0.0);
                let v = if den != 0.0 { num / den } else { f64::NAN };
                (v, Some((num, den)))
            }
        });
        if value.is_finite() {
            let start = rows.len().saturating_sub(n);
            self.entries.insert(
                key.clone(),
                Entry {
                    value,
                    end_ts,
                    inputs: rows[start..].to_vec(),
                    bias,
                },
            );
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn nan_high_is_skipped_and_rms_needs_a_gap_free_run() {
        let mut c = Candle::new([0.0, 1.0, 1.1, 0.9, 1.0, 5.0]);
        c.h = f32::NAN;
        assert!(series(Metric::LogRange, &[c])[0].is_nan());
        let span = 30.0;
        let count = warmup_returns(span).unwrap() + 1;
        let mut rows: Vec<Candle> = (0..count as u64)
            .map(|i| {
                Candle::new([
                    (i * 60_000) as f64,
                    1.0,
                    1.1,
                    0.9,
                    1.0 + i as f64 * 1e-3,
                    5.0,
                ])
            })
            .collect();
        assert!(signed_rms_directionality(&rows, span).is_some());
        rows[1].ts += 1;
        assert_eq!(signed_rms_directionality(&rows, span), None);
    }

    /// `tests/fixtures/emas/v9_continuation.json`, written by passivbot v9's
    /// own `_ema_from_completed_window` (`tools/v9_ema_fixtures.py`): fresh
    /// folds, continuation by one and several candles, an unchanged end, a
    /// revised folded candle and an internal gap, for each fold.
    #[test]
    fn continuation_matches_passivbot() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/emas/v9_continuation.json"
        );
        // serde_json here parses without float_roundtrip (D8); the candles and
        // expectations must be the exact f64s passivbot wrote.
        let fixture: Value =
            crate::jsonexact::parse_exact(&std::fs::read_to_string(path).unwrap()).unwrap();
        let table: Vec<Candle> = fixture["candles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                let v: Vec<f64> = r
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|x| x.as_f64().unwrap())
                    .collect();
                Candle::new([v[0], v[1], v[2], v[3], v[4], v[5]])
            })
            .collect();
        let mut caches: HashMap<String, EmaCache> = HashMap::new();
        let mut checked = 0;
        for call in fixture["calls"].as_array().unwrap() {
            let name = call["metric"].as_str().unwrap();
            let (metric, fold) = match name {
                "close" => (Metric::Close, Fold::Last),
                "qv" => (Metric::QuoteVolume, Fold::Last),
                "log_range" => (Metric::LogRange, Fold::BiasCorrected),
                "forager_log_range" => (Metric::LogRange, Fold::Last),
                other => panic!("unknown metric {other}"),
            };
            let key = EmaKey::new(metric, fold, call["span"].as_f64().unwrap(), 60_000);
            let rows: Vec<Candle> = call["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| table[i.as_u64().unwrap() as usize])
                .collect();
            let got = caches.entry(name.to_string()).or_default().value(
                &key,
                &rows,
                call["end_ts"].as_u64().unwrap(),
            );
            let want = call["expected"].as_f64().unwrap();
            let equal = match metric {
                Metric::LogRange => ((got - want) / want).abs() <= LOG_RANGE_REL_TOLERANCE,
                _ => got.to_bits() == want.to_bits(),
            };
            assert!(
                equal,
                "{name} {} at {}: {got} != {want}",
                call["kind"], call["end_ts"]
            );
            checked += 1;
        }
        assert_eq!(checked, 48);
    }
}
