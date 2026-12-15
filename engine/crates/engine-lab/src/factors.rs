//! Batch-1 coin factors (factor lab `prereg/batch1.md`, F01..F37) on 1h bars.
//!
//! A factor for day `t` uses only bars that closed by `t` 00:00 UTC: `T` is
//! the bar opening at `t - 1h`. Only bars the store holds count; a window is
//! usable when at least 95% of its items exist, otherwise the factor is NaN.
//! `r_k = ln(c_k / c_{k-1})` exists only when both bars exist.

use crate::panel::{DAY_MS, HOUR_MS, Series};
use crate::tm::Indicators;

pub const NAMES: [&str; 37] = [
    "rv_168",
    "lr_24",
    "lr_168",
    "volratio_24_168",
    "vov_7d",
    "max_d_30",
    "min_r_168",
    "jump_cnt_720",
    "skew_168",
    "dsv_share_168",
    "er_168",
    "u_36",
    "vr24_720",
    "ac1_168",
    "cross_168",
    "rangefill_168",
    "wick_two_way_168",
    "ret_24",
    "ret_168",
    "ret_720",
    "hi_dist_720",
    "mdd_720",
    "since_low_720",
    "ema_gap",
    "idio_mom_168",
    "beta_btc_720",
    "ivol_720",
    "r2_btc_720",
    "dbeta_720",
    "lnturn_720",
    "amihud_168",
    "turn_trend",
    "turn_hhi_168",
    "ar_spread_168",
    "clv_168",
    "wick_asym_168",
    "age",
];

const NAN: f64 = f64::NAN;
const COVER: f64 = 0.95;

fn usable(have: usize, need: usize) -> bool {
    have as f64 >= COVER * need as f64
}

fn mean(x: &[f64]) -> f64 {
    if x.is_empty() {
        NAN
    } else {
        x.iter().sum::<f64>() / x.len() as f64
    }
}

/// Sample (ddof 1) standard deviation.
fn std1(x: &[f64]) -> f64 {
    if x.len() < 2 {
        return NAN;
    }
    let m = mean(x);
    (x.iter().map(|v| (v - m) * (v - m)).sum::<f64>() / (x.len() - 1) as f64).sqrt()
}

/// Population variance.
fn var0(x: &[f64]) -> f64 {
    if x.is_empty() {
        return NAN;
    }
    let m = mean(x);
    x.iter().map(|v| (v - m) * (v - m)).sum::<f64>() / x.len() as f64
}

fn median(x: &[f64]) -> f64 {
    if x.is_empty() {
        return NAN;
    }
    let mut v = x.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

fn finite(x: f64) -> f64 {
    if x.is_finite() { x } else { NAN }
}

/// OLS of y on x with intercept: (alpha, beta, residuals, r2).
fn ols(y: &[f64], x: &[f64]) -> Option<(f64, f64, Vec<f64>, f64)> {
    let n = y.len();
    if n < 3 {
        return None;
    }
    let (my, mx) = (mean(y), mean(x));
    let sxx: f64 = x.iter().map(|v| (v - mx) * (v - mx)).sum();
    if sxx <= 0.0 {
        return None;
    }
    let sxy: f64 = x.iter().zip(y).map(|(a, b)| (a - mx) * (b - my)).sum();
    let b = sxy / sxx;
    let a = my - b * mx;
    let e: Vec<f64> = x.iter().zip(y).map(|(xi, yi)| yi - a - b * xi).collect();
    let sst: f64 = y.iter().map(|v| (v - my) * (v - my)).sum();
    let ssr: f64 = e.iter().map(|v| v * v).sum();
    let r2 = if sst > 0.0 { 1.0 - ssr / sst } else { NAN };
    Some((a, b, e, r2))
}

/// One coin's view for the factors of one day.
struct Ctx<'a> {
    s: &'a Series,
    t: usize,
}

