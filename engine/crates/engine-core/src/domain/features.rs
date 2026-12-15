//! Streaming indicators and the per-symbol store that feeds them.
//!
//! Indicators are updated once per completed 1h bar and read at decision
//! time with the latest price, so a live runner and the backtester feed them
//! the same way and pay O(1) per bar regardless of the lookback.

use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::domain::market::{Candle, HOUR_MS, Ms};

/// A streaming indicator over completed 1h bars.
///
/// `value` takes the latest traded price so a reading between bar closes
/// reflects the current market; it returns `None` until warmed up.
pub trait Indicator: Send {
    fn update(&mut self, bar: &Candle);
    fn value(&self, price: f64) -> Option<f64>;
}

/// The built-in indicators a strategy config can name.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum IndicatorSpec {
    /// Mean true range over `hours` bars as a fraction of price.
    Atr { hours: usize },
    /// `price / min(low over hours) - 1`.
    RiseFromLow { hours: usize },
    /// `1 - price / max(high over hours)`.
    DropFromHigh { hours: usize },
    /// `price / EMA - 1`, the EMA taken over completed `bar_hours`-wide
    /// closes (aligned as in `BucketCloses`).
    EmaDeviation { span: f64, bar_hours: usize },
    /// `MA(fast) / MA(slow) - 1` over completed `bar_hours`-wide closes:
    /// below 0 while the fast average sits under the slow one (a death
    /// cross), above 0 after a golden cross. With `ma: sma` and `fast: 1`
    /// it is the last completed close against the slow SMA.
    MaRatio {
        fast: usize,
        slow: usize,
        bar_hours: usize,
        #[serde(default)]
        ma: MaKind,
    },
    /// Wilder's RSI (0-100) over `period` completed `bar_hours`-wide closes.
    /// The live price is not used, so it moves only when a bar completes.
    Rsi { period: usize, bar_hours: usize },
    /// `price / close(hours ago) - 1`.
    Return { hours: usize },
    /// Quote turnover over the last `hours` bars.
    Turnover { hours: usize },
    /// Turnover over `hours` divided by the average turnover of an equal
    /// window within the last `baseline_hours`.
    TurnoverRatio { hours: usize, baseline_hours: usize },
}

/// How `IndicatorSpec::MaRatio` averages closes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaKind {
    #[default]
    Ema,
    Sma,
}

