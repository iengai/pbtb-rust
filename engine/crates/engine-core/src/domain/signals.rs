//! Signals on intraday bars: numbers computed from a symbol's last completed
//! bars, for entries and exits decided at a bar's close.

use serde::{Deserialize, Serialize};

use crate::domain::account::Account;
use crate::domain::market::Ms;
use crate::domain::strategy::in_bounds;

/// Wilder smoothing never forgets its first bar. After this many lengths a
/// bar's remaining weight is about e^-20, so a run started anywhere, a
/// backtest or a restarted bot, reads the same value.
const RSI_MEMORY: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BarSignal {
    /// Close over the close `bars` bars before, minus 1.
    Return { bars: usize },
    /// Distance of the close from the simple moving average of the last
    /// `length` closes (this one included), in their population standard
    /// deviations: at or below -2 is a close under the lower band of a
    /// (length, 2) Bollinger. No value while the closes are all equal.
    ZScore { length: usize },
    /// Wilder's relative strength index of the closes, 0 to 100; 50 while
    /// the closes are all equal.
    Rsi { length: usize },
    /// Close over the highest high of the last `bars` bars (this one
    /// included), minus 1.
    FromHigh { bars: usize },
}

impl BarSignal {
    pub fn is_valid(&self) -> bool {
        match *self {
            BarSignal::ZScore { length } => length > 1,
            BarSignal::Return { bars: n }
            | BarSignal::Rsi { length: n }
            | BarSignal::FromHigh { bars: n } => n > 0,
        }
    }

    /// How many completed bars' closes the signal reads.
    pub fn closes(&self) -> usize {
        match *self {
            BarSignal::Return { bars } => bars + 1,
            BarSignal::ZScore { length } => length,
            BarSignal::Rsi { length } => RSI_MEMORY * length + 1,
            BarSignal::FromHigh { .. } => 1,
        }
    }

    /// How many completed bars' highs the signal reads.
    pub fn highs(&self) -> usize {
        match *self {
            BarSignal::FromHigh { bars } => bars,
            _ => 0,
        }
    }

    /// The value on the `width` bars completed by `at`; `None` when one of
    /// them is missing.
    pub fn value(&self, account: &Account, symbol: &str, at: Ms, width: Ms) -> Option<f64> {
        let closes = account.last_closes(symbol, at, width, self.closes())?;
        let last = *closes.last()?;
        match *self {
            BarSignal::Return { .. } => Some(last / closes.first()? - 1.0),
            BarSignal::ZScore { .. } => {
                let n = closes.len() as f64;
                let mean = closes.iter().sum::<f64>() / n;
                let var = closes.iter().map(|c| (c - mean).powi(2)).sum::<f64>() / n;
                // Rounding leaves a variance near 1e-32 on equal closes.
                (var.sqrt() > 1e-12 * mean).then(|| (last - mean) / var.sqrt())
            }
            BarSignal::Rsi { length } => Some(rsi(&closes, length)),
            BarSignal::FromHigh { bars } => {
                Some(last / account.highest_high(symbol, at, width, bars)? - 1.0)
            }
        }
    }
}

fn rsi(closes: &[f64], length: usize) -> f64 {
    let keep = 1.0 - 1.0 / length as f64;
    let (up, down) = closes.windows(2).fold((0.0, 0.0), |(up, down), w| {
        let d = w[1] - w[0];
        (up * keep + d.max(0.0), down * keep + (-d).max(0.0))
    });
    if up + down > 0.0 {
        100.0 * up / (up + down)
    } else {
        50.0
    }
}

/// A signal within bounds, each optional and inclusive.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BarCondition {
    pub signal: BarSignal,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
}

impl BarCondition {
    pub fn is_valid(&self) -> bool {
        let finite = |v: Option<f64>| v.is_none_or(f64::is_finite);
        self.signal.is_valid()
            && (self.min.is_some() || self.max.is_some())
            && finite(self.min)
            && finite(self.max)
            && self.min.zip(self.max).is_none_or(|(lo, hi)| lo <= hi)
    }

