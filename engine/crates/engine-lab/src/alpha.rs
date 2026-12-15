//! Batch-3 coin factors (factor lab `prereg/batch3.md`): 40 Alpha158
//! features (Qlib definitions) on daily bars built from the 1h store.
//!
//! The daily bar of UTC day `j` exists when the store holds at least 22 of
//! its hours: O = open of the first stored hour, H = max high, L = min low,
//! C = close of the last stored hour, V = summed base volume. The value for
//! day `t` uses days up to `t - 1`. A factor is NaN when any daily bar it
//! needs is missing or the result is not finite.

#[cfg(test)]
use crate::panel::HOUR_MS;
use crate::panel::{DAY_MS, Series};

pub const NAMES: [&str; 40] = [
    "RSQR20", "RSQR60", "RSQR30", "CORR60", "RSQR5", "CNTN60", "WVMA5", "IMAX60", "WVMA20",
    "CORR10", "CNTP20", "CORR30", "KLOW", "VSUMP10", "IMAX20", "CORR20", "VSUMP60", "WVMA60",
    "KUP2", "VSTD20", "CORR5", "IMIN60", "WVMA10", "CORD5", "VSTD5", "VSUMP5", "CORD10", "IMAX30",
    "VSTD10", "IMIN20", "CORD20", "VSUMP30", "HIGH0", "MAX5", "SUMP60", "RESI60", "CORD60",
    "MIN60", "RSQR10", "RANK30",
];

const NAN: f64 = f64::NAN;
const EPS: f64 = 1e-12;
const MIN_HOURS: usize = 22;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DayBar {
    pub o: f64,
    pub h: f64,
    pub l: f64,
    pub c: f64,
    pub v: f64,
}

/// Daily bars of one coin from the first stored day on; `None` for a day
/// with fewer than 22 stored hours.
pub struct Daily {
    pub day0_ms: i64,
    pub bars: Vec<Option<DayBar>>,
}

impl Daily {
    pub fn new(s: &Series) -> Daily {
        let Some(&t0) = s.ts.first() else {
            return Daily {
                day0_ms: 0,
                bars: Vec::new(),
            };
        };
        let day0_ms = t0.div_euclid(DAY_MS) * DAY_MS;
        let n_days = (s.ts[s.ts.len() - 1] - day0_ms) / DAY_MS + 1;
        let mut acc: Vec<(usize, DayBar)> = vec![
            (
                0,
                DayBar {
                    o: NAN,
                    h: f64::NEG_INFINITY,
                    l: f64::INFINITY,
                    c: NAN,
                    v: 0.0,
                }
            );
            n_days as usize
        ];
        for k in 0..s.ts.len() {
            if !s.real[k] {
                continue;
            }
            let (n, d) = &mut acc[((s.ts[k] - day0_ms) / DAY_MS) as usize];
            let b = s.bars[k];
            if *n == 0 {
                d.o = b.o;
            }
            *n += 1;
            d.h = d.h.max(b.h);
            d.l = d.l.min(b.l);
            d.c = b.c;
            d.v += s.volume[k];
        }
        let bars = acc
            .into_iter()
            .map(|(n, d)| (n >= MIN_HOURS).then_some(d))
            .collect();
        Daily { day0_ms, bars }
    }

    /// Index of the daily bar of the day starting at `day_ms`.
    fn index_of(&self, day_ms: i64) -> Option<usize> {
        if day_ms < self.day0_ms {
            return None;
        }
        let j = ((day_ms - self.day0_ms) / DAY_MS) as usize;
        (j < self.bars.len()).then_some(j)
    }

    /// `Some(close of day t - 1)` (None when that day has no bar) when day
    /// `t - 1` lies in the coin's daily range, else None.
    pub fn close_before(&self, day_ms: i64) -> Option<Option<f64>> {
        let j = self.index_of(day_ms - DAY_MS)?;
        Some(self.bars[j].map(|b| b.c))
    }

