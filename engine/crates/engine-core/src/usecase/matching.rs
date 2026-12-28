//! How resting orders fill against one candle of any size. The single
//! matching model shared by the 1h backtest, 1m refinement and paper trading.
//!
//! Inside a candle the adverse path comes first: adds and stops fill, nearest
//! the open first, before any take-profit, and a candle that filled an
//! adverse order takes no profit. A resting limit fills at its own price as
//! maker, also when the candle opens past it: perpetuals trade between
//! candles, so the price moved through the level while it rested. An add,
//! stop or take-profit already past the price it was placed at fills at that
//! price as taker. Otherwise a stop fills as taker at its trigger, or at the
//! open when the candle opens past it. A candle that fills a scale-out part
//! can fill later ones: they rest already with `rest_all`, otherwise each is
//! planned at once, placed at the fill's price before it, and matched against
//! the same candle ([`further_parts`]).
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
/// when the candle opened. `placed_at` is the price the orders were placed
/// at when `bar` is the first candle they meet, else `None` (they rested
/// through earlier candles). Opening orders below `min_notional` at their
/// fill price are skipped. Without a position nothing fills: resting orders
/// only ever manage an open position.
///
/// Stateless across candles: each fill consumes (all or part of) its order.
/// A caller that keeps orders resting over several candles passes, for the
/// next candle, only what is still resting with its remaining qty, and the
/// position after this candle's fills.
pub fn match_bar(
    resting: &[Order],
    position: Option<&Position>,
    bar: &Candle,
    placed_at: Option<f64>,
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
    // Past `level` from `price` in the direction that fills a `side` add or stop.
    let beyond = |price: f64, level: f64| match side {
        Side::Long => price < level,
        Side::Short => price > level,
    };
    let mut adverse_filled = false;
    for (i, level) in adverse {
        if qty <= 0.0 {
            continue;
        }
        let o = &resting[i];
        let (at, liquidity) = match placed_at.filter(|&p| beyond(p, level)) {
            Some(p) => (p, Liquidity::Taker),
            None => {
                let reached = match side {
                    Side::Long => bar.low <= level,
                    Side::Short => bar.high >= level,
                };
                if !reached {
                    continue;
                }
                match o.kind {
                    OrderKind::Stop { .. } if beyond(bar.open, level) => {
                        (bar.open, Liquidity::Taker)
                    }
                    OrderKind::Stop { .. } => (level, Liquidity::Taker),
                    _ => (level, Liquidity::Maker),
                }
            }
        };
        match o.kind {
            // A stop closes the whole position, legs added earlier in the candle included.
            OrderKind::Stop { .. } => {
                out.push(BarFill {
                    order: i,
                    qty,
                    price: at,
                    liquidity,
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
                    liquidity,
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
        // A take-profit fills on the favourable side: past it from below for a long.
        let marketable = placed_at.filter(|&p| match side {
            Side::Long => p > price,
            Side::Short => p < price,
        });
        let reached = match side {
            Side::Long => bar.high >= price,
            Side::Short => bar.low <= price,
        };
        let fill_qty = qty.min(o.qty);
        if (marketable.is_some() || reached) && fill_qty > 0.0 {
            out.push(BarFill {
                order: i,
                qty: fill_qty,
                price: marketable.unwrap_or(price),
                liquidity: if marketable.is_some() {
                    Liquidity::Taker
                } else {
                    Liquidity::Maker
                },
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

/// The take-profit level of `fills` furthest in the position's favour: where
/// a scale-out's next part is placed when it is planned inside the candle.
pub fn last_take_profit(orders: &[Order], fills: &[BarFill], side: Side) -> Option<f64> {
    fills
        .iter()
        .filter(|f| orders[f.order].reason == Reason::TakeProfit)
        .map(|f| f.price)
        .reduce(|a, b| match side {
            Side::Long => a.max(b),
            Side::Short => a.min(b),
        })
}

/// The fill in `bar` of `next`, a take-profit planned when the previous one
/// filled at `filled` and placed at that price: without `rest_all` a scale-out's next part
/// rests a moment after a part fills, as on the exchange, so a candle that
/// reaches several parts takes them all. When `filled` is strictly beyond
/// its level it fills at `filled` as taker (an order past its placement
/// price); otherwise at its own level as maker when the candle's favourable
/// extreme reaches it. `held` caps the quantity. Adds and stops planned at
/// the same moment rest from the next candle: the candle's adverse leg came
/// before its favourable one.
pub fn part_in_bar(
    next: &Order,
    side: Side,
    bar: &Candle,
    filled: f64,
    held: f64,
) -> Option<BarFill> {
    let (OrderKind::Limit { price }, Reason::TakeProfit) = (next.kind, next.reason) else {
        return None;
    };
    let qty = held.min(next.qty);
    if qty <= 0.0 {
        return None;
    }
    let (past, reached) = match side {
        Side::Long => (filled > price, bar.high >= price),
        Side::Short => (filled < price, bar.low <= price),
    };
    if past {
        return Some(BarFill {
            order: 0,
            qty,
            price: filled,
            liquidity: Liquidity::Taker,
        });
    }
    reached.then_some(BarFill {
        order: 0,
        qty,
        price,
        liquidity: Liquidity::Maker,
    })
}

/// The scale-out parts that follow the take-profit `fills` of `orders` in
/// `bar`, booked one by one: `next` re-plans on the account after the last
/// booking with the symbol priced at the last fill's price (before slippage)
/// and returns the plan's nearest take-profit and the quantity held; `book` books a
/// fill. Stops at the first
/// part the bar does not reach ([`part_in_bar`]) or when nothing is held.
/// The caller books `fills` first; `next` keeps only the take-profit, so the
/// re-add and stop planned with it rest from the next candle.
pub fn further_parts<S>(
    state: &mut S,
    orders: &[Order],
    fills: &[BarFill],
    side: Side,
    bar: &Candle,
    mut next: impl FnMut(&S, f64) -> Option<(Order, f64)>,
    mut book: impl FnMut(&mut S, &Order, &BarFill),
) {
    let Some(mut filled) = last_take_profit(orders, fills, side) else {
        return;
    };
    while let Some((o, held)) = next(state, filled) {
        let Some(f) = part_in_bar(&o, side, bar, filled, held) else {
            return;
        };
        book(state, &o, &f);
        filled = f.price;
    }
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
            last_fill_ms: 0,
            best_price: avg,
            best_close: 0.0,
            reductions: 0,
            reduced_qty: 0.0,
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
        let f = match_bar(&resting, Some(&p), &bar(100.0, 115.0, 90.0), None, 0.0);
        assert_eq!(
            f.iter()
                .map(|x| (x.order, x.qty, x.price))
                .collect::<Vec<_>>(),
            [(2, 1.0, 110.0), (1, 2.0, 112.0)]
        );
        assert_eq!(f[1].liquidity, Liquidity::Taker);
    }

    #[test]
    fn a_gap_fills_a_resting_limit_at_its_price_and_a_stop_at_the_open() {
        let p = pos(Side::Long, 2.0, 100.0);
        let tp = [order(
            Side::Long,
            OrderKind::Limit { price: 105.0 },
            Reason::TakeProfit,
            5.0,
        )];
        let f = match_bar(&tp, Some(&p), &bar(108.0, 109.0, 107.0), None, 0.0);
        assert_eq!((f[0].qty, f[0].price), (2.0, 105.0));
        assert_eq!(f[0].liquidity, Liquidity::Maker);
        let add = [order(
            Side::Long,
            OrderKind::Limit { price: 95.0 },
            Reason::Add,
            1.0,
        )];
        let f = match_bar(&add, Some(&p), &bar(90.0, 91.0, 89.0), None, 0.0);
        assert_eq!((f[0].qty, f[0].price, f[0].order), (1.0, 95.0, 0));
        assert_eq!(f[0].liquidity, Liquidity::Maker);
        let stop = [order(
            Side::Long,
            OrderKind::Stop { trigger: 95.0 },
            Reason::StopLoss,
            2.0,
        )];
        let f = match_bar(&stop, Some(&p), &bar(90.0, 91.0, 89.0), None, 0.0);
        assert_eq!((f[0].qty, f[0].price), (2.0, 90.0));
        assert_eq!(f[0].liquidity, Liquidity::Taker);
    }

    #[test]
    fn an_order_marketable_when_placed_fills_at_that_price_as_taker() {
        let p = pos(Side::Short, 1.0, 100.0);
        let tp = [order(
            Side::Short,
            OrderKind::Limit { price: 97.0 },
            Reason::TakeProfit,
            1.0,
        )];
        // Placed at 96 with the price already below the target; the next
        // candle never comes back to 97.
        let f = match_bar(&tp, Some(&p), &bar(96.5, 96.8, 96.0), Some(96.0), 0.0);
        assert_eq!((f[0].qty, f[0].price), (1.0, 96.0));
        assert_eq!(f[0].liquidity, Liquidity::Taker);
        // Not marketable when placed: rests and fills at its price.
        let f = match_bar(&tp, Some(&p), &bar(98.0, 98.0, 96.0), Some(98.0), 0.0);
        assert_eq!((f[0].price, f[0].liquidity), (97.0, Liquidity::Maker));
        let add = [order(
            Side::Short,
            OrderKind::Limit { price: 103.0 },
            Reason::Add,
            1.0,
        )];
        let f = match_bar(&add, Some(&p), &bar(104.0, 104.0, 104.0), Some(104.0), 0.0);
        assert_eq!((f[0].price, f[0].liquidity), (104.0, Liquidity::Taker));
        let stop = [order(
            Side::Short,
            OrderKind::Stop { trigger: 105.0 },
            Reason::StopLoss,
            1.0,
        )];
        let f = match_bar(&stop, Some(&p), &bar(104.0, 104.0, 104.0), Some(106.0), 0.0);
        assert_eq!((f[0].qty, f[0].price), (1.0, 106.0));
        assert_eq!(f[0].liquidity, Liquidity::Taker);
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
        let f = match_bar(&resting, Some(&p), &bar(100.0, 105.0, 100.0), None, 0.0);
        let q: Vec<f64> = f.iter().map(|x| x.qty).collect();
        assert_eq!(q.len(), 4);
        assert!((q.iter().sum::<f64>() - 1.0).abs() < 1e-12 && q[3] > 0.09);
        let f = match_bar(
            &resting[..3],
            Some(&pos(Side::Long, 0.6 + 1e-13, 100.0)),
            &bar(100.0, 105.0, 100.0),
            None,
            0.0,
        );
        assert_eq!(f.len(), 2);
        let resting5 = [tp(101.0), tp(102.0), tp(103.0), tp(104.0), tp(104.5)];
        assert_eq!(
            match_bar(&resting5, Some(&p), &bar(100.0, 105.0, 100.0), None, 0.0).len(),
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
        assert!(match_bar(&add, Some(&p), &bar(100.0, 100.0, 90.0), None, 5.0).is_empty());
        assert!(match_bar(&add, None, &bar(100.0, 100.0, 90.0), None, 0.0).is_empty());
    }

    #[test]
    fn a_part_planned_in_the_bar_fills_beyond_the_last_when_reached() {
        let tp = |px: f64| {
            order(
                Side::Short,
                OrderKind::Limit { price: px },
                Reason::TakeProfit,
                1.0,
            )
        };
        let b = bar(100.0, 100.0, 93.0);
        let f = part_in_bar(&tp(94.0), Side::Short, &b, 97.0, 0.5).unwrap();
        assert_eq!((f.price, f.qty, f.liquidity), (94.0, 0.5, Liquidity::Maker));
        assert!(part_in_bar(&tp(92.0), Side::Short, &b, 97.0, 1.0).is_none());
        // Placed at 96.5, already under its level of 98: taker at 96.5.
        let f = part_in_bar(&tp(98.0), Side::Short, &b, 96.5, 1.0).unwrap();
        assert_eq!((f.price, f.liquidity), (96.5, Liquidity::Taker));
        let add = order(
            Side::Short,
            OrderKind::Limit { price: 94.0 },
            Reason::Add,
            1.0,
        );
        assert!(part_in_bar(&add, Side::Short, &b, 97.0, 1.0).is_none());
        let long = order(
            Side::Long,
            OrderKind::Limit { price: 106.0 },
            Reason::TakeProfit,
            1.0,
        );
        assert!(part_in_bar(&long, Side::Long, &bar(100.0, 106.0, 99.0), 103.0, 1.0).is_some());
    }

    #[test]
    fn the_last_take_profit_is_the_one_furthest_in_favour() {
        let tp = |px: f64| {
            order(
                Side::Short,
                OrderKind::Limit { price: px },
                Reason::TakeProfit,
                1.0,
            )
        };
        let orders = [tp(97.0), tp(94.0)];
        let fill = |order: usize, price: f64| BarFill {
            order,
            qty: 1.0,
            price,
            liquidity: Liquidity::Maker,
        };
        assert_eq!(
            last_take_profit(&orders, &[fill(0, 97.0), fill(1, 94.0)], Side::Short),
            Some(94.0)
        );
        assert_eq!(last_take_profit(&orders, &[], Side::Short), None);
    }
}
