//! Line-9 position-derived planner inputs: trailing extrema
//! (`Passivbot.update_trailing_data`, `_completed_trailing_candle_subset`,
//! `is_trailing`), entry-cooldown anchors
//! (`_get_last_increase_fill_timestamps`,
//! `_update_entry_cooldown_position_delta_guard`,
//! `_merge_entry_cooldown_anchors`) and the balance hysteresis
//! (`_prepare_balance_snapshot`).
//!
//! The trailing anchor is the newest fill of the position side, else the
//! exchange's position timestamp. passivbot additionally waits for a fill
//! whose running size matches the position before trusting it
//! (`_resolve_trailing_anchor`); the runner does not keep running sizes.

use super::bot_params::ConfigV9;
use super::emas::Candle;
use super::snapshot::ONE_MIN_MS;
use anyhow::{anyhow, bail, Result};
use passivbot_rust::types::TrailingPriceBundle;
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// `strategy_retracement_mode(...) != "grid"` for one leg of the
/// trailing-martingale strategy parameters.
fn retracement_enabled(strategy: &Value, leg: &str, context: &str) -> Result<bool> {
    let params = strategy
        .get(leg)
        .filter(|v| v.is_object())
        .ok_or_else(|| anyhow!("{context} has invalid {leg} parameters"))?;
    let number = |node: &Value, key: &str| -> Result<f64> {
        match node.get(key) {
            None => Ok(0.0),
            Some(v) => v
                .as_f64()
                .filter(|x| x.is_finite())
                .ok_or_else(|| anyhow!("{context} has invalid {leg} {key}")),
        }
    };
    if number(params, "retracement_base")? > 0.0 {
        return Ok(true);
    }
    let mut positive = false;
    if leg == "entry" {
        positive |= number(params, "retracement_exposure_ratio_slope")? > 0.0;
    }
    for (horizon, span_key) in [
        ("1h", "log_range_ema_span_1h_candles"),
        ("1m", "log_range_ema_span_minutes"),
    ] {
        let span = number(strategy, span_key)?;
        let slope = number(params, &format!("retracement_log_range_{horizon}_slope"))?;
        positive |= span > 0.0 && slope > 0.0;
    }
    Ok(positive)
}

/// `Passivbot.is_trailing(symbol, pside)`.
pub fn is_trailing(cfg: &ConfigV9, symbol: &str, pside: &str) -> Result<bool> {
    if cfg.strategy_kind_name != "trailing_martingale" {
        return Ok(false);
    }
    let strategy = cfg.strategy_params(pside, Some(symbol))?;
    let context = format!("{symbol} {pside}");
    Ok(retracement_enabled(&strategy, "entry", &context)?
        || retracement_enabled(&strategy, "close", &context)?)
}

/// The bundle as `_orchestrator_trailing_input` sends it.
pub fn bundle_value(b: &TrailingPriceBundle) -> Value {
    json!({
        "min_since_open": b.min_since_open,
        "max_since_min": b.max_since_min,
        "max_since_open": b.max_since_open,
        "min_since_max": b.min_since_max,
    })
}

/// Why a required trailing side has no bundle this cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrailingGap {
    /// `missing_trailing_candles`: no finalized candle after the anchor and no
    /// quote to fold.
    MissingCandles,
}

/// `_completed_trailing_candle_subset` + the fold in `update_trailing_data`:
/// the finalized 1m candles after the anchor minute (a contiguous run from
/// the first eligible minute; a still-open tail of at most
/// `max_tail_gap_minutes` is projected flat at the last close), then the
/// current price when it is a positive finite number. A run with holes
/// keeps only its rows ("degraded candle extrema").
pub fn trailing_bundle(
    m1: &[Candle],
    anchor_ms: u64,
    now_ms: u64,
    last_price: Option<f64>,
    max_tail_gap_minutes: f64,
) -> std::result::Result<TrailingPriceBundle, TrailingGap> {
    let latest = (now_ms / ONE_MIN_MS) * ONE_MIN_MS - ONE_MIN_MS;
    let first = (anchor_ms / ONE_MIN_MS + 1) * ONE_MIN_MS;
    let mut rows: Vec<(f64, f64, f64)> = m1
        .iter()
        .filter(|c| c.ts >= first && c.ts <= latest)
        .map(|c| (f64::from(c.h), f64::from(c.l), f64::from(c.c)))
        .collect();
    let ts: Vec<u64> = m1
        .iter()
        .filter(|c| c.ts >= first && c.ts <= latest)
        .map(|c| c.ts)
        .collect();
    if let (Some(&newest), Some(&oldest)) = (ts.last(), ts.first()) {
        let contiguous = oldest == first
            && ts.len() as u64 == (newest - first) / ONE_MIN_MS + 1
            && ts.windows(2).all(|w| w[1] - w[0] == ONE_MIN_MS);
        if contiguous && newest < latest {
            let max_gap = max_tail_gap_minutes;
            let within = max_gap.is_finite()
                && max_gap > 0.0
                && latest - newest <= (max_gap * ONE_MIN_MS as f64) as u64;
            let close = rows[rows.len() - 1].2;
            if within && close.is_finite() && close > 0.0 {
                let n = (latest - newest) / ONE_MIN_MS;
                for _ in 0..n {
                    rows.push((close, close, close));
                }
            }
        }
    }
    if let Some(p) = last_price.filter(|p| p.is_finite() && *p > 0.0) {
        rows.push((p, p, p));
    }
    if rows.is_empty() {
        return Err(TrailingGap::MissingCandles);
    }
    let mut bundle = TrailingPriceBundle::default();
    let highs: Vec<f64> = rows.iter().map(|r| r.0).collect();
    let lows: Vec<f64> = rows.iter().map(|r| r.1).collect();
    let closes: Vec<f64> = rows.iter().map(|r| r.2).collect();
    passivbot_rust::trailing::update_trailing_bundle_sequence(&mut bundle, &highs, &lows, &closes);
    Ok(bundle)
}