    /// The `n` bars ending at `j`, oldest first, if all exist.
    fn last(&self, j: usize, n: usize) -> Option<Vec<DayBar>> {
        if j + 1 < n {
            return None;
        }
        self.bars[j + 1 - n..=j].iter().copied().collect()
    }
}

fn finite(x: f64) -> f64 {
    if x.is_finite() { x } else { NAN }
}

fn mean(x: &[f64]) -> f64 {
    x.iter().sum::<f64>() / x.len() as f64
}

/// Sample (ddof 1) standard deviation.
fn std1(x: &[f64]) -> f64 {
    let m = mean(x);
    (x.iter().map(|v| (v - m) * (v - m)).sum::<f64>() / (x.len() - 1) as f64).sqrt()
}

/// OLS of `y` on 0..n-1: (R squared as 1 - SSR / (SST + EPS), residual of
/// the last point).
fn ols(y: &[f64]) -> (f64, f64) {
    let n = y.len() as f64;
    let tm = (n - 1.0) / 2.0;
    let ym = mean(y);
    let (mut sty, mut stt) = (0.0, 0.0);
    for (i, v) in y.iter().enumerate() {
        let t = i as f64 - tm;
        sty += t * (v - ym);
        stt += t * t;
    }
    let slope = sty / stt;
    let (mut ssr, mut sst) = (0.0, 0.0);
    for (i, v) in y.iter().enumerate() {
        let fit = ym + slope * (i as f64 - tm);
        ssr += (v - fit) * (v - fit);
        sst += (v - ym) * (v - ym);
    }
    let last = y[y.len() - 1] - (ym + slope * (n - 1.0 - tm));
    (1.0 - ssr / (sst + EPS), last)
}

fn corr(x: &[f64], y: &[f64]) -> f64 {
    let (mx, my) = (mean(x), mean(y));
    let (mut sxy, mut sxx, mut syy) = (0.0, 0.0, 0.0);
    for (a, b) in x.iter().zip(y) {
        sxy += (a - mx) * (b - my);
        sxx += (a - mx) * (a - mx);
        syy += (b - my) * (b - my);
    }
    sxy / (sxx * syy + EPS).sqrt()
}

/// `(d - a) / d` with `a` the first position (oldest = 0) of the extreme.
fn idx_ext(x: &[f64], max: bool) -> f64 {
    let mut a = 0;
    for (i, v) in x.iter().enumerate() {
        if (max && *v > x[a]) || (!max && *v < x[a]) {
            a = i;
        }
    }
    (x.len() - a) as f64 / x.len() as f64
}

/// Ratio of positive (`up`) part sum to absolute sum of a difference series.
fn share_up(diff: &[f64]) -> f64 {
    let up: f64 = diff.iter().map(|d| d.max(0.0)).sum();
    let ab: f64 = diff.iter().map(|d| d.abs()).sum();
    up / (ab + EPS)
}

/// Window helpers over the bars ending at day `t - 1`.
struct W<'a> {
    d: &'a Daily,
    j: usize,
}

