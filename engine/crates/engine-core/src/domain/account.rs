//! Account and position state, and how a fill changes it.
//!
//! The backtester, paper trading and the live reconciler all apply fills
//! through `Account::apply_fill`, so positions evolve the same way everywhere.

use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::domain::market::{Ms, OrderSide, Side};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Position {
    pub side: Side,
    /// Base quantity, always > 0.
    pub qty: f64,
    pub avg_price: f64,
    /// Fills that opened or added, including the first.
    pub legs: u32,
    pub last_fill_price: f64,
    pub last_fill_qty: f64,
    /// Price of the fill that opened the position; 0 in state saved before
    /// it was recorded.
    #[serde(default)]
    pub first_fill_price: f64,
    /// Quantity of the fill that opened the position; 0 in state saved
    /// before it was recorded.
    #[serde(default)]
    pub first_fill_qty: f64,
    pub opened_ms: Ms,
    /// Time of the last opening or add fill; 0 in state saved before it was
    /// recorded.
    #[serde(default)]
    pub last_fill_ms: Ms,
    /// Most favourable price seen since the last opening or add fill; drives
    /// trailing exits.
    pub best_price: f64,
    /// Most favourable 1m close seen since the last opening or add fill; 0
    /// before the first and in state saved before it was recorded.
    #[serde(default)]
    pub best_close: f64,
    /// Partial closes since the last opening or add fill.
    #[serde(default)]
    pub reductions: u32,
    /// Quantity those partial closes took off.
    #[serde(default)]
    pub reduced_qty: f64,
}

impl Position {
    pub fn notional(&self, price: f64) -> f64 {
        self.qty * price
    }

    pub fn unrealized(&self, price: f64) -> f64 {
        self.side.sign() * (price - self.avg_price) * self.qty
    }

    /// Records a bar: the best price and the best close are the extremes in
    /// this side's favour.
    pub fn observe(&mut self, high: f64, low: f64, close: f64) {
        let better = match self.side {
            Side::Long => f64::max,
            Side::Short => f64::min,
        };
        let extreme = match self.side {
            Side::Long => high,
            Side::Short => low,
        };
        self.best_price = better(self.best_price, extreme);
        self.best_close = if self.best_close > 0.0 {
            better(self.best_close, close)
        } else {
            close
        };
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Account {
    /// Cash: deposits plus realized PnL minus fees.
    pub balance: f64,
    pub positions: BTreeMap<String, Position>,
    /// When each symbol's last position fully closed.
    pub last_exit_ms: BTreeMap<String, Ms>,
    /// When each symbol last had a position closed by a fill that realized a loss
    /// before fees.
    #[serde(default)]
    pub last_loss_exit_ms: BTreeMap<String, Ms>,
    /// Positions opened per UTC day number.
    pub opened_per_day: BTreeMap<i64, u32>,
    /// Per flat symbol that is observed: the highest high and lowest low
    /// since its last position closed (since the first observation before
    /// any close). Drives pullback entries.
    #[serde(default)]
    pub flat_range: BTreeMap<String, (f64, f64)>,
    /// Per symbol, the closes of completed intraday bars as `(end, close)`,
    /// oldest first. Drives moving-average levels and bar signals.
    #[serde(default)]
    pub closes: BTreeMap<String, VecDeque<(Ms, f64)>>,
    /// Per symbol, the highs of intraday bars as `(end, high)`, oldest first;
    /// the newest may still be forming. Not saved: it can span hundreds of
    /// bars, and a restarted run rebuilds it from 1m candles.
    #[serde(skip)]
    pub highs: BTreeMap<String, VecDeque<(Ms, f64)>>,
    /// When the newest position was opened, on any symbol; 0 before the
    /// first and in state saved before it was recorded.
    #[serde(default)]
    pub last_opened_ms: Ms,
}

/// The completed intraday bars a strategy reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IntradayHistory {
    /// Bar length.
    pub width: Ms,
    /// Closes per symbol.
    pub closes: usize,
    /// Highs per symbol.
    pub highs: usize,
}

impl IntradayHistory {
    /// Closes to keep: the level in force during a minute reads the bar before.
    pub fn kept_closes(&self) -> usize {
        self.closes + 1
    }

