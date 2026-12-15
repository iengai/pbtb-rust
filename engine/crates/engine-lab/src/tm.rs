//! TM-lite: a single-coin, long-only approximation of passivbot v9's
//! `trailing_martingale` on 1h bars, used only to label coin-days for factor
//! research (spec: factor_lab/specs/tm_lite_v1.md). Orders are computed from
//! the state at the close of bar k and fill during bar k+1, as upstream's
//! backtest does per candle. Rank order against a 1m reference is what the
//! calibration checks, not PnL levels.

use serde::Deserialize;
use serde_json::Value;

use anyhow::{Context, Result};

/// One 1h bar: open, high, low, close.
#[derive(Clone, Copy, Debug)]
pub struct Bar {
    pub o: f64,
    pub h: f64,
    pub l: f64,
    pub c: f64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct EntryParams {
    pub ema_span_0_minutes: f64,
    pub ema_span_1_minutes: f64,
    pub initial_ema_distance_fraction: f64,
    pub initial_qty_fraction: f64,
    pub reentry_qty_multiplier: f64,
    pub retracement_base: f64,
    pub retracement_exposure_ratio_slope: f64,
    pub retracement_log_range_1h_slope: f64,
    pub retracement_log_range_1m_slope: f64,
    pub threshold_base: f64,
    pub threshold_exposure_ratio_slope: f64,
    pub threshold_log_range_1h_slope: f64,
    pub threshold_log_range_1m_slope: f64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct CloseParams {
    pub qty_fraction: f64,
    pub retracement_base: f64,
    pub retracement_log_range_1h_slope: f64,
    pub retracement_log_range_1m_slope: f64,
    pub threshold_base: f64,
    pub threshold_exposure_ratio_slope: f64,
    pub threshold_log_range_1h_slope: f64,
    pub threshold_log_range_1m_slope: f64,
}

#[derive(Clone, Debug)]
pub struct Params {
    pub entry: EntryParams,
    pub close: CloseParams,
    pub log_range_ema_span_1h_candles: f64,
    pub log_range_ema_span_minutes: f64,
    pub hsl_enabled: bool,
    pub hsl_threshold: f64,
    /// Per-position wallet exposure cap as a fraction of balance.
    pub w: f64,
    /// Scale from the 1h short-span log range to upstream's 1m log range.
    pub kappa: f64,
    pub maker_fee: f64,
    pub taker_fee: f64,
    /// A limit fills only when the bar trades this far through it.
    pub through: f64,
    pub market_slippage: f64,
}

impl Params {
    /// Reads `bot.long` of a passivbot v9 config. The per-position cap is
    /// total_wallet_exposure_limit_ratio / max_positions, plus the excess
    /// allowance.
    pub fn from_v9_config(cfg: &Value, kappa: f64) -> Result<Self> {
        let long = cfg.pointer("/bot/long").context("bot.long missing")?;
        let tm = long
            .pointer("/strategy/trailing_martingale")
            .context("strategy.trailing_martingale missing")?;
        let f = |p: &str| -> Result<f64> {
            long.pointer(p)
                .and_then(Value::as_f64)
                .with_context(|| format!("bot.long{p} missing"))
        };
        let max_pos = f("/risk/max_positions")?;
        let twel = f("/risk/total_wallet_exposure_limit_ratio")?;
        let excess = f("/risk/we_excess_allowance_fraction").unwrap_or(0.0);
        Ok(Params {
            entry: serde_json::from_value(tm["entry"].clone()).context("entry params")?,
            close: serde_json::from_value(tm["close"].clone()).context("close params")?,
            log_range_ema_span_1h_candles: f(
                "/strategy/trailing_martingale/log_range_ema_span_1h_candles",
            )?,
            log_range_ema_span_minutes: f(
                "/strategy/trailing_martingale/log_range_ema_span_minutes",
            )?,
            hsl_enabled: long
                .pointer("/risk/hsl/enabled")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            hsl_threshold: f("/risk/hsl/drawdown_threshold_fraction").unwrap_or(0.15),
            w: twel / max_pos * (1.0 + excess),
            kappa,
            maker_fee: 0.0002,
            taker_fee: 0.00055,
            through: 0.0005,
            market_slippage: 0.0005,
        })
    }
}

/// Causal indicators for every bar of one coin's series.
pub struct Indicators {
    /// min of the three close EMAs (span 0, span 1, their geometric mean).
    pub lower: Vec<f64>,
    pub lr1h: Vec<f64>,
    /// Short-span 1h log range before scaling by kappa.
    pub lr_short: Vec<f64>,
}

/// Bias-corrected EMA (numerator / weight), as upstream does for log ranges.
fn ema_corrected(xs: impl Iterator<Item = f64>, span: f64) -> Vec<f64> {
    let a = 2.0 / (span + 1.0);
    let (mut num, mut den) = (0.0, 0.0);
    xs.map(|x| {
        num = a * x + (1.0 - a) * num;
        den = a + (1.0 - a) * den;
        num / den
    })
    .collect()
}

fn ema(xs: &[f64], span: f64) -> Vec<f64> {
    let a = 2.0 / (span + 1.0);
    let mut v = f64::NAN;
    xs.iter()
        .map(|&x| {
            v = if v.is_nan() { x } else { a * x + (1.0 - a) * v };
            v
        })
        .collect()
}

impl Indicators {
    pub fn new(bars: &[Bar], p: &Params) -> Self {
        let closes: Vec<f64> = bars.iter().map(|b| b.c).collect();
        let s0 = p.entry.ema_span_0_minutes / 60.0;
        let s1 = p.entry.ema_span_1_minutes / 60.0;
        let s2 = (s0 * s1).sqrt();
        let (e0, e1, e2) = (ema(&closes, s0), ema(&closes, s1), ema(&closes, s2));
        let lower = (0..bars.len())
            .map(|i| e0[i].min(e1[i]).min(e2[i]))
            .collect();
        let lr = || bars.iter().map(|b| (b.h / b.l).ln().max(0.0));
        let short_span = (p.log_range_ema_span_minutes / 60.0).max(1.0);
        Indicators {
            lower,
            lr1h: ema_corrected(lr(), p.log_range_ema_span_1h_candles),
            lr_short: ema_corrected(lr(), short_span),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Labels {
    pub entered: bool,
    pub stuck: bool,
    pub sev: f64,
    pub pnl: f64,
    pub tip: f64,
    pub mae: f64,
    pub n_entries: u32,
    pub n_closes: u32,
    pub r_max: f64,
    pub r_end: f64,
    pub hsl_hit: bool,
    pub truncated: bool,
}

#[derive(Clone, Copy)]
struct Trail {
    min_since_open: f64,
    max_since_min: f64,
    max_since_open: f64,
    min_since_max: f64,
}

impl Trail {
    fn reset() -> Self {
        Trail {
            min_since_open: f64::MAX,
            max_since_min: 0.0,
            max_since_open: 0.0,
            min_since_max: f64::MAX,
        }
    }

    /// Upstream `update_trailing_bundle_with_candle`, verbatim.
    fn update(&mut self, b: &Bar) {
        if !b.h.is_finite() || !b.l.is_finite() || !b.c.is_finite() {
            return;
        }
        if b.l < self.min_since_open {
            self.min_since_open = b.l;
            self.max_since_min = b.c;
        } else {
            self.max_since_min = self.max_since_min.max(b.h);
        }
        if b.h > self.max_since_open {
            self.max_since_open = b.h;
            self.min_since_max = b.c;
        } else {
            self.min_since_max = self.min_since_max.min(b.l);
        }
    }
}

/// Stuck: holding at least this exposure ratio at the end, below the average.
pub const STUCK_R: f64 = 0.25;
pub const STUCK_BELOW: f64 = 0.98;
const HSL_EMA_BARS: f64 = 12.0;

struct Order {
    price: f64,
    qty: f64,
}

/// Simulates `horizon` bars starting at bar `s` (the first bar whose fills
/// count), flat at the start. `end_is_delivery`: the series ends at the
/// coin's delisting, so a window running past it is closed at the last bar.
/// Returns `None` when the window has too few bars and was not delisted.
pub fn simulate(
    bars: &[Bar],
    ind: &Indicators,
    p: &Params,
    s: usize,
    horizon: usize,
    forced: bool,
    end_is_delivery: bool,
) -> Option<Labels> {
    if s == 0 || s >= bars.len() {
        return None;
    }
    let mut last = s + horizon - 1;
    let mut truncated = false;
    if last >= bars.len() {
        if !end_is_delivery {
            return None;
        }
        last = bars.len() - 1;
        truncated = true;
    }
    let w = p.w;
    let (mut size, mut pp) = (0.0f64, 0.0f64);
    let (mut realized, mut fees) = (0.0f64, 0.0f64);
    let mut trail = Trail::reset();
    let mut out = Labels {
        mae: 0.0,
        truncated,
        ..Default::default()
    };
    let (mut peak, mut dd_ema) = (0.0f64, 0.0f64);
    let a_hsl = 2.0 / (HSL_EMA_BARS + 1.0);
    let mut hsl_pending = false;
    let mut halted = false;
    let mut bars_in = 0u32;
    let mut k0 = s - 1;

    if forced {
        let b = bars[s];
        let q = p.entry.initial_qty_fraction * w / b.o;
        size = q;
        pp = b.o;
        fees += q * b.o * p.taker_fee;
        out.entered = true;
        out.n_entries = 1;
        // The open fill resets the trail; bar s itself still updates it,
        // since its fills are done.
        trail.update(&b);
        out.mae = out.mae.min((realized - fees + size * (b.l - pp)) / w);
        bar_close(&mut out, size, pp, w, &mut bars_in);
        if p.hsl_enabled {
            let pnl = realized - fees + size * (b.c - pp);
            peak = peak.max(pnl);
            dd_ema = a_hsl * ((pnl - peak) / w) + (1.0 - a_hsl) * dd_ema;
            hsl_pending = dd_ema <= -p.hsl_threshold;
        }
        k0 = s;
    }

    for k in k0..last {
        let b = bars[k];
        let nb = bars[k + 1];
        if hsl_pending {
            // Market close at the next open.
            let px = nb.o * (1.0 - p.market_slippage);
            realized += size * (px - pp);
            fees += size * px * p.taker_fee;
            size = 0.0;
            pp = 0.0;
            hsl_pending = false;
            halted = true;
            out.hsl_hit = true;
            out.n_closes += 1;
        }
        let (entry, close) = if halted {
            (None, None)
        } else {
            orders(&b, ind, k, p, size, pp, &trail)
        };

        let mut filled = false;
        let buy = entry.filter(|o| nb.l < o.price * (1.0 - p.through));
        let sell = close.filter(|o| nb.h > o.price * (1.0 + p.through));
        if let Some(o) = buy {
            // Adverse first: an entry that fills blocks the close in the same bar.
            pp = (size * pp + o.qty * o.price) / (size + o.qty);
            size += o.qty;
            fees += o.qty * o.price * p.maker_fee;
            out.entered = true;
            out.n_entries += 1;
            filled = true;
        } else if let Some(o) = sell {
            let q = o.qty.min(size);
            realized += q * (o.price - pp);
            fees += q * o.price * p.maker_fee;
            size -= q;
            out.n_closes += 1;
            if size <= 1e-15 {
                size = 0.0;
                pp = 0.0;
            }
            filled = true;
        }
        if size > 0.0 {
            if filled {
                trail = Trail::reset();
            } else {
                trail.update(&nb);
            }
        } else {
            trail = Trail::reset();
        }
        // MAE at the bar's low, before the close mark.
        let mae = (realized - fees + size * (nb.l - pp)) / w;
        out.mae = out.mae.min(mae);
        bar_close(&mut out, size, pp, w, &mut bars_in);

        if p.hsl_enabled && !halted && !hsl_pending {
            let pnl = realized - fees + size * (nb.c - pp);
            peak = peak.max(pnl);
            dd_ema = a_hsl * ((pnl - peak) / w) + (1.0 - a_hsl) * dd_ema;
            if dd_ema <= -p.hsl_threshold && size > 0.0 {
                hsl_pending = true;
            }
        }
    }

    let end = bars[last];
    if truncated && size > 0.0 {
        realized += size * (end.c - pp);
        fees += size * end.c * p.taker_fee;
        out.r_end = 0.0;
        size = 0.0;
    } else {
        out.r_end = size * pp / w;
    }
    out.pnl = (realized - fees + size * (end.c - pp)) / w;
    let n = (last + 1 - s) as f64;
    out.tip = bars_in as f64 / n;
    out.stuck = size > 0.0 && out.r_end >= STUCK_R && end.c < pp * STUCK_BELOW;
    out.sev = if size > 0.0 {
        out.r_end * (1.0 - end.c / pp).max(0.0)
    } else {
        0.0
    };
    Some(out)
}

/// Per-bar bookkeeping at the close: time in position and peak exposure.
fn bar_close(out: &mut Labels, size: f64, pp: f64, w: f64, bars_in: &mut u32) {
    if size > 0.0 {
        *bars_in += 1;
        out.r_max = out.r_max.max(size * pp / w);
    }
}

fn orders(
    b: &Bar,
    ind: &Indicators,
    k: usize,
    p: &Params,
    size: f64,
    pp: f64,
    trail: &Trail,
) -> (Option<Order>, Option<Order>) {
    let w = p.w;
    let e = &p.entry;
    let lower = ind.lower[k] * (1.0 - e.initial_ema_distance_fraction);
    let lr1h = ind.lr1h[k];
    let lr1m = p.kappa * ind.lr_short[k];
    if size <= 0.0 {
        let price = b.c.min(lower);
        let qty = e.initial_qty_fraction * w / price;
        return (Some(Order { price, qty }), None);
    }
    let r = size * pp / w;
    let q0 = e.initial_qty_fraction * w / pp;

    let mut entry = None;
    if r <= 0.999 {
        let thr = e.threshold_base
            + (e.threshold_exposure_ratio_slope * r
                + e.threshold_log_range_1h_slope * lr1h
                + e.threshold_log_range_1m_slope * lr1m)
                .max(0.0);
        let ret = e.retracement_base
            + (e.retracement_exposure_ratio_slope * r
                + e.retracement_log_range_1h_slope * lr1h
                + e.retracement_log_range_1m_slope * lr1m)
                .max(0.0);
        if trail.min_since_open < pp * (1.0 - thr)
            && trail.max_since_min > trail.min_since_open * (1.0 + ret)
        {
            let price = b.c.min(pp * (1.0 - thr) * (1.0 + ret)).min(lower);
            let room = (w - size * pp) / price;
            let qty = (e.reentry_qty_multiplier * size).max(q0).min(room);
            if qty > 0.0 {
                entry = Some(Order { price, qty });
            }
        }
    }

    let c = &p.close;
    let thr_c = c.threshold_base
        + c.threshold_exposure_ratio_slope * r
        + c.threshold_log_range_1h_slope * lr1h
        + c.threshold_log_range_1m_slope * lr1m;
    let ret_c = c.retracement_base
        + (c.retracement_log_range_1h_slope * lr1h + c.retracement_log_range_1m_slope * lr1m)
            .max(0.0);
    let trailing_ok = trail.min_since_max < trail.max_since_open * (1.0 - ret_c);
    let close = if thr_c <= 0.0 {
        trailing_ok.then_some(b.c)
    } else {
        (trailing_ok && trail.max_since_open > pp * (1.0 + thr_c))
            .then(|| b.c.max(pp * (1.0 + thr_c) * (1.0 - ret_c)))
    }
    .map(|price| {
        let mut qty = size.min(c.qty_fraction * w / pp);
        if size - qty < q0 {
            qty = size;
        }
        Order { price, qty }
    });
    (entry, close)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> Params {
        let cfg: Value = serde_json::json!({"bot": {"long": {
            "risk": {"max_positions": 3, "total_wallet_exposure_limit_ratio": 1.0,
                     "we_excess_allowance_fraction": 0.0193,
                     "hsl": {"enabled": true, "drawdown_threshold_fraction": 0.15}},
            "strategy": {"trailing_martingale": {
                "log_range_ema_span_1h_candles": 1090.0, "log_range_ema_span_minutes": 242.0,
                "entry": {"ema_span_0_minutes": 2130.0, "ema_span_1_minutes": 1300.0,
                    "initial_ema_distance_fraction": 0.005, "initial_qty_fraction": 0.005,
                    "reentry_qty_multiplier": 0.968, "retracement_base": 0.00107,
                    "retracement_exposure_ratio_slope": 0.00403, "retracement_log_range_1h_slope": 0.156,
                    "retracement_log_range_1m_slope": 0.0482, "threshold_base": 0.0498,
                    "threshold_exposure_ratio_slope": 0.00183, "threshold_log_range_1h_slope": 0.222,
                    "threshold_log_range_1m_slope": 0.238},
                "close": {"qty_fraction": 0.259, "retracement_base": 0.000284,
                    "retracement_log_range_1h_slope": 0.0057, "retracement_log_range_1m_slope": 0.943,
                    "threshold_base": -0.025, "threshold_exposure_ratio_slope": -0.000602,
                    "threshold_log_range_1h_slope": 1.49, "threshold_log_range_1m_slope": 24.3}}}}}});
        Params::from_v9_config(&cfg, 0.16).unwrap()
    }

    fn bar(c: f64, range: f64) -> Bar {
        Bar {
            o: c,
            h: c * (1.0 + range),
            l: c * (1.0 - range),
            c,
        }
    }

    #[test]
    fn cap_from_config() {
        let p = params();
        assert!((p.w - 1.0193 / 3.0).abs() < 1e-12);
    }

    #[test]
    fn steady_decline_gets_stuck() {
        let p = params();
        // Flat warm-up, then -0.5%/h for a week: the grid keeps adding.
        let mut bars: Vec<Bar> = (0..800).map(|_| bar(100.0, 0.004)).collect();
        let mut px = 100.0;
        for _ in 0..200 {
            px *= 0.995;
            bars.push(bar(px, 0.004));
        }
        let ind = Indicators::new(&bars, &p);
        let l = simulate(&bars, &ind, &p, 800, 168, false, false).unwrap();
        assert!(l.entered);
        assert!(l.n_entries > 1, "{l:?}");
        assert!(l.pnl < 0.0);
        assert!(l.mae <= l.pnl + 1e-12);
    }

    #[test]
    fn choppy_range_takes_profits() {
        let p = params();
        let mut bars: Vec<Bar> = (0..800).map(|_| bar(100.0, 0.003)).collect();
        for i in 0..400 {
            let c = 100.0 * (1.0 + 0.04 * ((i as f64) / 12.0).sin());
            bars.push(bar(c, 0.006));
        }
        let ind = Indicators::new(&bars, &p);
        let l = simulate(&bars, &ind, &p, 800, 168, true, false).unwrap();
        assert!(l.n_closes > 0, "{l:?}");
    }

    #[test]
    fn short_series_is_invalid_unless_delivered() {
        let p = params();
        let bars: Vec<Bar> = (0..900).map(|_| bar(100.0, 0.003)).collect();
        let ind = Indicators::new(&bars, &p);
        assert!(simulate(&bars, &ind, &p, 800, 168, false, false).is_none());
        let l = simulate(&bars, &ind, &p, 800, 168, true, true).unwrap();
        assert!(l.truncated);
        assert_eq!(l.r_end, 0.0);
    }
}
