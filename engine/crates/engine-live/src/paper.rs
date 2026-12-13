//! The simulated account a paper bot trades: a [`Broker`] over
//! [`PaperState`], and the trader that drives `decide()` with it.
//!
//! The account changes only through `Account::apply_fill`; decisions only
//! through `decide()`; resting orders are matched by engine-core's bar
//! matcher against live 1m bars. What this module adds is the environment:
//! which prices market orders get, fees and slippage, and when to decide.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::account::Execution;
use engine_core::decide::{DecisionInput, Order, OrderKind, Plan, decide};
use engine_core::features::FeatureStore;
use engine_core::market::{Candle, HOUR_MS, Instrument, MINUTE_MS, Ms, OrderSide};
use engine_core::ports::{Broker, Fill, PortError};
use engine_core::strategy::StrategyConfig;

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
    fn placeable(&self, o: &Order, price: f64) -> bool {
        o.reduce_only || o.qty * price >= self.params.min_notional
    }
}

impl Broker for PaperBroker<'_> {
    fn account(&mut self) -> Result<engine_core::account::Account, PortError> {
        Ok(self.state.account.clone())
    }

    fn submit(&mut self, plan: &Plan, now: Ms) -> Result<Vec<Fill>, PortError> {
        let mut fills = Vec::new();
        for o in &plan.market {
            let Some(&px) = self.prices.get(&o.symbol) else {
                continue;
            };
            if !self.placeable(o, px) {
                continue;
            }
            if o.reduce_only && !self.state.account.positions.contains_key(&o.symbol) {
                continue;
            }
            let price = self.slipped(o.order_side, px);
            fills.push(self.execute(o, o.qty, price, self.params.taker_fee, now));
        }
        self.state.resting = plan
            .resting
            .iter()
            .filter(|o| {
                let px = match o.kind {
                    OrderKind::Limit { price } => price,
                    OrderKind::Stop { trigger } => trigger,
                    OrderKind::Market => return false,
                };
                self.placeable(o, px)
            })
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
    /// does at each hour.
    pub fn on_hour(
        &mut self,
        state: &mut PaperState,
        t: Ms,
        tickers: &BTreeMap<String, f64>,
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
                reason: engine_core::decide::Reason::RiskClose,
            })
            .collect();
        if stale.is_empty() {
            return Vec::new();
        }
        let resting = std::mem::take(&mut state.resting);
        let mut broker = PaperBroker {
            state,
            params: &self.params,
            prices: &self.prices,
        };
        let fills = broker
            .submit(
                &Plan {
                    market: stale,
                    resting: Vec::new(),
                },
                t,
            )
            .unwrap_or_default();
        let closed: BTreeSet<&str> = fills.iter().map(|f| f.symbol.as_str()).collect();
        state.resting = resting
            .into_iter()
            .filter(|o| !closed.contains(o.symbol.as_str()))
            .collect();
        fills
    }

    /// The 1m bars of one symbol, oldest first, that closed after the last
    /// match. Each bar is matched against the resting orders placed before
    /// it opened; a fill re-plans at the bar's close so the next bar sees the
    /// new take-profit and ladder leg.
    pub fn on_minute_bars(
        &mut self,
        state: &mut PaperState,
        symbol: &str,
        bars: &[Candle],
    ) -> Vec<Fill> {
        let mut fills = Vec::new();
        for bar in bars {
            if bar.ts < state.resting_since_ms {
                continue;
            }
            if let Some(p) = state.account.positions.get_mut(symbol) {
                p.observe(bar.high, bar.low);
            }
            let orders: Vec<(usize, &Order)> = state
                .resting
                .iter()
                .enumerate()
                .filter(|(_, o)| o.symbol == symbol)
                .collect();
            if orders.is_empty() {
                continue;
            }
            let mine: Vec<Order> = orders.iter().map(|(_, o)| (*o).clone()).collect();
            let hits = match_bar(&mine, state.account.positions.get(symbol), bar);
            if hits.is_empty() {
                continue;
            }
            let ts = bar.ts + MINUTE_MS;
            let mut broker = PaperBroker {
                state,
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
            self.prices.insert(symbol.to_string(), bar.close);
            let prices = self.prices.clone();
            fills.extend(self.replan(state, ts, &prices));
        }
        fills
    }
}