    /// Bars whose 1m candles rebuild everything kept.
    pub fn bars(&self) -> usize {
        self.kept_closes().max(self.highs)
    }
}

/// One executed quantity at one price, for `Account::apply_fill`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Execution {
    /// The position side the fill belongs to.
    pub side: Side,
    pub order_side: OrderSide,
    pub qty: f64,
    pub price: f64,
    pub fee: f64,
    pub ts: Ms,
}

/// What a fill did to the account.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FillEffect {
    pub realized: f64,
    pub closed: bool,
    pub opened: bool,
}

impl Account {
    pub fn new(balance: f64) -> Self {
        Self {
            balance,
            ..Self::default()
        }
    }

    pub fn equity(&self, price_of: impl Fn(&str) -> Option<f64>) -> f64 {
        self.balance
            + self
                .positions
                .iter()
                .map(|(s, p)| p.unrealized(price_of(s).unwrap_or(p.avg_price)))
                .sum::<f64>()
    }

    pub fn total_notional(&self, price_of: impl Fn(&str) -> Option<f64>) -> f64 {
        self.positions
            .iter()
            .map(|(s, p)| p.notional(price_of(s).unwrap_or(p.avg_price)))
            .sum()
    }

    /// Settles one funding payment on `symbol`'s position at `price`: a
    /// positive `rate` moves `qty * price * rate` from longs to shorts.
    /// Returns what the position paid (negative when it received), or `None`
    /// when nothing is held.
    pub fn apply_funding(&mut self, symbol: &str, price: f64, rate: f64) -> Option<f64> {
        let p = self.positions.get(symbol)?;
        let paid = p.side.sign() * p.qty * price * rate;
        self.balance -= paid;
        Some(paid)
    }

    /// Records a flat symbol's bar range; a held symbol is ignored.
    pub fn observe_flat(&mut self, symbol: &str, high: f64, low: f64) {
        if self.positions.contains_key(symbol) {
            return;
        }
        let r = self
            .flat_range
            .entry(symbol.to_string())
            .or_insert((high, low));
        r.0 = r.0.max(high);
        r.1 = r.1.min(low);
    }

    /// Records the 1m candle ending at `end` into the intraday bars that
    /// `history` asks for.
    pub fn observe_bar(
        &mut self,
        symbol: &str,
        end: Ms,
        high: f64,
        close: f64,
        history: &IntradayHistory,
    ) {
        if history.highs > 0 {
            // The bar this minute belongs to ends at the next multiple.
            let bar_end = -(-end).div_euclid(history.width) * history.width;
            let h = self.highs.entry(symbol.to_string()).or_default();
            match h.back_mut() {
                Some((t, _)) if *t > bar_end => {}
                Some((t, max)) if *t == bar_end => *max = max.max(high),
                _ => h.push_back((bar_end, high)),
            }
            // One more than read, for the bar still forming.
            while h.len() > history.highs + 1 {
                h.pop_front();
            }
        }
        self.observe_close(symbol, end, close, history.width, history.kept_closes());
    }

    /// Forgets `symbol`'s intraday bars.
    pub fn forget_bars(&mut self, symbol: &str) {
        self.closes.remove(symbol);
        self.highs.remove(symbol);
    }

    /// Whether every bar of `history` completed by `at` is recorded.
    pub fn has_history(&self, symbol: &str, at: Ms, history: &IntradayHistory) -> bool {
        let IntradayHistory { width, highs, .. } = *history;
        self.last_closes(symbol, at, width, history.kept_closes())
            .is_some()
            && (highs == 0 || self.highest_high(symbol, at, width, highs).is_some())
    }

    /// The last `n` closes of `width` bars completed by `at`, oldest first;
    /// `None` when one of them is missing.
    pub fn last_closes(&self, symbol: &str, at: Ms, width: Ms, n: usize) -> Option<Vec<f64>> {
        Some(last_bars(self.closes.get(symbol)?, at, width, n)?.collect())
    }