impl Ctx<'_> {
    fn c(&self, k: usize) -> Option<f64> {
        (self.s.real[k] && self.s.bars[k].c > 0.0).then(|| self.s.bars[k].c)
    }

    fn r(&self, k: usize) -> Option<f64> {
        if k == 0 {
            return None;
        }
        let (a, b) = (self.c(k - 1)?, self.c(k)?);
        Some((b / a).ln())
    }

    /// Window W(n) = bars T-n+1..=T as an index range.
    fn win(&self, n: usize) -> std::ops::RangeInclusive<usize> {
        (self.t + 1 - n)..=self.t
    }

    /// r over W(n), or None if fewer than 95% exist.
    fn rets(&self, n: usize) -> Option<Vec<f64>> {
        let v: Vec<f64> = self.win(n).filter_map(|k| self.r(k)).collect();
        usable(v.len(), n).then_some(v)
    }

    /// Indices of real bars in W(n), or None if fewer than 95% exist.
    fn bars(&self, n: usize) -> Option<Vec<usize>> {
        let v: Vec<usize> = self.win(n).filter(|&k| self.s.real[k]).collect();
        usable(v.len(), n).then_some(v)
    }

    fn lr(&self, k: usize) -> Option<f64> {
        let b = self.s.bars[k];
        (b.h > 0.0 && b.l > 0.0).then(|| (b.h / b.l).ln())
    }

    fn lr_mean(&self, n: usize) -> f64 {
        self.bars(n)
            .map(|ix| mean(&ix.iter().filter_map(|&k| self.lr(k)).collect::<Vec<_>>()))
            .unwrap_or(NAN)
    }

    fn ret(&self, n: usize) -> f64 {
        if self.t < n {
            return NAN;
        }
        match (self.c(self.t), self.c(self.t - n)) {
            (Some(a), Some(b)) => (a / b).ln(),
            _ => NAN,
        }
    }

    /// Close of the last stored bar of the UTC day starting at `day_ms`.
    fn day_close(&self, day_ms: i64) -> Option<f64> {
        (0..24)
            .rev()
            .find_map(|h| self.index_of(day_ms + h * HOUR_MS).and_then(|k| self.c(k)))
    }

    fn index_of(&self, ts: i64) -> Option<usize> {
        let t0 = *self.s.ts.first()?;
        if ts < t0 {
            return None;
        }
        let k = ((ts - t0) / HOUR_MS) as usize;
        (k < self.s.ts.len()).then_some(k)
    }

    /// Mean over real bars with h > l in W(n) of `f(bar)`.
    fn bar_mean(&self, n: usize, f: impl Fn(crate::tm::Bar) -> f64) -> f64 {
        self.bars(n)
            .map(|ix| {
                let v: Vec<f64> = ix
                    .iter()
                    .map(|&k| self.s.bars[k])
                    .filter(|b| b.h > b.l)
                    .map(f)
                    .collect();
                mean(&v)
            })
            .unwrap_or(NAN)
    }
}

/// Paired (coin r, BTC r) over W(n), both existing.
fn pairs(cx: &Ctx, btc: &Ctx, n: usize) -> Option<(Vec<f64>, Vec<f64>)> {
    let (mut y, mut x) = (Vec::new(), Vec::new());
    for k in cx.win(n) {
        let ts = cx.s.ts[k];
        if let (Some(r), Some(rb)) = (cx.r(k), btc.index_of(ts).and_then(|j| btc.r(j))) {
            y.push(r);
            x.push(rb);
        }
    }
    usable(y.len(), n).then_some((y, x))
}