/// Whether a fill increases its position side
/// (`_fill_event_increases_position`); `signed_qty` is the fill's signed
/// contract quantity (0 when unknown).
pub fn fill_increases_position(pside: &str, side: &str, signed_qty: f64) -> bool {
    if signed_qty != 0.0 {
        return match pside {
            "long" => signed_qty > 0.0,
            "short" => signed_qty < 0.0,
            _ => false,
        };
    }
    match pside {
        "long" => side == "buy",
        "short" => side == "sell",
        _ => false,
    }
}

/// `_entry_cooldown_prev_pos_sizes` / `_entry_cooldown_pos_increase_detected_ts`:
/// an increase of the exchange position size, seen between two cycles,
/// anchors the entry cooldown even before its fill is fetched.
#[derive(Debug, Default)]
pub struct DeltaGuard {
    prev: BTreeMap<(String, &'static str), f64>,
    detected: BTreeMap<(String, &'static str), i64>,
}

impl DeltaGuard {
    /// `_update_entry_cooldown_position_delta_guard` for one enabled pair;
    /// returns the detection timestamp the pair carries.
    pub fn update(
        &mut self,
        symbol: &str,
        pside: &'static str,
        abs_size: f64,
        qty_step: f64,
        now_ms: i64,
    ) -> Result<Option<i64>> {
        if !abs_size.is_finite() {
            bail!("non-finite position size for entry cooldown guard: {symbol} {pside}");
        }
        let key = (symbol.to_string(), pside);
        let Some(previous) = self.prev.insert(key.clone(), abs_size) else {
            return Ok(None);
        };
        let step = if qty_step.is_finite() && qty_step >= 0.0 {
            qty_step
        } else {
            0.0
        };
        let epsilon = (step * 0.5).max(1e-12);
        if abs_size > previous + epsilon {
            self.detected.insert(key.clone(), now_ms);
            tracing::warn!(
                symbol,
                pside,
                previous,
                current = abs_size,
                "[risk] add-entry cooldown anchored reason=position_size_increase source=exchange_position_delta"
            );
        }
        Ok(self.detected.get(&key).copied())
    }
}

/// `_merge_entry_cooldown_anchors` for one pair: the later of the two.
pub fn merge_anchor(fill: Option<i64>, delta: Option<i64>) -> Option<i64> {
    match (fill, delta) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

/// `pbr.hysteresis`: the previous value while `raw` stays within `fraction`
/// of it, else `raw`.
pub fn snapped_balance(raw: f64, previous: Option<f64>, fraction: f64) -> f64 {
    passivbot_rust::utils::hysteresis(raw, previous.unwrap_or(raw), fraction)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(ts: u64, h: f32, l: f32, close: f32) -> Candle {
        Candle {
            ts,
            o: close,
            h,
            l,
            c: close,
            bv: 1.0,
        }
    }

    const T0: u64 = 1_700_000_000_000 / ONE_MIN_MS * ONE_MIN_MS;

    #[test]
    fn bundle_folds_candles_after_the_anchor_minute_then_the_quote() {
        let m1 = [
            c(T0, 9.0, 1.0, 5.0),
            c(T0 + ONE_MIN_MS, 12.0, 8.0, 10.0),
            c(T0 + 2 * ONE_MIN_MS, 11.0, 7.0, 9.0),
        ];
        let now = T0 + 3 * ONE_MIN_MS + 5_000;
        let b = trailing_bundle(&m1, T0 + 10_000, now, Some(9.5), 10.0).unwrap();
        assert_eq!(b.max_since_open, 12.0);
        assert_eq!(b.min_since_open, 7.0);
        assert_eq!(b.min_since_max, 7.0);
        assert_eq!(b.max_since_min, 9.5);
    }

    #[test]
    fn an_open_tail_is_projected_at_the_last_close() {
        let m1 = [c(T0 + ONE_MIN_MS, 12.0, 8.0, 10.0)];
        let now = T0 + 4 * ONE_MIN_MS + 1;
        let b = trailing_bundle(&m1, T0, now, None, 10.0).unwrap();
        // Two projected flat rows at 10.0 after the 12/8 candle: a projected
        // row never sets a new extreme.
        assert_eq!((b.max_since_open, b.min_since_open), (12.0, 8.0));
        assert_eq!((b.max_since_min, b.min_since_max), (10.0, 10.0));
        let none = trailing_bundle(&[], T0, now, None, 10.0);
        assert!(matches!(none, Err(TrailingGap::MissingCandles)));
    }

    #[test]
    fn delta_guard_anchors_only_increases_beyond_half_a_step() {
        let mut g = DeltaGuard::default();
        assert_eq!(g.update("A", "long", 1.0, 0.1, 10).unwrap(), None);
        assert_eq!(g.update("A", "long", 1.04, 0.1, 20).unwrap(), None);
        assert_eq!(g.update("A", "long", 1.2, 0.1, 30).unwrap(), Some(30));
        assert_eq!(g.update("A", "long", 0.5, 0.1, 40).unwrap(), Some(30));
        assert_eq!(merge_anchor(Some(25), Some(30)), Some(30));
        assert_eq!(merge_anchor(None, Some(30)), Some(30));
    }

    #[test]
    fn increases_by_signed_qty_then_side() {
        assert!(fill_increases_position("long", "sell", 2.0));
        assert!(!fill_increases_position("short", "sell", 2.0));
        assert!(fill_increases_position("short", "sell", 0.0));
    }
}