impl W<'_> {
    fn bars(&self, n: usize) -> Option<Vec<DayBar>> {
        self.d.last(self.j, n)
    }

    /// `n` (bar, previous bar) pairs.
    fn pairs(&self, n: usize) -> Option<Vec<(DayBar, DayBar)>> {
        let b = self.bars(n + 1)?;
        Some(b.windows(2).map(|w| (w[1], w[0])).collect())
    }

    fn rsqr(&self, n: usize) -> f64 {
        self.bars(n)
            .map(|b| ols(&b.iter().map(|x| x.c).collect::<Vec<_>>()).0)
            .unwrap_or(NAN)
    }

    fn resi(&self, n: usize) -> f64 {
        self.bars(n)
            .map(|b| ols(&b.iter().map(|x| x.c).collect::<Vec<_>>()).1 / b[n - 1].c)
            .unwrap_or(NAN)
    }

    fn corr_cv(&self, n: usize) -> f64 {
        self.bars(n)
            .map(|b| {
                let x: Vec<f64> = b.iter().map(|x| x.c).collect();
                let y: Vec<f64> = b.iter().map(|x| (x.v + 1.0).ln()).collect();
                corr(&x, &y)
            })
            .unwrap_or(NAN)
    }

    fn cord(&self, n: usize) -> f64 {
        self.pairs(n)
            .map(|p| {
                let x: Vec<f64> = p.iter().map(|(b, a)| b.c / a.c).collect();
                let y: Vec<f64> = p.iter().map(|(b, a)| (b.v / a.v + 1.0).ln()).collect();
                corr(&x, &y)
            })
            .unwrap_or(NAN)
    }

    fn cnt(&self, n: usize, up: bool) -> f64 {
        self.pairs(n)
            .map(|p| {
                let k = p
                    .iter()
                    .filter(|(b, a)| if up { b.c > a.c } else { b.c < a.c })
                    .count();
                k as f64 / n as f64
            })
            .unwrap_or(NAN)
    }

    fn wvma(&self, n: usize) -> f64 {
        self.pairs(n)
            .map(|p| {
                let x: Vec<f64> = p
                    .iter()
                    .map(|(b, a)| (b.c / a.c - 1.0).abs() * b.v)
                    .collect();
                std1(&x) / (mean(&x) + EPS)
            })
            .unwrap_or(NAN)
    }

    fn vsump(&self, n: usize) -> f64 {
        self.pairs(n)
            .map(|p| share_up(&p.iter().map(|(b, a)| b.v - a.v).collect::<Vec<_>>()))
            .unwrap_or(NAN)
    }

    fn sump(&self, n: usize) -> f64 {
        self.pairs(n)
            .map(|p| share_up(&p.iter().map(|(b, a)| b.c - a.c).collect::<Vec<_>>()))
            .unwrap_or(NAN)
    }

    fn vstd(&self, n: usize) -> f64 {
        self.bars(n)
            .map(|b| std1(&b.iter().map(|x| x.v).collect::<Vec<_>>()) / (b[n - 1].v + EPS))
            .unwrap_or(NAN)
    }

    fn imax(&self, n: usize) -> f64 {
        self.bars(n)
            .map(|b| idx_ext(&b.iter().map(|x| x.h).collect::<Vec<_>>(), true))
            .unwrap_or(NAN)
    }

    fn imin(&self, n: usize) -> f64 {
        self.bars(n)
            .map(|b| idx_ext(&b.iter().map(|x| x.l).collect::<Vec<_>>(), false))
            .unwrap_or(NAN)
    }

    fn max_h(&self, n: usize) -> f64 {
        self.bars(n)
            .map(|b| b.iter().map(|x| x.h).fold(f64::NEG_INFINITY, f64::max) / b[n - 1].c)
            .unwrap_or(NAN)
    }

    fn min_l(&self, n: usize) -> f64 {
        self.bars(n)
            .map(|b| b.iter().map(|x| x.l).fold(f64::INFINITY, f64::min) / b[n - 1].c)
            .unwrap_or(NAN)
    }

    fn rank(&self, n: usize) -> f64 {
        self.bars(n)
            .map(|b| {
                let c = b[n - 1].c;
                b.iter().filter(|x| x.c <= c).count() as f64 / n as f64
            })
            .unwrap_or(NAN)
    }

    fn bar(&self, f: impl Fn(DayBar) -> f64) -> f64 {
        self.d.bars[self.j].map(f).unwrap_or(NAN)
    }
}