    /// The highest high of the last `n` bars of `width` completed by `at`;
    /// `None` when one of them is missing.
    pub fn highest_high(&self, symbol: &str, at: Ms, width: Ms, n: usize) -> Option<f64> {
        last_bars(self.highs.get(symbol)?, at, width, n)?.reduce(f64::max)
    }

    /// The highest high among the last `n` bars of `width` completed by `at`
    /// that end after `since`; `None` when no such bar completed or one of
    /// the `n` is missing.
    pub fn highest_high_since(
        &self,
        symbol: &str,
        at: Ms,
        width: Ms,
        n: usize,
        since: Ms,
    ) -> Option<f64> {
        let last = at.div_euclid(width) * width;
        // Bars ending at `last - i * width` for i below this end after it.
        let after = usize::try_from((last - since + width - 1).div_euclid(width)).ok()?;
        self.highest_high(symbol, at, width, n)?;
        self.highest_high(symbol, at, width, n.min(after))
    }

    /// Records the close of the intraday bar of `width` that ends with the 1m
    /// candle ending at `end`, keeping `keep` closes; any other candle, and
    /// one not newer than the last recorded, changes nothing.
    pub fn observe_close(&mut self, symbol: &str, end: Ms, close: f64, width: Ms, keep: usize) {
        if end.rem_euclid(width) != 0 {
            return;
        }
        let c = self.closes.entry(symbol.to_string()).or_default();
        if c.back().is_some_and(|&(t, _)| end <= t) {
            return;
        }
        c.push_back((end, close));
        while c.len() > keep {
            c.pop_front();
        }
    }

    /// Mean of the last `length` closes of `width` bars completed by `at`;
    /// `None` when one of them is missing.
    pub fn average_close(&self, symbol: &str, at: Ms, width: Ms, length: usize) -> Option<f64> {
        let sum: f64 = last_bars(self.closes.get(symbol)?, at, width, length)?.sum();
        Some(sum / length as f64)
    }

    /// Applies a further execution of an order that already opened or added
    /// to the position: the exchange can fill one order in parts, and the
    /// ladder counts orders, not parts. `latest` says whether that order made
    /// the latest fill, which then grows by this part; `last_fill_ms` moves
    /// either way. A closing execution, or one on a flat symbol, is an
    /// ordinary fill.
    pub fn extend_fill(&mut self, symbol: &str, x: &Execution, latest: bool) -> FillEffect {
        let p = match self.positions.get_mut(symbol) {
            Some(p) if x.order_side == x.side.opening() => p,
            _ => return self.apply_fill(symbol, x),
        };
        let mean = |held: f64, at: f64| (at * held + x.price * x.qty) / (held + x.qty);
        p.avg_price = mean(p.qty, p.avg_price);
        p.qty += x.qty;
        p.last_fill_ms = x.ts;
        if latest {
            p.last_fill_price = mean(p.last_fill_qty, p.last_fill_price);
            p.last_fill_qty += x.qty;
            p.best_price = p.last_fill_price;
            p.best_close = 0.0;
        }
        if p.legs == 1 {
            p.first_fill_price = p.last_fill_price;
            p.first_fill_qty = p.last_fill_qty;
        }
        self.balance -= x.fee;
        FillEffect {
            realized: 0.0,
            closed: false,
            opened: false,
        }
    }

    /// Applies a further execution of a closing order already counted as a
    /// partial close: `reductions` counts closing orders, not their
    /// executions.
    pub fn extend_close(&mut self, symbol: &str, x: &Execution) -> FillEffect {
        let counted = self.positions.get(symbol).map(|p| p.reductions);
        let effect = self.apply_fill(symbol, x);
        if let (Some(p), Some(n)) = (self.positions.get_mut(symbol), counted) {
            p.reductions = n;
        }
        effect
    }

