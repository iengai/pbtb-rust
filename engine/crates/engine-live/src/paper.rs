//! The simulated account a paper bot trades: a [`Broker`] over
//! [`PaperState`], and the trader that drives `decide()` with it.
//!
//! The account changes only through `Account::apply_fill`; decisions only
//! through `decide()`; resting orders are matched by engine-core's bar
//! matcher against live 1m bars. This module supplies the environment:
//! which prices market orders get, fees and slippage, and when to decide.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::domain::account::Execution;
use engine_core::domain::features::FeatureStore;
use engine_core::domain::market::{Candle, HOUR_MS, Instrument, MINUTE_MS, Ms, OrderSide};
use engine_core::domain::order::{Order, OrderKind, Plan, Reason};
use engine_core::domain::strategy::StrategyConfig;
use engine_core::ports::{Broker, Fill, PortError};
use engine_core::usecase::decide::{DecisionInput, decide};
use engine_core::usecase::matching::{Liquidity, match_bar};

use crate::envelope::PaperParams;
use crate::store::PaperState;

/// A [`Broker`] over the paper account. Market orders fill at the price the
/// trader last set for the symbol, as taker with slippage.
pub struct PaperBroker<'a> {
    pub state: &'a mut PaperState,
    pub params: &'a PaperParams,
    pub prices: &'a BTreeMap<String, f64>,
}

impl PaperBroker<'_> {
    fn execute(&mut self, o: &Order, qty: f64, price: f64, fee_rate: f64, ts: Ms) -> Fill {
        let fee = qty * price * fee_rate;
        self.state.account.apply_fill(
            &o.symbol,
            &Execution {
                side: o.side,
                order_side: o.order_side,
                qty,
                price,
                fee,
                ts,
            },
        );
        Fill {
            ts,
            symbol: o.symbol.clone(),
            side: o.side,
            order_side: o.order_side,
            qty,
            price,
            fee,
            reason: o.reason,
        }
    }

    fn slipped(&self, order_side: OrderSide, price: f64) -> f64 {
        match order_side {
            OrderSide::Buy => price * (1.0 + self.params.slippage),
            OrderSide::Sell => price * (1.0 - self.params.slippage),
        }
    }

    /// An opening order below the minimum notional is not placed.
    fn opening_too_small(&self, o: &Order, price: f64) -> bool {
        !o.reduce_only && o.qty * price < self.params.min_notional
    }

    /// A reduce never exceeds the position it reduces.
    fn order_qty(&self, o: &Order) -> f64 {
        if o.reduce_only {
            self.state
                .account
                .positions
                .get(&o.symbol)
                .map_or(0.0, |p| p.qty.min(o.qty))
        } else {
            o.qty
        }
    }
}

impl Broker for PaperBroker<'_> {
    fn account(&mut self) -> Result<engine_core::domain::account::Account, PortError> {
        Ok(self.state.account.clone())
    }

    fn submit(&mut self, plan: &Plan, now: Ms) -> Result<Vec<Fill>, PortError> {
        let mut fills = Vec::new();
        for o in &plan.market {
            let Some(&px) = self.prices.get(&o.symbol) else {
                continue;
            };
            if self.opening_too_small(o, px) {
                continue;
            }
            let qty = self.order_qty(o);
            if qty <= 0.0 {
                continue;
            }
            let price = self.slipped(o.order_side, px);
            fills.push(self.execute(o, qty, price, self.params.taker_fee, now));
        }
        // The matcher skips an opening order too small at its fill price.
        self.state.resting = plan
            .resting
            .iter()
            .filter(|o| !matches!(o.kind, OrderKind::Market))
            .cloned()
            .collect();
        self.state.resting_since_ms = now;
        Ok(fills)
    }
}

/// Drives the strategy on the paper account.
pub struct PaperTrader {
    pub cfg: StrategyConfig,
    pub params: PaperParams,
    pub features: FeatureStore,
    pub instruments: Vec<Instrument>,
    /// Latest price per symbol: the last close fed, or a fresher ticker.
    pub prices: BTreeMap<String, f64>,
    /// Open time of the last 1h bar fed per symbol.
    pub last_bar: BTreeMap<String, Ms>,
}

impl PaperTrader {
    pub fn new(cfg: StrategyConfig, params: PaperParams) -> Self {
        let features = FeatureStore::new(&cfg.features);
        Self {
            cfg,
            params,
            features,
            instruments: Vec::new(),
            prices: BTreeMap::new(),
            last_bar: BTreeMap::new(),
        }
    }