/// Factors F01..F37 of one coin for the day starting at `day_ms`, or None if
/// the bar closing at `day_ms` is not in the series or the dense series has
/// fewer than 720 bars up to it.
pub fn compute(
    s: &Series,
    ind: &Indicators,
    btc: Option<&Series>,
    day_ms: i64,
) -> Option<[f64; 37]> {
    let probe = Ctx { s, t: 0 };
    let t = probe.index_of(day_ms - HOUR_MS)?;
    if t + 1 < 720 {
        return None;
    }
    let cx = Ctx { s, t };
    let mut f = [NAN; 37];

    let r168 = cx.rets(168);
    let r24 = cx.rets(24);
    let r720 = cx.rets(720);

    // F01 rv_168
    if let Some(r) = &r168 {
        f[0] = std1(r);
    }
    // F02, F03
    f[1] = cx.lr_mean(24);
    f[2] = cx.lr_mean(168);
    // F04 volratio
    if let (Some(a), Some(b)) = (&r24, &r168) {
        f[3] = finite(std1(a) / std1(b));
    }
    // F05 vov_7d: 95% of the week's 168 bars, and every day has a bar.
    {
        let (mut d, mut have) = (Vec::new(), 0usize);
        for j in 1..=7 {
            let start = day_ms - j * DAY_MS;
            let mut v = Vec::new();
            for h in 0..24 {
                if let Some(k) = cx.index_of(start + h * HOUR_MS)
                    && s.real[k]
                    && let Some(x) = cx.lr(k)
                {
                    v.push(x);
                }
            }
            have += v.len();
            if !v.is_empty() {
                d.push(mean(&v));
            }
        }
        if d.len() == 7 && usable(have, 168) {
            f[4] = finite(std1(&d) / mean(&d));
        }
    }
    // F06 max_d_30
    {
        let mut v = Vec::new();
        for j in 1..=30 {
            let (a, b) = (
                cx.day_close(day_ms - j * DAY_MS),
                cx.day_close(day_ms - (j + 1) * DAY_MS),
            );
            if let (Some(a), Some(b)) = (a, b) {
                v.push((a / b).ln());
            }
        }
        if usable(v.len(), 30) {
            f[5] = v.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        }
    }
    if let Some(r) = &r168 {
        // F07 min_r_168
        f[6] = r.iter().cloned().fold(f64::INFINITY, f64::min);
        // F09 skew (population moments)
        let m = mean(r);
        let m2 = r.iter().map(|x| (x - m).powi(2)).sum::<f64>() / r.len() as f64;
        let m3 = r.iter().map(|x| (x - m).powi(3)).sum::<f64>() / r.len() as f64;
        f[8] = finite(m3 / m2.powf(1.5));
        // F10 dsv_share
        let tot: f64 = r.iter().map(|x| x * x).sum();
        let neg: f64 = r.iter().filter(|&&x| x < 0.0).map(|x| x * x).sum();
        f[9] = finite(neg / tot);
        // F11 er_168
        let path: f64 = r.iter().map(|x| x.abs()).sum();
        f[10] = finite(cx.ret(168).abs() / path);
        // F14 ac1_168
        let (mut a, mut b) = (Vec::new(), Vec::new());
        for k in cx.win(168) {
            if let (Some(x), Some(y)) = (cx.r(k), cx.r(k - 1)) {
                a.push(x);
                b.push(y);
            }
        }
        if usable(a.len(), 168) {
            let (ma, mb) = (mean(&a), mean(&b));
            let cov: f64 = a.iter().zip(&b).map(|(x, y)| (x - ma) * (y - mb)).sum();
            let va: f64 = a.iter().map(|x| (x - ma).powi(2)).sum();
            let vb: f64 = b.iter().map(|y| (y - mb).powi(2)).sum();
            f[13] = finite(cov / (va * vb).sqrt());
        }
    }
    if let Some(r) = &r720 {
        // F08 jump_cnt_720
        let abs: Vec<f64> = r.iter().map(|x| x.abs()).collect();
        let thr = 4.0 * 1.4826 * median(&abs);
        f[7] = abs.iter().filter(|&&x| x > thr).count() as f64 / abs.len() as f64;
    }
    // F12 u_36: zero-seeded EMAs from T-719; a missing r leaves the state.
    {
        let al = 2.0 / 37.0;
        let (mut a, mut b, mut n) = (0.0f64, 0.0f64, 0usize);
        for k in cx.win(720) {
            if let Some(r) = cx.r(k) {
                a = al * r + (1.0 - al) * a;
                b = al * r * r + (1.0 - al) * b;
                n += 1;
            }
        }
        if usable(n, 720) {
            f[11] = finite(a.abs() / b.sqrt());
        }
    }
    // F13 vr24_720
    if let Some(r) = r720.as_ref().filter(|_| t >= 720) {
        let mut rr = Vec::new();
        for k in (t - 696)..=t {
            if let (Some(a), Some(b)) = (cx.c(k), cx.c(k - 24)) {
                rr.push((a / b).ln());
            }
        }
        if usable(rr.len(), 697) {
            f[12] = finite(var0(&rr) / (24.0 * var0(r)));
        }
    }
    if let Some(ix) = cx.bars(168) {
        // F15 cross_168
        let closes: Vec<f64> = ix.iter().filter_map(|&k| cx.c(k)).collect();
        let m = median(&closes);
        let (mut prev, mut n) = (0.0f64, 0usize);
        let mut first = true;
        for c in &closes {
            let mut sgn = (c - m).signum();
            if *c == m {
                sgn = prev;
            }
            if sgn == 0.0 {
                continue;
            }
            if !first && sgn != prev {
                n += 1;
            }
            first = false;
            prev = sgn;
        }
        f[14] = n as f64 / 167.0;
        // F16 rangefill_168
        let sum_lr: f64 = ix.iter().filter_map(|&k| cx.lr(k)).sum();
        let hi = ix
            .iter()
            .map(|&k| s.bars[k].h)
            .fold(f64::NEG_INFINITY, f64::max);
        let lo = ix
            .iter()
            .map(|&k| s.bars[k].l)
            .fold(f64::INFINITY, f64::min);
        f[15] = finite(sum_lr / (hi / lo).ln());
    }
    // F17 wick_two_way, F35 clv, F36 wick_asym
    f[16] = cx.bar_mean(168, |b| 1.0 - (b.c - b.o).abs() / (b.h - b.l));
    f[34] = cx.bar_mean(168, |b| (b.c - b.l) / (b.h - b.l));
    f[35] = cx.bar_mean(168, |b| {
        ((b.o.min(b.c) - b.l) - (b.h - b.o.max(b.c))) / (b.h - b.l)
    });
    // F18..F20 returns
    f[17] = cx.ret(24);
    f[18] = cx.ret(168);
    f[19] = cx.ret(720);
    if let Some(ix) = cx.bars(720) {
        // F21 hi_dist_720
        let hi = ix
            .iter()
            .map(|&k| s.bars[k].h)
            .fold(f64::NEG_INFINITY, f64::max);
        if let Some(c) = cx.c(t) {
            f[20] = finite((c / hi).ln());
        }
        // F22 mdd_720
        let (mut peak, mut mdd) = (f64::NEG_INFINITY, 0.0f64);
        for &k in &ix {
            if let Some(c) = cx.c(k) {
                peak = peak.max(c);
                mdd = mdd.min((c / peak).ln());
            }
        }
        f[21] = mdd;
        // F23 since_low_720 (latest low if tied)
        let mut best = (f64::INFINITY, t);
        for &k in &ix {
            if s.bars[k].l <= best.0 {
                best = (s.bars[k].l, k);
            }
        }
        f[22] = (t - best.1) as f64 / 720.0;
        // F30 lnturn_720
        let q: f64 = ix.iter().map(|&k| s.turnover[k]).sum();
        f[29] = finite(q.ln());
    }
    // F24 ema_gap
    if let Some(c) = cx.c(t) {
        f[23] = finite(c / ind.lower[t] - 1.0);
    }
    // F25..F29 BTC regression
    if let Some(b) = btc
        && b.symbol != s.symbol
    {
        let bx = Ctx { s: b, t: 0 };
        if let Some((y, x)) = pairs(&cx, &bx, 720)
            && let Some((a, beta, e, r2)) = ols(&y, &x)
        {
            f[25] = beta;
            f[26] = (e.iter().map(|v| v * v).sum::<f64>() / (e.len() - 2) as f64).sqrt();
            f[27] = r2;
            if let Some((y7, x7)) = pairs(&cx, &bx, 168) {
                f[24] = y7.iter().zip(&x7).map(|(yi, xi)| yi - a - beta * xi).sum();
            }
            let (yd, xd): (Vec<f64>, Vec<f64>) = y
                .iter()
                .zip(&x)
                .filter(|(_, xi)| **xi < 0.0)
                .map(|(a, b)| (*a, *b))
                .unzip();
            if let Some((_, bd, _, _)) = ols(&yd, &xd) {
                f[28] = bd - beta;
            }
        }
    }
    if let Some(ix) = cx.bars(168) {
        // F31 amihud_168
        let v: Vec<f64> = ix
            .iter()
            .filter(|&&k| s.turnover[k] > 0.0)
            .filter_map(|&k| cx.r(k).map(|r| r.abs() / s.turnover[k]))
            .collect();
        f[30] = finite(mean(&v).ln());
        // F33 turn_hhi_168
        let q: Vec<f64> = ix.iter().map(|&k| s.turnover[k]).collect();
        let sum: f64 = q.iter().sum();
        f[32] = finite(q.iter().map(|x| x * x).sum::<f64>() / (sum * sum));
        // F32 turn_trend
        if let Some(ix7) = cx.bars(720) {
            let s720: f64 = ix7.iter().map(|&k| s.turnover[k]).sum();
            f[31] = finite(((sum / 168.0) / (s720 / 720.0)).ln());
        }
    }
    // F34 ar_spread_168, k = T-168..T-1 with bars k and k+1 present
    {
        let mid = |k: usize| {
            let b = s.bars[k];
            (b.h.ln() + b.l.ln()) / 2.0
        };
        let mut x = Vec::new();
        for k in (t - 168)..t {
            if s.real[k]
                && s.real[k + 1]
                && s.bars[k].l > 0.0
                && s.bars[k + 1].l > 0.0
                && s.bars[k].c > 0.0
            {
                let lc = s.bars[k].c.ln();
                x.push((lc - mid(k)) * (lc - mid(k + 1)));
            }
        }
        if usable(x.len(), 168) {
            let m = mean(&x);
            if m.is_finite() {
                f[33] = 2.0 * m.max(0.0).sqrt();
            }
        }
    }
    // F37 age
    if s.launch_ms > 0 && day_ms > s.launch_ms {
        f[36] = ((day_ms - s.launch_ms) as f64 / DAY_MS as f64).ln();
    }
    Some(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tm::Bar;

    fn series(n: usize, f: impl Fn(usize) -> f64) -> Series {
        let rows: Vec<[f64; 7]> = (0..n)
            .map(|i| {
                let c = f(i);
                [
                    (i as i64 * HOUR_MS) as f64,
                    c,
                    c * 1.01,
                    c * 0.99,
                    c,
                    0.0,
                    1000.0 + i as f64,
                ]
            })
            .collect();
        Series::from_rows("XUSDT", &rows, 0, 0)
    }

    fn ind(s: &Series) -> Indicators {
        Indicators {
            lower: s.bars.iter().map(|b: &Bar| b.c).collect(),
            lr1h: vec![0.0; s.bars.len()],
            lr_short: vec![0.0; s.bars.len()],
        }
    }

    #[test]
    fn needs_720_bars_of_history() {
        let s = series(720, |i| 100.0 + i as f64);
        assert!(compute(&s, &ind(&s), None, 719 * HOUR_MS).is_none());
        let f = compute(&s, &ind(&s), None, 720 * HOUR_MS).unwrap();
        assert!(f[19].is_nan(), "ret_720 needs c_(T-720)");
        assert!(f[18].is_finite());
    }

    #[test]
    fn trend_has_full_efficiency_and_no_drawdown() {
        let s = series(900, |i| 100.0 * (0.001 * i as f64).exp());
        let f = compute(&s, &ind(&s), None, 900 * HOUR_MS).unwrap();
        assert!((f[10] - 1.0).abs() < 1e-9, "er {}", f[10]);
        assert_eq!(f[21], 0.0);
        assert!((f[18] - 0.168).abs() < 1e-9, "ret_168 {}", f[18]);
        assert!(f[0] < 1e-9);
    }

    #[test]
    fn missing_bars_make_windows_unusable() {
        let mut rows: Vec<[f64; 7]> = (0..900)
            .map(|i| {
                let c = 100.0 + (i % 7) as f64;
                [
                    (i as i64 * HOUR_MS) as f64,
                    c,
                    c + 1.0,
                    c - 1.0,
                    c,
                    0.0,
                    1.0,
                ]
            })
            .collect();
        // Drop 20 of the last 168 hours: 148/168 < 95%.
        rows.retain(|r| !((r[0] as i64 / HOUR_MS) >= 800 && (r[0] as i64 / HOUR_MS) < 820));
        let s = Series::from_rows("XUSDT", &rows, 0, 0);
        let f = compute(&s, &ind(&s), None, 900 * HOUR_MS).unwrap();
        assert!(f[0].is_nan() && f[2].is_nan());
        assert!(f[1].is_finite());
    }

    #[test]
    fn btc_regression_recovers_beta() {
        let btc = series(900, |i| 100.0 * (0.01 * ((i * 7919) % 13) as f64).exp());
        let coin = series(900, |i| 50.0 * (0.02 * ((i * 7919) % 13) as f64).exp());
        let mut coin = coin;
        coin.symbol = "YUSDT".into();
        let f = compute(&coin, &ind(&coin), Some(&btc), 900 * HOUR_MS).unwrap();
        assert!((f[25] - 2.0).abs() < 1e-9, "beta {}", f[25]);
        assert!((f[27] - 1.0).abs() < 1e-9);
        let fb = compute(&btc, &ind(&btc), Some(&btc), 900 * HOUR_MS).unwrap();
        assert!(fb[25].is_nan());
    }
}