    /// Whether the signal has a value there and it is within bounds.
    pub fn holds(&self, account: &Account, symbol: &str, at: Ms, width: Ms) -> bool {
        self.signal
            .value(account, symbol, at, width)
            .is_some_and(|v| in_bounds(v, self.min, self.max))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::account::IntradayHistory;
    use crate::domain::market::MINUTE_MS;

    fn account(bars: &[(f64, f64)]) -> (Account, Ms) {
        let history = IntradayHistory {
            width: MINUTE_MS,
            closes: 1000,
            highs: 1000,
        };
        let mut a = Account::new(100.0);
        for (i, &(high, close)) in bars.iter().enumerate() {
            a.observe_bar("X", (i as Ms + 1) * MINUTE_MS, high, close, &history);
        }
        (a, bars.len() as Ms * MINUTE_MS)
    }

    fn closes(c: &[f64]) -> (Account, Ms) {
        account(&c.iter().map(|&c| (c, c)).collect::<Vec<_>>())
    }

    #[test]
    fn return_and_from_high_read_the_last_bars() {
        let (a, at) = account(&[
            (130.0, 100.0),
            (120.0, 110.0),
            (112.0, 108.0),
            (109.0, 99.0),
        ]);
        let v = |s: BarSignal| s.value(&a, "X", at, MINUTE_MS);
        assert_eq!(v(BarSignal::Return { bars: 2 }), Some(99.0 / 110.0 - 1.0));
        assert_eq!(v(BarSignal::FromHigh { bars: 3 }), Some(99.0 / 120.0 - 1.0));
        assert_eq!(v(BarSignal::FromHigh { bars: 4 }), Some(99.0 / 130.0 - 1.0));
        assert_eq!(v(BarSignal::Return { bars: 4 }), None, "a bar is missing");
        assert_eq!(v(BarSignal::FromHigh { bars: 5 }), None);
    }

    #[test]
    fn z_score_uses_the_population_deviation() {
        let (a, at) = closes(&[1.0, 2.0, 3.0, 4.0]);
        let z = BarSignal::ZScore { length: 4 }.value(&a, "X", at, MINUTE_MS);
        assert!((z.unwrap() - 1.5 / 1.25f64.sqrt()).abs() < 1e-12);
        let (a, at) = closes(&[0.1; 30]);
        let z = BarSignal::ZScore { length: 20 }.value(&a, "X", at, MINUTE_MS);
        assert_eq!(z, None);
    }

    #[test]
    fn rsi_matches_wilder_and_does_not_depend_on_where_the_run_started() {
        let path: Vec<f64> = (0..700)
            .map(|i| 100.0 + (f64::from(i) * 0.7).sin() + (f64::from(i) * 0.13).cos() * 2.0)
            .collect();
        // Wilder's recursion over the whole path.
        let (mut up, mut down) = (0.0, 0.0);
        for w in path.windows(2) {
            let d: f64 = w[1] - w[0];
            up = (up * 13.0 + d.max(0.0)) / 14.0;
            down = (down * 13.0 + (-d).max(0.0)) / 14.0;
        }
        let expected = 100.0 - 100.0 / (1.0 + up / down);
        let rsi = BarSignal::Rsi { length: 14 };
        let (a, at) = closes(&path);
        let v = rsi.value(&a, "X", at, MINUTE_MS).unwrap();
        assert!((v - expected).abs() < 1e-6, "{v} {expected}");
        let (a, at) = closes(&path[path.len() - rsi.closes()..]);
        assert_eq!(rsi.value(&a, "X", at, MINUTE_MS), Some(v));
    }

    #[test]
    fn a_wide_bar_s_high_covers_all_its_minutes_and_an_open_bar_is_not_read() {
        let width = 5 * MINUTE_MS;
        let history = IntradayHistory {
            width,
            closes: 2,
            highs: 2,
        };
        let mut a = Account::new(100.0);
        for i in 0..12 {
            let high = if i == 1 { 150.0 } else { 100.0 + i as f64 };
            a.observe_bar("X", (i + 1) * MINUTE_MS, high, 100.0, &history);
        }
        // Minutes 0-4 and 5-9 are complete; 10 and 11 belong to an open bar.
        let at = 12 * MINUTE_MS;
        assert_eq!(a.highest_high("X", at, width, 1), Some(109.0));
        assert_eq!(a.highest_high("X", at, width, 2), Some(150.0));
        assert_eq!(a.last_closes("X", at, width, 2), Some(vec![100.0, 100.0]));
    }
}