    /// Feeds one completed 1h bar. Bars of one symbol must arrive in order.
    pub fn on_hour_bar(&mut self, symbol: &str, bar: &Candle) {
        self.features.on_bar(symbol, bar);
        self.prices.insert(symbol.to_string(), bar.close);
        self.last_bar.insert(symbol.to_string(), bar.ts);
    }

    /// Symbols with resting orders: the ones whose 1m bars must be watched.
    pub fn watched(state: &PaperState) -> BTreeSet<String> {
        state.resting.iter().map(|o| o.symbol.clone()).collect()
    }

    /// The hourly step at `t` (a whole hour): close held symbols with no bar
    /// for `stale_close_hours`, decide, execute market orders at `prices`,
    /// re-decide on the new account for the resting set, as the backtester
    /// does at each hour. The resting set meets 1m bars from `placed` on
    /// (never before `t`): a plan made late cannot fill on earlier prices.
    pub fn on_hour(
        &mut self,
        state: &mut PaperState,
        t: Ms,
        tickers: &BTreeMap<String, f64>,
        placed: Ms,
    ) -> Vec<Fill> {
        for (s, px) in tickers {
            self.prices.insert(s.clone(), *px);
        }
        let mut fills = self.close_stale(state, t);
        // A symbol without the bar that closed at `t` cannot be entered this
        // hour; held ones stay so they keep their exits.
        let live: BTreeMap<String, f64> = self
            .prices
            .iter()
            .filter(|(s, _)| {
                self.last_bar.get(s.as_str()) == Some(&(t - HOUR_MS))
                    || state.account.positions.contains_key(s.as_str())
            })
            .map(|(s, &px)| (s.clone(), px))
            .collect();
        let plan = self.plan(state, t, &live);
        let mut broker = PaperBroker {
            state,
            params: &self.params,
            prices: &live,
        };
        fills.extend(broker.submit(&plan, t).unwrap_or_default());
        if !plan.market.is_empty() {
            fills.extend(self.replan(state, t, &live));
        }
        state.resting_since_ms = state.resting_since_ms.max(placed);
        state.decided_through_ms = t - HOUR_MS;
        fills
    }

    /// Re-decide after fills: forced closes execute now, new entries wait
    /// for the next hour, and the resting set is replaced.
    pub fn replan(
        &mut self,
        state: &mut PaperState,
        now: Ms,
        prices: &BTreeMap<String, f64>,
    ) -> Vec<Fill> {
        let mut plan = self.plan(state, now, prices);
        plan.market.retain(|o| o.reduce_only);
        let mut broker = PaperBroker {
            state,
            params: &self.params,
            prices,
        };
        broker.submit(&plan, now).unwrap_or_default()
    }

    fn plan(&self, state: &PaperState, now: Ms, prices: &BTreeMap<String, f64>) -> Plan {
        decide(
            &self.cfg,
            &DecisionInput {
                now,
                instruments: &self.instruments,
                prices,
                features: &self.features,
                account: &state.account,
            },
        )
    }

    fn close_stale(&mut self, state: &mut PaperState, t: Ms) -> Vec<Fill> {
        let limit = (self.params.stale_close_hours * HOUR_MS as f64) as Ms;
        let stale: Vec<Order> = state
            .account
            .positions
            .iter()
            .filter(|(s, _)| {
                self.last_bar
                    .get(s.as_str())
                    .is_none_or(|&ts| t - (ts + HOUR_MS) >= limit)
            })
            .map(|(s, p)| Order {
                symbol: s.clone(),
                side: p.side,
                order_side: p.side.closing(),
                qty: p.qty,
                kind: OrderKind::Market,
                reduce_only: true,
                reason: Reason::RiskClose,
            })
            .collect();
        if stale.is_empty() {
            return Vec::new();
        }
        // A symbol gone from the exchange has no price left: it closes at
        // its entry, as in the backtest.
        let prices: BTreeMap<String, f64> = stale
            .iter()
            .map(|o| {
                let px = self
                    .prices
                    .get(&o.symbol)
                    .copied()
                    .unwrap_or_else(|| state.account.positions[&o.symbol].avg_price);
                (o.symbol.clone(), px)
            })
            .collect();
        let resting = std::mem::take(&mut state.resting);
        let mut broker = PaperBroker {
            state,
            params: &self.params,
            prices: &prices,
        };
        // At the last price, unslipped, as the backtester closes them.
        let fills: Vec<Fill> = stale
            .iter()
            .map(|o| broker.execute(o, o.qty, prices[&o.symbol], broker.params.taker_fee, t))
            .collect();
        let closed: BTreeSet<&str> = fills.iter().map(|f| f.symbol.as_str()).collect();
        state.resting = resting
            .into_iter()
            .filter(|o| !closed.contains(o.symbol.as_str()))
            .collect();
        fills
    }