impl IndicatorSpec {
    pub fn build(&self) -> Box<dyn Indicator> {
        match *self {
            IndicatorSpec::Atr { hours } => Box::new(Atr::new(hours)),
            IndicatorSpec::RiseFromLow { hours } => {
                Box::new(RiseFromLow(RollingExtreme::new(hours, Extreme::Min)))
            }
            IndicatorSpec::DropFromHigh { hours } => {
                Box::new(DropFromHigh(RollingExtreme::new(hours, Extreme::Max)))
            }
            IndicatorSpec::EmaDeviation { span, bar_hours } => {
                Box::new(EmaDeviation::new(span, bar_hours))
            }
            IndicatorSpec::MaRatio {
                fast,
                slow,
                bar_hours,
                ma,
            } => Box::new(MaRatio::new(fast, slow, bar_hours, ma)),
            IndicatorSpec::Rsi { period, bar_hours } => Box::new(Rsi::new(period, bar_hours)),
            IndicatorSpec::Return { hours } => Box::new(Return::new(hours)),
            IndicatorSpec::Turnover { hours } => Box::new(Turnover(RollingSum::new(hours))),
            IndicatorSpec::TurnoverRatio {
                hours,
                baseline_hours,
            } => Box::new(TurnoverRatio {
                short: RollingSum::new(hours),
                long: RollingSum::new(baseline_hours),
            }),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let positive = |name: &str, v: usize| {
            if v == 0 {
                Err(format!("{name} must be > 0"))
            } else {
                Ok(())
            }
        };
        match *self {
            IndicatorSpec::Atr { hours }
            | IndicatorSpec::RiseFromLow { hours }
            | IndicatorSpec::DropFromHigh { hours }
            | IndicatorSpec::Return { hours }
            | IndicatorSpec::Turnover { hours } => positive("hours", hours),
            IndicatorSpec::EmaDeviation { span, bar_hours } => {
                positive("bar_hours", bar_hours)?;
                if !(span.is_finite() && span >= 1.0) {
                    return Err("span must be >= 1".into());
                }
                Ok(())
            }
            IndicatorSpec::MaRatio {
                fast,
                slow,
                bar_hours,
                ..
            } => {
                positive("bar_hours", bar_hours)?;
                positive("fast", fast)?;
                if slow <= fast {
                    return Err("ma_ratio needs fast < slow".into());
                }
                Ok(())
            }
            IndicatorSpec::Rsi { period, bar_hours } => {
                positive("period", period)?;
                positive("bar_hours", bar_hours)
            }
            IndicatorSpec::TurnoverRatio {
                hours,
                baseline_hours,
            } => {
                positive("hours", hours)?;
                if baseline_hours < hours {
                    return Err("baseline_hours must be >= hours".into());
                }
                Ok(())
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Extreme {
    Min,
    Max,
}

/// Rolling min or max over the last `n` values (monotonic deque).
struct RollingExtreme {
    n: usize,
    which: Extreme,
    seen: u64,
    deque: VecDeque<(u64, f64)>,
}

impl RollingExtreme {
    fn new(n: usize, which: Extreme) -> Self {
        Self {
            n,
            which,
            seen: 0,
            deque: VecDeque::new(),
        }
    }

    fn push(&mut self, v: f64) {
        let i = self.seen;
        self.seen += 1;
        while let Some(&(_, back)) = self.deque.back() {
            let dominated = match self.which {
                Extreme::Min => back >= v,
                Extreme::Max => back <= v,
            };
            if !dominated {
                break;
            }
            self.deque.pop_back();
        }
        self.deque.push_back((i, v));
        while let Some(&(j, _)) = self.deque.front() {
            if j + self.n as u64 <= i {
                self.deque.pop_front();
            } else {
                break;
            }
        }
    }

    fn get(&self) -> Option<f64> {
        if self.seen < self.n as u64 {
            return None;
        }
        self.deque.front().map(|&(_, v)| v)
    }
}

struct RollingSum {
    n: usize,
    window: VecDeque<f64>,
    sum: f64,
}

impl RollingSum {
    fn new(n: usize) -> Self {
        Self {
            n,
            window: VecDeque::with_capacity(n + 1),
            sum: 0.0,
        }
    }

    fn push(&mut self, v: f64) {
        self.window.push_back(v);
        self.sum += v;
        if self.window.len() > self.n
            && let Some(old) = self.window.pop_front()
        {
            self.sum -= old;
        }
    }

    fn get(&self) -> Option<f64> {
        (self.window.len() == self.n).then(|| self.sum.max(0.0))
    }
}

struct Atr {
    prev_close: Option<f64>,
    ranges: RollingSum,
    last_close: f64,
}

impl Atr {
    fn new(hours: usize) -> Self {
        Self {
            prev_close: None,
            ranges: RollingSum::new(hours),
            last_close: f64::NAN,
        }
    }
}

impl Indicator for Atr {
    fn update(&mut self, bar: &Candle) {
        let tr = match self.prev_close {
            Some(pc) => (bar.high - bar.low)
                .max((bar.high - pc).abs())
                .max((bar.low - pc).abs()),
            None => bar.high - bar.low,
        };
        self.ranges.push(tr);
        self.prev_close = Some(bar.close);
        self.last_close = bar.close;
    }

    fn value(&self, _price: f64) -> Option<f64> {
        let sum = self.ranges.get()?;
        (self.last_close > 0.0).then(|| sum / self.ranges.n as f64 / self.last_close)
    }
}

struct RiseFromLow(RollingExtreme);

impl Indicator for RiseFromLow {
    fn update(&mut self, bar: &Candle) {
        self.0.push(bar.low);
    }

    fn value(&self, price: f64) -> Option<f64> {
        let low = self.0.get()?;
        (low > 0.0).then(|| price / low - 1.0)
    }
}

struct DropFromHigh(RollingExtreme);

impl Indicator for DropFromHigh {
    fn update(&mut self, bar: &Candle) {
        self.0.push(bar.high);
    }

    fn value(&self, price: f64) -> Option<f64> {
        let high = self.0.get()?;
        (high > 0.0).then(|| 1.0 - price / high)
    }
}

/// The Unix epoch fell on a Thursday; weekly buckets start on Monday.
const MONDAY_OFFSET_MS: Ms = 4 * 24 * HOUR_MS;

/// Turns 1h bars into closes of `bar_hours`-wide buckets, reporting a close
/// only for buckets seen from their first hour. Buckets are aligned to
/// 00:00 UTC; a width that is a whole number of weeks starts on Monday.
struct BucketCloses {
    bucket_ms: Ms,
    offset_ms: Ms,
    current_bucket: Option<Ms>,
    current_close: f64,
    current_full: bool,
}

impl BucketCloses {
    fn new(bar_hours: usize) -> Self {
        Self {
            bucket_ms: bar_hours as Ms * HOUR_MS,
            offset_ms: if bar_hours.is_multiple_of(168) {
                MONDAY_OFFSET_MS
            } else {
                0
            },
            current_bucket: None,
            current_close: f64::NAN,
            current_full: false,
        }
    }

    /// Feeds one 1h bar and returns the close of the bucket it completes, if any.
    fn push(&mut self, bar: &Candle) -> Option<f64> {
        let mut completed = None;
        let ts = bar.ts - self.offset_ms;
        let bucket = ts.div_euclid(self.bucket_ms);
        if let Some(cur) = self.current_bucket
            && cur != bucket
        {
            if self.current_full {
                completed = Some(self.current_close);
            }
            self.current_bucket = None;
        }
        if self.current_bucket.is_none() {
            // A bucket first seen mid-way (data starts late) is not a full close.
            self.current_full = ts.rem_euclid(self.bucket_ms) == 0;
        }
        self.current_bucket = Some(bucket);
        self.current_close = bar.close;
        // The bar that ends exactly on a bucket boundary closes that bucket.
        if (ts + HOUR_MS).rem_euclid(self.bucket_ms) == 0 {
            if self.current_full {
                completed = Some(bar.close);
            }
            self.current_bucket = None;
        }
        completed
    }
}

struct Ema {
    alpha: f64,
    value: Option<f64>,
}

impl Ema {
    fn new(span: f64) -> Self {
        Self {
            alpha: 2.0 / (span + 1.0),
            value: None,
        }
    }

    fn push(&mut self, v: f64) {
        self.value = Some(match self.value {
            Some(e) => e + self.alpha * (v - e),
            None => v,
        });
    }
}

struct EmaDeviation {
    span: f64,
    buckets: BucketCloses,
    ema: Ema,
    completed: u64,
}

impl EmaDeviation {
    fn new(span: f64, bar_hours: usize) -> Self {
        Self {
            span,
            buckets: BucketCloses::new(bar_hours),
            ema: Ema::new(span),
            completed: 0,
        }
    }
}

impl Indicator for EmaDeviation {
    fn update(&mut self, bar: &Candle) {
        if let Some(close) = self.buckets.push(bar) {
            self.ema.push(close);
            self.completed += 1;
        }
    }

    fn value(&self, price: f64) -> Option<f64> {
        if (self.completed as f64) < self.span {
            return None;
        }
        let ema = self.ema.value?;
        (ema > 0.0).then(|| price / ema - 1.0)
    }
}

enum MovingAverage {
    Ema(Ema),
    Sma(RollingSum),
}

impl MovingAverage {
    fn new(kind: MaKind, n: usize) -> Self {
        match kind {
            MaKind::Ema => MovingAverage::Ema(Ema::new(n as f64)),
            MaKind::Sma => MovingAverage::Sma(RollingSum::new(n)),
        }
    }

    fn push(&mut self, v: f64) {
        match self {
            MovingAverage::Ema(e) => e.push(v),
            MovingAverage::Sma(s) => s.push(v),
        }
    }

    fn get(&self) -> Option<f64> {
        match self {
            MovingAverage::Ema(e) => e.value,
            MovingAverage::Sma(s) => s.get().map(|sum| sum / s.n as f64),
        }
    }
}

struct MaRatio {
    slow_n: usize,
    buckets: BucketCloses,
    fast: MovingAverage,
    slow: MovingAverage,
    completed: usize,
}

impl MaRatio {
    fn new(fast: usize, slow: usize, bar_hours: usize, kind: MaKind) -> Self {
        Self {
            slow_n: slow,
            buckets: BucketCloses::new(bar_hours),
            fast: MovingAverage::new(kind, fast),
            slow: MovingAverage::new(kind, slow),
            completed: 0,
        }
    }
}

impl Indicator for MaRatio {
    fn update(&mut self, bar: &Candle) {
        if let Some(close) = self.buckets.push(bar) {
            self.fast.push(close);
            self.slow.push(close);
            self.completed += 1;
        }
    }

    fn value(&self, _price: f64) -> Option<f64> {
        if self.completed < self.slow_n {
            return None;
        }
        let (fast, slow) = (self.fast.get()?, self.slow.get()?);
        (slow > 0.0).then(|| fast / slow - 1.0)
    }
}

/// Wilder-smoothed RSI: seeded with the simple mean of the first `period`
/// changes, then `avg = avg + (x - avg) / period`.
struct Rsi {
    period: usize,
    buckets: BucketCloses,
    prev_close: Option<f64>,
    changes: u64,
    avg_gain: f64,
    avg_loss: f64,
}

impl Rsi {
    fn new(period: usize, bar_hours: usize) -> Self {
        Self {
            period,
            buckets: BucketCloses::new(bar_hours),
            prev_close: None,
            changes: 0,
            avg_gain: 0.0,
            avg_loss: 0.0,
        }
    }
}

impl Indicator for Rsi {
    fn update(&mut self, bar: &Candle) {
        let Some(close) = self.buckets.push(bar) else {
            return;
        };
        if let Some(prev) = self.prev_close {
            let change = close - prev;
            let (gain, loss) = (change.max(0.0), (-change).max(0.0));
            self.changes += 1;
            let n = self.period as f64;
            if self.changes <= self.period as u64 {
                self.avg_gain += gain / n;
                self.avg_loss += loss / n;
            } else {
                self.avg_gain += (gain - self.avg_gain) / n;
                self.avg_loss += (loss - self.avg_loss) / n;
            }
        }
        self.prev_close = Some(close);
    }

    fn value(&self, _price: f64) -> Option<f64> {
        if self.changes < self.period as u64 {
            return None;
        }
        let total = self.avg_gain + self.avg_loss;
        Some(if total > 0.0 {
            100.0 * self.avg_gain / total
        } else {
            50.0
        })
    }
}

struct Return {
    hours: usize,
    closes: VecDeque<f64>,
}

impl Return {
    fn new(hours: usize) -> Self {
        Self {
            hours,
            closes: VecDeque::with_capacity(hours + 1),
        }
    }
}

impl Indicator for Return {
    fn update(&mut self, bar: &Candle) {
        self.closes.push_back(bar.close);
        if self.closes.len() > self.hours + 1 {
            self.closes.pop_front();
        }
    }

    fn value(&self, price: f64) -> Option<f64> {
        if self.closes.len() < self.hours + 1 {
            return None;
        }
        let base = *self.closes.front()?;
        (base > 0.0).then(|| price / base - 1.0)
    }
}

struct Turnover(RollingSum);

impl Indicator for Turnover {
    fn update(&mut self, bar: &Candle) {
        self.0.push(bar.turnover);
    }

    fn value(&self, _price: f64) -> Option<f64> {
        self.0.get()
    }
}

struct TurnoverRatio {
    short: RollingSum,
    long: RollingSum,
}

impl Indicator for TurnoverRatio {
    fn update(&mut self, bar: &Candle) {
        self.short.push(bar.turnover);
        self.long.push(bar.turnover);
    }

    fn value(&self, _price: f64) -> Option<f64> {
        let s = self.short.get()?;
        let l = self.long.get()?;
        let baseline = l * self.short.n as f64 / self.long.n as f64;
        (baseline > 0.0).then(|| s / baseline)
    }
}

/// Named indicators for every symbol, fed one completed 1h bar at a time.
pub struct FeatureStore {
    specs: Vec<(String, IndicatorSpec)>,
    by_symbol: BTreeMap<String, SymbolFeatures>,
}

struct SymbolFeatures {
    indicators: Vec<Box<dyn Indicator>>,
    last_bar_ts: Option<Ms>,
}

impl FeatureStore {
    pub fn new(specs: &BTreeMap<String, IndicatorSpec>) -> Self {
        Self {
            specs: specs.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            by_symbol: BTreeMap::new(),
        }
    }

    /// Feeds one completed 1h bar. Bars must arrive in time order per symbol;
    /// a repeated or older bar is ignored.
    pub fn on_bar(&mut self, symbol: &str, bar: &Candle) {
        let specs = &self.specs;
        let entry = self
            .by_symbol
            .entry(symbol.to_string())
            .or_insert_with(|| SymbolFeatures {
                indicators: specs.iter().map(|(_, s)| s.build()).collect(),
                last_bar_ts: None,
            });
        if entry.last_bar_ts.is_some_and(|t| bar.ts <= t) {
            return;
        }
        entry.last_bar_ts = Some(bar.ts);
        for ind in &mut entry.indicators {
            ind.update(bar);
        }
    }

    pub fn value(&self, symbol: &str, name: &str, price: f64) -> Option<f64> {
        let idx = self.specs.iter().position(|(n, _)| n == name)?;
        let v = self
            .by_symbol
            .get(symbol)?
            .indicators
            .get(idx)?
            .value(price)?;
        v.is_finite().then_some(v)
    }

    pub fn last_bar_ts(&self, symbol: &str) -> Option<Ms> {
        self.by_symbol.get(symbol)?.last_bar_ts
    }

    pub fn has(&self, name: &str) -> bool {
        self.specs.iter().any(|(n, _)| n == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(i: i64, o: f64, h: f64, l: f64, c: f64) -> Candle {
        Candle {
            ts: i * HOUR_MS,
            open: o,
            high: h,
            low: l,
            close: c,
            turnover: 10.0 * (i + 1) as f64,
        }
    }

    #[test]
    fn rolling_extreme_tracks_window() {
        let mut r = RollingExtreme::new(3, Extreme::Min);
        for v in [5.0, 3.0, 4.0] {
            r.push(v);
        }
        assert_eq!(r.get(), Some(3.0));
        r.push(6.0);
        assert_eq!(r.get(), Some(3.0));
        r.push(7.0);
        assert_eq!(r.get(), Some(4.0));
        r.push(8.0);
        assert_eq!(r.get(), Some(6.0));
    }

    #[test]
    fn rise_from_low_and_drop_from_high() {
        let mut low = IndicatorSpec::RiseFromLow { hours: 2 }.build();
        let mut high = IndicatorSpec::DropFromHigh { hours: 2 }.build();
        for b in [bar(0, 10.0, 11.0, 9.0, 10.0), bar(1, 10.0, 12.0, 8.0, 11.0)] {
            low.update(&b);
            high.update(&b);
        }
        assert!((low.value(10.0).unwrap() - 0.25).abs() < 1e-12);
        assert!((high.value(9.0).unwrap() - 0.25).abs() < 1e-12);
    }

    #[test]
    fn indicators_wait_for_warmup() {
        let mut atr = IndicatorSpec::Atr { hours: 3 }.build();
        atr.update(&bar(0, 10.0, 11.0, 9.0, 10.0));
        assert!(atr.value(10.0).is_none());
        atr.update(&bar(1, 10.0, 11.0, 9.0, 10.0));
        atr.update(&bar(2, 10.0, 11.0, 9.0, 10.0));
        assert!((atr.value(10.0).unwrap() - 0.2).abs() < 1e-12);
    }

    #[test]
    fn daily_ema_uses_completed_days_only() {
        let mut ema = IndicatorSpec::EmaDeviation {
            span: 1.0,
            bar_hours: 24,
        }
        .build();
        for h in 0..24 {
            ema.update(&bar(h, 10.0, 10.0, 10.0, if h == 23 { 20.0 } else { 10.0 }));
        }
        // span 1 = the last completed daily close.
        assert!((ema.value(30.0).unwrap() - 0.5).abs() < 1e-12);
        ema.update(&bar(24, 40.0, 40.0, 40.0, 40.0));
        assert!((ema.value(30.0).unwrap() - 0.5).abs() < 1e-12);
    }

    #[test]
    fn turnover_ratio_compares_to_baseline() {
        let mut r = IndicatorSpec::TurnoverRatio {
            hours: 1,
            baseline_hours: 4,
        }
        .build();
        for i in 0..4 {
            r.update(&bar(i, 1.0, 1.0, 1.0, 1.0));
        }
        // turnovers 10,20,30,40: last 40 vs mean 25.
        assert!((r.value(1.0).unwrap() - 1.6).abs() < 1e-12);
    }

    #[test]
    fn return_compares_with_close_hours_back() {
        let mut r = IndicatorSpec::Return { hours: 2 }.build();
        r.update(&bar(0, 1.0, 1.0, 1.0, 1.0));
        r.update(&bar(1, 1.0, 1.0, 1.0, 2.0));
        assert_eq!(r.value(4.0), None);
        r.update(&bar(2, 1.0, 1.0, 1.0, 4.0));
        assert!((r.value(4.0).unwrap() - 3.0).abs() < 1e-12);
    }

    #[test]
    fn ema_deviation_skips_partial_first_bucket() {
        let mut e = IndicatorSpec::EmaDeviation {
            span: 1.0,
            bar_hours: 2,
        }
        .build();
        // Hour 1 is the second half of bucket [0h, 2h): data starts mid-bucket.
        e.update(&bar(1, 1.0, 1.0, 1.0, 50.0));
        assert_eq!(e.value(110.0), None);
        e.update(&bar(2, 1.0, 1.0, 1.0, 90.0));
        e.update(&bar(3, 1.0, 1.0, 1.0, 100.0));
        assert!((e.value(110.0).unwrap() - 0.1).abs() < 1e-12);
    }

    #[test]
    fn ma_ratio_ema_turns_negative_after_a_fall() {
        let mut e = IndicatorSpec::MaRatio {
            fast: 2,
            slow: 4,
            bar_hours: 1,
            ma: MaKind::Ema,
        }
        .build();
        for i in 0..3 {
            e.update(&bar(i, 1.0, 1.0, 1.0, 10.0));
        }
        assert_eq!(e.value(10.0), None);
        e.update(&bar(3, 1.0, 1.0, 1.0, 10.0));
        assert!(e.value(10.0).unwrap().abs() < 1e-12);
        e.update(&bar(4, 1.0, 1.0, 1.0, 5.0));
        // fast alpha 2/3 -> 6.667, slow alpha 2/5 -> 8.0.
        assert!((e.value(0.0).unwrap() - (20.0 / 3.0 / 8.0 - 1.0)).abs() < 1e-12);
    }

    #[test]
    fn ma_ratio_sma_of_one_is_last_close_over_slow_mean() {
        let mut e = IndicatorSpec::MaRatio {
            fast: 1,
            slow: 3,
            bar_hours: 1,
            ma: MaKind::Sma,
        }
        .build();
        for (i, c) in [6.0, 9.0, 12.0, 3.0].into_iter().enumerate() {
            e.update(&bar(i as i64, 1.0, 1.0, 1.0, c));
        }
        // last 3 closes 9, 12, 3: mean 8, last 3.
        assert!((e.value(100.0).unwrap() - (3.0 / 8.0 - 1.0)).abs() < 1e-12);
    }

    #[test]
    fn ma_kind_defaults_to_ema() {
        let spec: IndicatorSpec =
            serde_json::from_str(r#"{"kind":"ma_ratio","fast":50,"slow":200,"bar_hours":24}"#)
                .unwrap();
        assert!(matches!(
            spec,
            IndicatorSpec::MaRatio {
                ma: MaKind::Ema,
                ..
            }
        ));
    }

    #[test]
    fn weekly_buckets_start_on_monday() {
        let mut e = IndicatorSpec::EmaDeviation {
            span: 1.0,
            bar_hours: 168,
        }
        .build();
        // Hour 96 is Monday 1970-01-05 00:00 UTC; the days before it are a partial week.
        for h in 0..96 + 168 {
            let close = if h == 96 + 167 { 20.0 } else { 10.0 };
            e.update(&bar(h, 1.0, 1.0, 1.0, close));
        }
        assert!((e.value(30.0).unwrap() - 0.5).abs() < 1e-12);
    }

    #[test]
    fn rsi_follows_wilder_smoothing() {
        let mut r = IndicatorSpec::Rsi {
            period: 2,
            bar_hours: 1,
        }
        .build();
        for (i, c) in [10.0, 12.0].into_iter().enumerate() {
            r.update(&bar(i as i64, 1.0, 1.0, 1.0, c));
        }
        assert_eq!(r.value(0.0), None);
        r.update(&bar(2, 1.0, 1.0, 1.0, 11.0));
        // seed: gain (2+0)/2 = 1, loss (0+1)/2 = 0.5 -> 66.67.
        assert!((r.value(0.0).unwrap() - 200.0 / 3.0).abs() < 1e-9);
        r.update(&bar(3, 1.0, 1.0, 1.0, 8.0));
        // gain 1 + (0-1)/2 = 0.5, loss 0.5 + (3-0.5)/2 = 1.75 -> 22.22.
        assert!((r.value(0.0).unwrap() - 100.0 * 0.5 / 2.25).abs() < 1e-9);
    }

    #[test]
    fn rsi_on_daily_bars_ignores_intraday_hours() {
        let mut r = IndicatorSpec::Rsi {
            period: 1,
            bar_hours: 24,
        }
        .build();
        for h in 0..48 {
            let close = if h < 24 { 10.0 } else { 9.0 + (h % 2) as f64 };
            r.update(&bar(h, 1.0, 1.0, 1.0, close));
        }
        // day 2 closes at hour 47 = 10.0, unchanged from day 1.
        assert_eq!(r.value(0.0), Some(50.0));
    }

    #[test]
    fn new_indicator_bounds_are_validated() {
        let bad = [
            IndicatorSpec::MaRatio {
                fast: 200,
                slow: 50,
                bar_hours: 24,
                ma: MaKind::Ema,
            },
            IndicatorSpec::MaRatio {
                fast: 0,
                slow: 50,
                bar_hours: 24,
                ma: MaKind::Sma,
            },
            IndicatorSpec::Rsi {
                period: 0,
                bar_hours: 24,
            },
            IndicatorSpec::Rsi {
                period: 14,
                bar_hours: 0,
            },
        ];
        for spec in bad {
            assert!(spec.validate().is_err(), "{spec:?}");
        }
    }

    #[test]
    fn store_ignores_stale_bars() {
        let mut specs = BTreeMap::new();
        specs.insert("ret".to_string(), IndicatorSpec::Return { hours: 1 });
        let mut store = FeatureStore::new(&specs);
        store.on_bar("A", &bar(0, 1.0, 1.0, 1.0, 2.0));
        store.on_bar("A", &bar(1, 1.0, 1.0, 1.0, 4.0));
        store.on_bar("A", &bar(0, 1.0, 1.0, 1.0, 100.0));
        assert!((store.value("A", "ret", 3.0).unwrap() - 0.5).abs() < 1e-12);
        assert_eq!(store.value("A", "nope", 3.0), None);
    }
}