    /// Applies a fill. A fill on the side that opens `side` opens or adds; one
    /// on the other side reduces, and a reduce larger than the position closes
    /// it without reversing.
    pub fn apply_fill(&mut self, symbol: &str, x: &Execution) -> FillEffect {
        let Execution {
            side,
            order_side,
            qty,
            price,
            fee,
            ts,
        } = *x;
        self.balance -= fee;
        let mut effect = FillEffect {
            realized: 0.0,
            closed: false,
            opened: false,
        };
        if order_side == side.opening() {
            match self.positions.get_mut(symbol) {
                Some(p) => {
                    let total = p.qty + qty;
                    p.avg_price = (p.avg_price * p.qty + price * qty) / total;
                    p.qty = total;
                    p.legs += 1;
                    p.last_fill_price = price;
                    p.last_fill_qty = qty;
                    p.last_fill_ms = ts;
                    // The trailing run is measured from the new average, so
                    // the best price restarts at the add.
                    p.best_price = price;
                    p.best_close = 0.0;
                    p.reductions = 0;
                    p.reduced_qty = 0.0;
                }
                None => {
                    self.positions.insert(
                        symbol.to_string(),
                        Position {
                            side,
                            qty,
                            avg_price: price,
                            legs: 1,
                            last_fill_price: price,
                            last_fill_qty: qty,
                            first_fill_price: price,
                            first_fill_qty: qty,
                            opened_ms: ts,
                            last_fill_ms: ts,
                            best_price: price,
                            best_close: 0.0,
                            reductions: 0,
                            reduced_qty: 0.0,
                        },
                    );
                    self.flat_range.remove(symbol);
                    self.last_opened_ms = ts;
                    *self
                        .opened_per_day
                        .entry(ts.div_euclid(crate::domain::market::DAY_MS))
                        .or_default() += 1;
                    effect.opened = true;
                }
            }
            return effect;
        }
        let Some(p) = self.positions.get_mut(symbol) else {
            return effect;
        };
        let full = closes_position(p.qty, qty);
        let q = if full { p.qty } else { qty };
        let realized = p.side.sign() * (price - p.avg_price) * q;
        self.balance += realized;
        effect.realized = realized;
        p.qty -= q;
        if full {
            self.positions.remove(symbol);
            self.last_exit_ms.insert(symbol.to_string(), ts);
            if realized < 0.0 {
                self.last_loss_exit_ms.insert(symbol.to_string(), ts);
            }
            self.flat_range.insert(symbol.to_string(), (price, price));
            effect.closed = true;
        } else {
            p.reductions += 1;
            p.reduced_qty += q;
        }
        effect
    }
}

/// The values of the last `n` `width` bars completed by `at` in `bars`, whose
/// ends are rising multiples of `width`; `None` when one of them is missing.
fn last_bars(
    bars: &VecDeque<(Ms, f64)>,
    at: Ms,
    width: Ms,
    n: usize,
) -> Option<impl Iterator<Item = f64>> {
    let last = at.div_euclid(width) * width;
    let end = bars.partition_point(|&(t, _)| t <= last);
    let start = end.checked_sub(n).filter(|_| n > 0)?;
    let complete = bars[end - 1].0 == last && bars[start].0 == last - width * (n as Ms - 1);
    complete.then(|| bars.range(start..end).map(|&(_, v)| v))
}

