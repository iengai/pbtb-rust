//! How resting orders fill against one candle of any size. The single
//! matching model shared by the 1h backtest, 1m refinement and paper trading.
//!
//! Inside a candle the adverse path comes first: adds and stops fill, nearest
//! the open first, before any take-profit, and a candle that filled an
//! adverse order takes no profit. A gap through a level fills at the open.
//! Fees and slippage are the caller's: `liquidity` says which rate applies.

use serde::{Deserialize, Serialize};

use crate::domain::account::{Position, closes_position};
use crate::domain::market::{Candle, Side};
use crate::domain::order::{Order, OrderKind, Reason};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Liquidity {
    Maker,
    Taker,
}

/// One fill of `resting[order]`, in the order fills happen.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct BarFill {
    pub order: usize,
    pub qty: f64,
    /// Before slippage.
    pub price: f64,
    pub liquidity: Liquidity,
}

/// Fills of one symbol's `resting` orders in `bar`, given the position held
/// when the candle opened. Opening orders below `min_notional` at their fill
/// price are skipped. Without a position nothing fills: resting orders only
/// ever manage an open position.
///
/// Stateless across candles: each fill consumes (all or part of) its order.
/// A caller that keeps orders resting over several candles passes, for the
/// next candle, only what is still resting with its remaining qty, and the
/// position after this candle's fills.
pub fn match_bar(
    resting: &[Order],
    position: Option<&Position>,
    bar: &Candle,
    min_notional: f64,
) -> Vec<BarFill> {
    let Some(pos) = position else {
        return Vec::new();
    };
    let side = pos.side;
    let mut qty = pos.qty;
    let mut out = Vec::new();

    let mut adverse: Vec<(usize, f64)> = resting
        .iter()
        .enumerate()
        .filter_map(|(i, o)| match (o.kind, o.reason) {
            (OrderKind::Limit { price }, Reason::Add) => Some((i, price)),
            (OrderKind::Stop { trigger }, _) => Some((i, trigger)),
            _ => None,
        })
        .collect();
    adverse.sort_by(|a, b| {
        let da = -side.sign() * (a.1 - bar.open);
        let db = -side.sign() * (b.1 - bar.open);
        da.total_cmp(&db)
    });
    let mut adverse_filled = false;
    for (i, level) in adverse {
        let reached = match side {
            Side::Long => bar.low <= level,
            Side::Short => bar.high >= level,
        };
        if !reached || qty <= 0.0 {
            continue;
        }
        let gapped = match side {
            Side::Long => bar.open < level,
            Side::Short => bar.open > level,
        };
        let at = if gapped { bar.open } else { level };
        let o = &resting[i];
        match o.kind {
            // A stop closes the whole position, legs added earlier in the candle included.
            OrderKind::Stop { .. } => {
                out.push(BarFill {
                    order: i,
                    qty,
                    price: at,
                    liquidity: Liquidity::Taker,
                });
                qty = 0.0;
            }
            _ => {
                if !o.reduce_only && o.qty * at < min_notional {
                    continue;
                }
                out.push(BarFill {
                    order: i,
                    qty: o.qty,
                    price: at,
                    liquidity: Liquidity::Maker,
                });
                qty += o.qty;
            }
        }
        adverse_filled = true;
    }
    if adverse_filled {
        return out;
    }
    for (i, o) in resting.iter().enumerate() {
        let (OrderKind::Limit { price }, Reason::TakeProfit) = (o.kind, o.reason) else {
            continue;
        };
        let reached = match side {
            Side::Long => bar.high >= price,
            Side::Short => bar.low <= price,
        };
        let fill_qty = qty.min(o.qty);
        if reached && fill_qty > 0.0 {
            let gapped = match side {
                Side::Long => bar.open > price,
                Side::Short => bar.open < price,
            };
            out.push(BarFill {
                order: i,
                qty: fill_qty,
                price: if gapped { bar.open } else { price },
                liquidity: Liquidity::Maker,
            });
            qty = if closes_position(qty, fill_qty) {
                0.0
            } else {
                qty - fill_qty
            };
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pos(side: Side, qty: f64, avg: f64) -> Position {
        Position {
            side,
            qty,
            avg_price: avg,
            legs: 1,
            last_fill_price: avg,
            last_fill_qty: qty,
            first_fill_price: avg,
            first_fill_qty: qty,
            opened_ms: 0,
            best_price: avg,
        }
    }

    fn order(side: Side, kind: OrderKind, reason: Reason, qty: f64) -> Order {
        let reduce = reason != Reason::Add;
        Order {
            symbol: "A".into(),
            side,
            order_side: if reduce {
                side.closing()
            } else {
                side.opening()
            },
            qty,
            kind,
            reduce_only: reduce,
            reason,
        }
    }

    fn bar(open: f64, high: f64, low: f64) -> Candle {
        Candle {
            ts: 0,
            open,
            high,
            low,
            close: open,
            turnover: 0.0,
        }
    }

    #[test]
    fn add_then_stop_closes_everything_and_blocks_take_profit() {
        let p = pos(Side::Short, 1.0, 100.0);
        let resting = [
            order(
                Side::Short,
                OrderKind::Limit { price: 95.0 },
                Reason::TakeProfit,
                1.0,
            ),
            order(
                Side::Short,
                OrderKind::Stop { trigger: 112.0 },
                Reason::StopLoss,
                1.0,
            ),
            order(
                Side::Short,
                OrderKind::Limit { price: 110.0 },
                Reason::Add,
                1.0,
            ),
        ];
        let f = match_bar(&resting, Some(&p), &bar(100.0, 115.0, 90.0), 0.0);
        assert_eq!(
            f.iter()
                .map(|x| (x.order, x.qty, x.price))
                .collect::<Vec<_>>(),
            [(2, 1.0, 110.0), (1, 2.0, 112.0)]
        );
        assert_eq!(f[1].liquidity, Liquidity::Taker);
    }

    #[test]
    fn gap_fills_at_open_and_take_profit_without_adverse() {
        let p = pos(Side::Long, 2.0, 100.0);
        let tp = [order(
            Side::Long,
            OrderKind::Limit { price: 105.0 },
            Reason::TakeProfit,
            5.0,
        )];
        let f = match_bar(&tp, Some(&p), &bar(108.0, 109.0, 107.0), 0.0);
        assert_eq!((f[0].qty, f[0].price), (2.0, 108.0));
        let add = [order(
            Side::Long,
            OrderKind::Limit { price: 95.0 },
            Reason::Add,
            1.0,
        )];
        let f = match_bar(&add, Some(&p), &bar(90.0, 91.0, 89.0), 0.0);
        assert_eq!((f[0].qty, f[0].price), (1.0, 90.0));
        assert_eq!(f[0].order, 0);
    }

    #[test]
    fn take_profit_ladder_stops_at_the_position() {
        let p = pos(Side::Long, 1.0, 100.0);
        let tp = |px: f64| {
            order(
                Side::Long,
                OrderKind::Limit { price: px },
                Reason::TakeProfit,
                0.1 + 0.2,
            )
        };
        let resting = [tp(101.0), tp(102.0), tp(103.0), tp(104.0)];
        let f = match_bar(&resting, Some(&p), &bar(100.0, 105.0, 100.0), 0.0);
        let q: Vec<f64> = f.iter().map(|x| x.qty).collect();
        assert_eq!(q.len(), 4);
        assert!((q.iter().sum::<f64>() - 1.0).abs() < 1e-12 && q[3] > 0.09);
        let f = match_bar(
            &resting[..3],
            Some(&pos(Side::Long, 0.6 + 1e-13, 100.0)),
            &bar(100.0, 105.0, 100.0),
            0.0,
        );
        assert_eq!(f.len(), 2);
        let resting5 = [tp(101.0), tp(102.0), tp(103.0), tp(104.0), tp(104.5)];
        assert_eq!(
            match_bar(&resting5, Some(&p), &bar(100.0, 105.0, 100.0), 0.0).len(),
            4
        );
    }

    #[test]
    fn small_adds_and_missing_positions_do_not_fill() {
        let p = pos(Side::Long, 1.0, 100.0);
        let add = [order(
            Side::Long,
            OrderKind::Limit { price: 95.0 },
            Reason::Add,
            0.01,
        )];
        assert!(match_bar(&add, Some(&p), &bar(100.0, 100.0, 90.0), 5.0).is_empty());
        assert!(match_bar(&add, None, &bar(100.0, 100.0, 90.0), 0.0).is_empty());
    }
}