    /// 1m bars per watched symbol, each oldest first, matched minute by
    /// minute across symbols as the backtester matches an hour: every
    /// symbol's bar of one minute meets the resting set as it stood when
    /// that minute opened (orders placed before it), all hits are applied,
    /// then one re-plan at the minute's close gives the next minute the new
    /// take-profits and ladder legs.
    pub fn on_minute_bars(
        &mut self,
        state: &mut PaperState,
        bars: &BTreeMap<String, Vec<Candle>>,
    ) -> Vec<Fill> {
        let minutes: BTreeSet<Ms> = bars.values().flatten().map(|b| b.ts).collect();
        let mut fills = Vec::new();
        for minute in minutes {
            if minute < state.resting_since_ms {
                continue;
            }
            let resting = state.resting.clone();
            let ts = minute + MINUTE_MS;
            let mut filled = false;
            for (symbol, symbol_bars) in bars {
                let Some(bar) = symbol_bars.iter().find(|b| b.ts == minute) else {
                    continue;
                };
                if let Some(p) = state.account.positions.get_mut(symbol) {
                    p.observe(bar.high, bar.low);
                }
                let mine: Vec<Order> = resting
                    .iter()
                    .filter(|o| &o.symbol == symbol)
                    .cloned()
                    .collect();
                if mine.is_empty() {
                    continue;
                }
                let hits = match_bar(
                    &mine,
                    state.account.positions.get(symbol),
                    bar,
                    self.params.min_notional,
                );
                if hits.is_empty() {
                    continue;
                }
                filled = true;
                let mut broker = PaperBroker {
                    state: &mut *state,
                    params: &self.params,
                    prices: &self.prices,
                };
                for hit in &hits {
                    let o = &mine[hit.order];
                    let (price, fee_rate) = match hit.liquidity {
                        Liquidity::Maker => (hit.price, broker.params.maker_fee),
                        Liquidity::Taker => (
                            broker.slipped(o.order_side, hit.price),
                            broker.params.taker_fee,
                        ),
                    };
                    fills.push(broker.execute(o, hit.qty, price, fee_rate, ts));
                }
                self.prices.insert(symbol.clone(), bar.close);
            }
            if filled {
                let prices = self.prices.clone();
                fills.extend(self.replan(state, ts, &prices));
            }
        }
        fills
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::domain::market::Side;

    fn order(
        symbol: &str,
        order_side: OrderSide,
        qty: f64,
        kind: OrderKind,
        reduce_only: bool,
    ) -> Order {
        Order {
            symbol: symbol.into(),
            side: Side::Short,
            order_side,
            qty,
            kind,
            reduce_only,
            reason: if reduce_only {
                Reason::TakeProfit
            } else {
                Reason::Entry
            },
        }
    }

    fn params() -> PaperParams {
        PaperParams {
            slippage: 0.001,
            min_notional: 5.0,
            ..PaperParams::default()
        }
    }

    #[test]
    fn market_orders_fill_at_the_price_as_taker_with_slippage() {
        let mut state = PaperState::new(1000.0, 0);
        let prices = BTreeMap::from([("A".to_string(), 100.0)]);
        let p = params();
        let mut broker = PaperBroker {
            state: &mut state,
            params: &p,
            prices: &prices,
        };
        let plan = Plan {
            market: vec![
                order("A", OrderSide::Sell, 1.0, OrderKind::Market, false),
                // Below the minimum notional: not placed.
                order("A", OrderSide::Sell, 0.01, OrderKind::Market, false),
                // No price: not placed.
                order("B", OrderSide::Sell, 1.0, OrderKind::Market, false),
            ],
            resting: vec![
                order(
                    "A",
                    OrderSide::Buy,
                    1.0,
                    OrderKind::Limit { price: 96.0 },
                    true,
                ),
                order(
                    "A",
                    OrderSide::Sell,
                    0.01,
                    OrderKind::Limit { price: 110.0 },
                    false,
                ),
            ],
        };
        let fills = broker.submit(&plan, 7).unwrap();
        assert_eq!(fills.len(), 1);
        let f = &fills[0];
        assert!(
            (f.price - 99.9).abs() < 1e-9,
            "sell slips down: {}",
            f.price
        );
        assert!((f.fee - 99.9 * p.taker_fee).abs() < 1e-12);
        assert_eq!(f.ts, 7);
        let pos = &state.account.positions["A"];
        assert_eq!(pos.side, Side::Short);
        assert!((state.account.balance - (1000.0 - f.fee)).abs() < 1e-9);
        // The matcher, not the broker, judges a resting leg's size.
        assert_eq!(state.resting.len(), 2);
        assert_eq!(state.resting_since_ms, 7);
    }

    #[test]
    fn a_reduce_with_no_position_is_not_executed() {
        let mut state = PaperState::new(1000.0, 0);
        let prices = BTreeMap::from([("A".to_string(), 100.0)]);
        let p = params();
        let mut broker = PaperBroker {
            state: &mut state,
            params: &p,
            prices: &prices,
        };
        let plan = Plan {
            market: vec![order("A", OrderSide::Buy, 1.0, OrderKind::Market, true)],
            resting: vec![],
        };
        assert!(broker.submit(&plan, 1).unwrap().is_empty());
        assert_eq!(state.account.balance, 1000.0);
    }

    #[test]
    fn a_held_symbol_without_bars_is_closed_and_its_orders_dropped() {
        let cfg: StrategyConfig =
            serde_json::from_str(include_str!("../../../configs/passive_income.json")).unwrap();
        let mut trader = PaperTrader::new(cfg, params());
        let mut state = PaperState::new(1000.0, 0);
        trader.prices.insert("A".into(), 100.0);
        {
            let mut broker = PaperBroker {
                state: &mut state,
                params: &trader.params,
                prices: &trader.prices,
            };
            broker
                .submit(
                    &Plan {
                        market: vec![order("A", OrderSide::Sell, 1.0, OrderKind::Market, false)],
                        resting: vec![order(
                            "A",
                            OrderSide::Buy,
                            1.0,
                            OrderKind::Limit { price: 96.0 },
                            true,
                        )],
                    },
                    0,
                )
                .unwrap();
        }
        // Last 1h bar opened 25 h before `t`: past the 24 h default.
        let t = 30 * HOUR_MS;
        trader.last_bar.insert("A".into(), t - 25 * HOUR_MS);
        let fills = trader.close_stale(&mut state, t);
        assert_eq!(fills.len(), 1);
        assert_eq!(fills[0].reason, Reason::RiskClose);
        assert!(state.account.positions.is_empty());
        assert!(state.resting.is_empty());
    }

    fn short_with_take_profit() -> PaperState {
        let mut state = PaperState::new(1000.0, 0);
        let prices = BTreeMap::from([("A".to_string(), 100.0)]);
        let p = PaperParams::default();
        let mut broker = PaperBroker {
            state: &mut state,
            params: &p,
            prices: &prices,
        };
        broker
            .submit(
                &Plan {
                    market: vec![order("A", OrderSide::Sell, 1.0, OrderKind::Market, false)],
                    resting: vec![order(
                        "A",
                        OrderSide::Buy,
                        1.0,
                        OrderKind::Limit { price: 96.0 },
                        true,
                    )],
                },
                0,
            )
            .unwrap();
        state
    }

    fn bar(ts: Ms, high: f64, low: f64) -> Candle {
        Candle {
            ts,
            open: 100.0,
            high,
            low,
            close: (high + low) / 2.0,
            turnover: 1.0,
        }
    }

    #[test]
    fn a_take_profit_fills_as_maker_on_the_first_bar_through_it_then_replans() {
        let cfg: StrategyConfig =
            serde_json::from_str(include_str!("../../../configs/passive_income.json")).unwrap();
        let mut trader = PaperTrader::new(cfg, PaperParams::default());
        trader.prices.insert("A".into(), 100.0);
        let mut state = short_with_take_profit();
        let bars = BTreeMap::from([(
            "A".to_string(),
            vec![
                bar(0, 101.0, 97.0),
                bar(MINUTE_MS, 100.0, 95.0),
                bar(2 * MINUTE_MS, 99.0, 90.0),
            ],
        )]);
        let fills = trader.on_minute_bars(&mut state, &bars);
        assert_eq!(fills.len(), 1, "{fills:?}");
        let f = &fills[0];
        assert_eq!(f.reason, Reason::TakeProfit);
        assert_eq!(f.price, 96.0);
        assert!((f.fee - 96.0 * PaperParams::default().maker_fee).abs() < 1e-12);
        assert_eq!(f.ts, 2 * MINUTE_MS, "stamped at the bar's close");
        assert!(state.account.positions.is_empty());
        // The re-plan at that close left nothing for the flat symbol.
        assert!(state.resting.iter().all(|o| o.symbol != "A"));
        assert_eq!(state.resting_since_ms, 2 * MINUTE_MS);
    }

    #[test]
    fn a_late_plan_never_fills_on_bars_from_before_it_was_made() {
        let cfg: StrategyConfig =
            serde_json::from_str(include_str!("../../../configs/passive_income.json")).unwrap();
        let mut trader = PaperTrader::new(cfg, PaperParams::default());
        trader.prices.insert("A".into(), 100.0);
        let mut state = short_with_take_profit();
        let t = 10 * HOUR_MS;
        trader.last_bar.insert("A".into(), t - HOUR_MS);
        let placed = t + 40 * MINUTE_MS;
        trader.on_hour(&mut state, t, &BTreeMap::new(), placed);
        assert!(
            state.resting.iter().any(|o| o.reason == Reason::TakeProfit),
            "{:?}",
            state.resting
        );
        let through = |ts: Ms| Candle {
            ts,
            open: 100.0,
            high: 100.0,
            low: 90.0,
            close: 95.0,
            turnover: 1.0,
        };
        let early = BTreeMap::from([("A".to_string(), vec![through(t + 5 * MINUTE_MS)])]);
        assert!(trader.on_minute_bars(&mut state, &early).is_empty());
        let later = BTreeMap::from([("A".to_string(), vec![through(placed)])]);
        let fills = trader.on_minute_bars(&mut state, &later);
        assert_eq!(fills.len(), 1, "{fills:?}");
        assert_eq!(fills[0].reason, Reason::TakeProfit);
    }

    #[test]
    fn a_fill_on_one_symbol_does_not_hide_that_minute_from_another() {
        let cfg: StrategyConfig =
            serde_json::from_str(include_str!("../../../configs/passive_income.json")).unwrap();
        let mut trader = PaperTrader::new(cfg, PaperParams::default());
        let mut state = PaperState::new(1000.0, 0);
        let prices = BTreeMap::from([("A".to_string(), 100.0), ("B".to_string(), 100.0)]);
        trader.prices = prices.clone();
        let p = PaperParams::default();
        let mut broker = PaperBroker {
            state: &mut state,
            params: &p,
            prices: &prices,
        };
        let tp = |s: &str| {
            order(
                s,
                OrderSide::Buy,
                1.0,
                OrderKind::Limit { price: 96.0 },
                true,
            )
        };
        broker
            .submit(
                &Plan {
                    market: vec![
                        order("A", OrderSide::Sell, 1.0, OrderKind::Market, false),
                        order("B", OrderSide::Sell, 1.0, OrderKind::Market, false),
                    ],
                    resting: vec![tp("A"), tp("B")],
                },
                0,
            )
            .unwrap();
        let bars = BTreeMap::from([
            ("A".to_string(), vec![bar(0, 100.0, 95.0)]),
            ("B".to_string(), vec![bar(0, 100.0, 95.0)]),
        ]);
        let fills = trader.on_minute_bars(&mut state, &bars);
        let mut symbols: Vec<&str> = fills.iter().map(|f| f.symbol.as_str()).collect();
        symbols.sort();
        assert_eq!(symbols, ["A", "B"], "{fills:?}");
        assert!(state.account.positions.is_empty());
    }

    #[test]
    fn minute_bars_before_the_orders_were_placed_are_not_matched() {
        let cfg: StrategyConfig =
            serde_json::from_str(include_str!("../../../configs/passive_income.json")).unwrap();
        let mut trader = PaperTrader::new(cfg, params());
        let mut state = PaperState::new(1000.0, 0);
        state.resting = vec![order(
            "A",
            OrderSide::Buy,
            1.0,
            OrderKind::Limit { price: 96.0 },
            true,
        )];
        state.resting_since_ms = 10 * MINUTE_MS;
        let bar = |ts: Ms| Candle {
            ts,
            open: 100.0,
            high: 101.0,
            low: 90.0,
            close: 95.0,
            turnover: 1.0,
        };
        // No position, so nothing can fill whatever the matcher says; the
        // early bar must not even reach it.
        let bars = BTreeMap::from([("A".to_string(), vec![bar(9 * MINUTE_MS)])]);
        let fills = trader.on_minute_bars(&mut state, &bars);
        assert!(fills.is_empty());
        assert_eq!(state.resting.len(), 1);
    }
}