/// Whether reducing a position of `held` by `qty` closes it: a reduce within
/// rounding of the whole position counts as all of it.
pub fn closes_position(held: f64, qty: f64) -> bool {
    qty >= held * (1.0 - 1e-9)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn x(
        side: Side,
        order_side: OrderSide,
        qty: f64,
        price: f64,
        fee: f64,
        ts: Ms,
    ) -> Execution {
        Execution {
            side,
            order_side,
            qty,
            price,
            fee,
            ts,
        }
    }

    #[test]
    fn short_add_and_close_realizes_against_average() {
        let mut a = Account::new(1000.0);
        a.apply_fill("X", &x(Side::Short, OrderSide::Sell, 1.0, 100.0, 0.0, 0));
        a.apply_fill("X", &x(Side::Short, OrderSide::Sell, 1.0, 110.0, 0.0, 1));
        let p = &a.positions["X"];
        assert_eq!(p.legs, 2);
        assert!((p.avg_price - 105.0).abs() < 1e-12);
        let e = a.apply_fill("X", &x(Side::Short, OrderSide::Buy, 2.0, 100.0, 1.0, 2));
        assert!(e.closed);
        assert!((e.realized - 10.0).abs() < 1e-12);
        assert!((a.balance - 1009.0).abs() < 1e-12);
        assert_eq!(a.last_exit_ms["X"], 2);
    }

    #[test]
    fn positive_funding_moves_from_longs_to_shorts() {
        let mut a = Account::new(1000.0);
        a.apply_fill("L", &x(Side::Long, OrderSide::Buy, 2.0, 100.0, 0.0, 0));
        a.apply_fill("S", &x(Side::Short, OrderSide::Sell, 2.0, 100.0, 0.0, 0));
        assert!((a.apply_funding("L", 110.0, 0.001).unwrap() - 0.22).abs() < 1e-12);
        let got = a.apply_funding("S", 110.0, 0.001).unwrap();
        assert!((got + 0.22).abs() < 1e-12);
        assert_eq!(a.apply_funding("X", 110.0, 0.001), None);
        assert!((a.balance - 1000.0).abs() < 1e-12);
    }

    #[test]
    fn parts_of_one_order_make_one_leg() {
        let mut a = Account::new(100.0);
        let buy = |qty, price, ts| x(Side::Long, OrderSide::Buy, qty, price, 0.1, ts);
        a.apply_fill("X", &buy(1.0, 10.0, 0));
        a.extend_fill("X", &buy(3.0, 12.0, 1), true);
        let p = &a.positions["X"];
        assert_eq!((p.legs, p.qty, p.first_fill_qty), (1, 4.0, 4.0));
        assert_eq!((p.avg_price, p.first_fill_price), (11.5, 11.5));
        a.apply_fill("X", &buy(1.0, 9.0, 2));
        a.extend_fill("X", &buy(1.0, 8.0, 3), true);
        let p = &a.positions["X"];
        assert_eq!((p.legs, p.qty, p.last_fill_qty), (2, 6.0, 2.0));
        assert_eq!((p.last_fill_price, p.first_fill_price), (8.5, 11.5));
        assert_eq!((p.last_fill_ms, p.opened_ms), (3, 0));
        assert_eq!(a.opened_per_day[&0], 1);
        assert!((a.balance - 99.6).abs() < 1e-12);
        // The rest of an earlier order leaves the latest fill's price and quantity.
        a.extend_fill("X", &buy(2.0, 12.0, 4), false);
        let p = &a.positions["X"];
        assert_eq!((p.legs, p.qty), (2, 8.0));
        assert_eq!((p.last_fill_qty, p.last_fill_price), (2.0, 8.5));
    }

    #[test]
    fn oversized_reduce_closes_without_reversing() {
        let mut a = Account::new(0.0);
        a.apply_fill("X", &x(Side::Long, OrderSide::Buy, 1.0, 10.0, 0.0, 0));
        a.apply_fill("X", &x(Side::Long, OrderSide::Sell, 5.0, 12.0, 0.0, 1));
        assert!(a.positions.is_empty());
        assert!((a.balance - 2.0).abs() < 1e-12);
    }

    #[test]
    fn an_add_restarts_the_best_price() {
        let mut a = Account::new(1000.0);
        let fill = |price: f64| Execution {
            side: Side::Short,
            order_side: OrderSide::Sell,
            qty: 1.0,
            price,
            fee: 0.0,
            ts: 0,
        };
        a.apply_fill("A", &fill(100.0));
        a.positions.get_mut("A").unwrap().observe(100.0, 90.0, 95.0);
        a.apply_fill("A", &fill(110.0));
        let p = &a.positions["A"];
        assert_eq!(p.best_price, 110.0);
        assert_eq!(p.avg_price, 105.0);
    }
}