/// The 40 factors for the day starting at `day_ms`, or None when day
/// `t - 1` is outside the coin's daily range.
pub fn compute(d: &Daily, day_ms: i64) -> Option<[f64; 40]> {
    let j = d.index_of(day_ms - DAY_MS)?;
    let w = W { d, j };
    let f = [
        w.rsqr(20),
        w.rsqr(60),
        w.rsqr(30),
        w.corr_cv(60),
        w.rsqr(5),
        w.cnt(60, false),
        w.wvma(5),
        w.imax(60),
        w.wvma(20),
        w.corr_cv(10),
        w.cnt(20, true),
        w.corr_cv(30),
        w.bar(|b| (b.o.min(b.c) - b.l) / b.o),
        w.vsump(10),
        w.imax(20),
        w.corr_cv(20),
        w.vsump(60),
        w.wvma(60),
        w.bar(|b| (b.h - b.o.max(b.c)) / (b.h - b.l + EPS)),
        w.vstd(20),
        w.corr_cv(5),
        w.imin(60),
        w.wvma(10),
        w.cord(5),
        w.vstd(5),
        w.vsump(5),
        w.cord(10),
        w.imax(30),
        w.vstd(10),
        w.imin(20),
        w.cord(20),
        w.vsump(30),
        w.bar(|b| b.h / b.c),
        w.max_h(5),
        w.sump(60),
        w.resi(60),
        w.cord(60),
        w.min_l(60),
        w.rsqr(10),
        w.rank(30),
    ];
    Some(f.map(finite))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOURS: i64 = DAY_MS / HOUR_MS;

    fn series(days: &[(f64, f64, f64, f64, f64)], skip_hours: &[usize]) -> Series {
        let mut rows = Vec::new();
        for (i, &(o, h, l, c, v)) in days.iter().enumerate() {
            for k in 0..HOURS as usize {
                let idx = i * HOURS as usize + k;
                if skip_hours.contains(&idx) {
                    continue;
                }
                let ts = (i as i64 * HOURS + k as i64) * HOUR_MS;
                let bo = if k == 0 { o } else { c };
                rows.push([ts as f64, bo, h, l, c, v / HOURS as f64, 0.0]);
            }
        }
        Series::from_rows("X", &rows, 0, 0)
    }

    #[test]
    fn daily_bar_needs_22_hours() {
        let s = series(&[(1.0, 2.0, 0.5, 1.5, 24.0); 3], &[24, 25, 26]);
        let d = Daily::new(&s);
        assert_eq!(d.bars.len(), 3);
        assert!(d.bars[0].is_some());
        assert!(d.bars[1].is_none());
        let b = d.bars[2].unwrap();
        assert_eq!((b.o, b.h, b.l, b.c), (1.0, 2.0, 0.5, 1.5));
        assert!((b.v - 24.0).abs() < 1e-9);
    }

    #[test]
    fn value_uses_previous_day_only() {
        let mut days = vec![(1.0, 1.2, 0.9, 1.0, 10.0); 70];
        days[69] = (100.0, 120.0, 90.0, 100.0, 10.0);
        let d = Daily::new(&series(&days, &[]));
        let f = compute(&d, 69 * DAY_MS).unwrap();
        // KLOW of day 68: (min(o, c) - l) / o = (1.0 - 0.9) / 1.0.
        assert!((f[12] - 0.1).abs() < 1e-12);
        // HIGH0 of day 68.
        assert!((f[32] - 1.2).abs() < 1e-12);
    }

    #[test]
    fn missing_day_makes_window_nan() {
        let days = vec![(1.0, 1.2, 0.9, 1.0, 10.0); 70];
        let d = Daily::new(&series(&days, &[24 * 40, 24 * 40 + 1, 24 * 40 + 2]));
        let f = compute(&d, 69 * DAY_MS).unwrap();
        assert!(f[1].is_nan()); // RSQR60 spans day 40
        assert!(!f[0].is_nan()); // RSQR20 does not
    }

    #[test]
    fn index_extremes_and_rank() {
        let c = [3.0, 5.0, 1.0, 5.0, 2.0];
        assert!((idx_ext(&c, true) - 4.0 / 5.0).abs() < 1e-12); // first max at 1
        assert!((idx_ext(&c, false) - 3.0 / 5.0).abs() < 1e-12); // min at 2
        let (r2, res) = ols(&[1.0, 2.0, 3.0]);
        assert!((r2 - 1.0).abs() < 1e-9 && res.abs() < 1e-12);
    }
}
