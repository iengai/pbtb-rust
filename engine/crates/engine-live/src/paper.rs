//! The simulated account a paper bot trades: a [`Broker`] over
//! [`PaperState`], and the trader that drives `decide()` with it.
//!
//! The account changes only through `Account::apply_fill`; decisions only
//! through `decide()`; resting orders are matched by engine-core's bar
//! matcher against live 1m bars. This module supplies the environment:
//! which prices market orders get, fees and slippage, and when to decide.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::domain::account::{Account, Execution, Position};
use engine_core::domain::features::FeatureStore;
use engine_core::domain::market::{Candle, HOUR_MS, Instrument, MINUTE_MS, Ms, OrderSide, Side};
use engine_core::domain::order::{Order, OrderKind, Plan, Reason};
use engine_core::domain::spike::{
    Deferred, Ticker, next_funding_read, refusal, release_settlement,
};
use engine_core::domain::strategy::StrategyConfig;
use engine_core::ports::{Broker, Fill, PortError};
use engine_core::usecase::decide::{DecisionInput, decide, entry_trigger, spike_entries};
use engine_core::usecase::matching::{BarFill, Liquidity, further_parts, match_bar};

use crate::envelope::PaperParams;
use crate::intraday;
use crate::spike_desk::SpikeDesk;
pub use crate::spike_desk::SpikeEvent;
use crate::store::{FundingRow, PaperState};

/// A [`Broker`] over the paper account. Market orders fill at the price the
/// trader last set for the symbol, as taker with slippage; a limit among them
/// was just reached and fills at its price, as maker.
pub struct PaperBroker<'a> {
    pub state: &'a mut PaperState,
    pub params: &'a PaperParams,
    pub prices: &'a BTreeMap<String, f64>,
    /// Smallest order quantity per symbol; absent reads as no minimum.
    pub min_qty: &'a BTreeMap<String, f64>,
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

    /// An opening order below the minimum notional or the symbol's minimum
    /// quantity is not placed.
    fn opening_too_small(&self, o: &Order, price: f64) -> bool {
        !o.reduce_only && (o.qty * price < self.params.min_notional || self.below_min_qty(o))
    }

    fn below_min_qty(&self, o: &Order) -> bool {
        o.qty < self.min_qty.get(&o.symbol).copied().unwrap_or(0.0)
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
    fn account(&mut self) -> Result<Account, PortError> {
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
            // An entry already reached at its level fills there as maker.
            let (price, fee_rate) = match o.kind {
                OrderKind::Limit { price } => (price, self.params.maker_fee),
                _ => (self.slipped(o.order_side, px), self.params.taker_fee),
            };
            fills.push(self.execute(o, qty, price, fee_rate, now));
        }
        // The matcher skips an opening order too small at its fill price; an
        // add below the symbol's minimum quantity the exchange would reject.
        self.state.resting = plan
            .resting
            .iter()
            .filter(|o| !matches!(o.kind, OrderKind::Market))
            .filter(|o| o.reduce_only || !self.below_min_qty(o))
            .cloned()
            .collect();
        self.state.placed_at = self
            .state
            .resting
            .iter()
            .filter_map(|o| Some((o.symbol.clone(), *self.prices.get(&o.symbol)?)))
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
    instruments: Vec<Instrument>,
    min_qty: BTreeMap<String, f64>,
    /// Latest price per symbol: the last close fed, or a fresher ticker.
    pub prices: BTreeMap<String, f64>,
    /// Open time of the last 1h bar fed per symbol.
    pub last_bar: BTreeMap<String, Ms>,
    /// `entry.spike`'s signals and log.
    pub desk: SpikeDesk,
    /// Held symbols whose stop touch or time limit is already in the log.
    pub exit_seen: BTreeSet<(String, Ms, &'static str)>,
    /// Held symbols, set by the caller; under `entry.spike` their 1h bars
    /// are fetched besides the scope's.
    pub held: BTreeSet<String>,
    /// Symbols whose placement price is a fill's and has not met a bar yet;
    /// the hourly step keeps it. Not saved: after a restart the hour's
    /// price places them.
    fill_placed: BTreeSet<String>,
    /// When this run began: a release whose settlement fell before it is
    /// `late`.
    pub started_ms: Ms,
    /// Symbols the exchange has scheduled to delist, with the delisting
    /// time. A flat account cannot open them from the notice on, so a jump
    /// on one is refused as `delisting`; positions already held keep their
    /// exits.
    pub delisting: BTreeMap<String, Ms>,
    /// When `delisting` was last read.
    pub delisting_read_ms: Ms,
}

/// A settlement that fell while the bot was down releases late up to this
/// long after it, and is missed after.
const LATE_RELEASE_MS: Ms = HOUR_MS;

impl PaperTrader {
    /// Logs, once per position per run, the first snapshot at which a held symbol
    /// reached its resting stop (`stop`) or its time limit (`time_limit`),
    /// with the ticker's best bid and ask: the paper fills these on 1m bars,
    /// and the quotes show what a real close would have met.
    fn log_exit_quotes(&mut self, state: &PaperState, listed: &BTreeMap<String, Ticker>, now: Ms) {
        let held = &state.account.positions;
        self.exit_seen
            .retain(|(s, at, _)| held.get(s).is_some_and(|p| p.opened_ms == *at));
        for (s, pos) in held {
            let Some(t) = listed.get(s) else {
                continue;
            };
            let stop = state.resting.iter().find_map(|o| match o.kind {
                OrderKind::Stop { trigger } if &o.symbol == s => Some((o.order_side, trigger)),
                _ => None,
            });
            let reached = stop.and_then(|(side, trigger)| {
                let hit = match side {
                    OrderSide::Buy => t.price >= trigger,
                    OrderSide::Sell => t.price <= trigger,
                };
                hit.then_some(trigger)
            });
            let timed_out = self
                .cfg
                .exit
                .max_hold_hours
                .is_some_and(|h| (now - pos.opened_ms) as f64 >= h * HOUR_MS as f64);
            for (kind, due, stop) in [
                ("stop", reached.is_some(), reached),
                ("time_limit", timed_out, None),
            ] {
                if due && self.exit_seen.insert((s.clone(), pos.opened_ms, kind)) {
                    self.desk.log.push(SpikeEvent {
                        ts: now,
                        symbol: s.clone(),
                        kind,
                        price: t.price,
                        bid: t.bid,
                        ask: t.ask,
                        stop,
                        ..SpikeEvent::default()
                    });
                }
            }
        }
    }

    /// The tradable symbols of the last instrument read.
    pub fn listed(&self) -> impl Iterator<Item = &String> {
        self.min_qty.keys()
    }

    pub fn is_listed(&self, symbol: &str) -> bool {
        self.min_qty.contains_key(symbol)
    }

    pub fn new(cfg: StrategyConfig, params: PaperParams) -> Self {
        let features = FeatureStore::new(&cfg.features);
        Self {
            cfg,
            params,
            features,
            instruments: Vec::new(),
            min_qty: BTreeMap::new(),
            prices: BTreeMap::new(),
            last_bar: BTreeMap::new(),
            desk: SpikeDesk::default(),
            held: BTreeSet::new(),
            exit_seen: BTreeSet::new(),
            fill_placed: BTreeSet::new(),
            started_ms: 0,
            delisting: BTreeMap::new(),
            delisting_read_ms: 0,
        }
    }

    /// `entry.spike`, at one whole-market snapshot answered at `now` for the
    /// check mark `mark` (a jump's delay counts from the mark): the watch
    /// sees every listed USDT perpetual; a jump on an eligible flat symbol
    /// waits for its delay, and those due open at this snapshot's prices as
    /// taker, each position taking its resting orders at once while every
    /// other symbol keeps its own. Held symbols take the snapshot's price.
    pub fn on_tickers(
        &mut self,
        state: &mut PaperState,
        tickers: &BTreeMap<String, Ticker>,
        now: Ms,
        mark: Ms,
    ) -> Vec<Fill> {
        let Some(spec) = self.cfg.entry.spike.clone() else {
            return Vec::new();
        };
        let listed: BTreeMap<String, Ticker> = tickers
            .iter()
            .filter(|(s, _)| self.min_qty.contains_key(s.as_str()))
            .map(|(s, t)| (s.clone(), *t))
            .collect();
        for (s, t) in &listed {
            if state.account.positions.contains_key(s) {
                self.prices.insert(s.clone(), t.price);
            }
        }
        self.log_exit_quotes(state, &listed, now);
        let held: BTreeSet<String> = state.account.positions.keys().cloned().collect();
        let mut due = self.desk.snapshot(&spec, &listed, &held, now, mark);
        for d in &mut due {
            if d.refused.is_none() && self.delisting.contains_key(&d.symbol) {
                d.refused = Some("delisting");
            }
        }
        self.defer(state, &listed, now);
        if due.is_empty() {
            return Vec::new();
        }
        let open: Vec<String> = due
            .iter()
            .filter(|d| d.refused.is_none())
            .map(|d| d.symbol.clone())
            .collect();
        let fills = self.open_due(state, &listed, &open, now);
        let opened = |s: &str| {
            fills
                .iter()
                .any(|f| f.symbol == s && f.reason == Reason::Entry)
        };
        self.desk.log_due(&due, &listed, &opened, now);
        fills
    }

    /// Under `squeeze_guard.release`, defers each jump the guard refused at
    /// this snapshot, one per symbol: a symbol already deferred keeps its
    /// first.
    fn defer(&mut self, state: &mut PaperState, listed: &BTreeMap<String, Ticker>, now: Ms) {
        for f in std::mem::take(&mut self.desk.flagged) {
            if state.deferred.contains_key(&f.symbol) {
                continue;
            }
            let tk = listed.get(&f.symbol).copied().unwrap_or_default();
            self.desk.log.push(SpikeEvent {
                ts: now,
                symbol: f.symbol.clone(),
                kind: "defer",
                price: tk.price,
                bid: tk.bid,
                ask: tk.ask,
                deferred_ts: Some(f.ts),
                deferred_price: Some(f.price),
                index_discount: f.read.discount,
                oi_rise_30m: f.read.oi_rise_30m,
                oi_rise_240m: f.read.oi_rise_240m,
                oi_source: f.read.oi_source,
                ..SpikeEvent::default()
            });
            state
                .deferred
                .insert(f.symbol, Deferred::new(f.ts, f.price, &f.read));
        }
    }

    /// The deferred symbols whose funding history is due a read now, each
    /// with the time after which its settlements count; the next read of
    /// each is set.
    pub fn deferred_reads(&self, state: &mut PaperState, now: Ms) -> Vec<(String, Ms)> {
        let Some(r) = self.release() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (s, d) in &mut state.deferred {
            if d.next_read <= now {
                d.next_read = next_funding_read(now).min(d.expires(r.max_wait_hours).max(now + 1));
                out.push((s.clone(), d.ts));
            }
        }
        out
    }

    fn release(&self) -> Option<engine_core::domain::strategy::SqueezeRelease> {
        self.cfg.entry.spike.as_ref()?.squeeze_guard?.release
    }

    /// Under `squeeze_guard.release`, with `rows` the funding settlements
    /// read for deferred symbols: a symbol whose release came is judged as
    /// an entry made now on every rule but the guard and opens at once at
    /// `tickers`' price, or is dropped; one waiting past `max_wait_hours`
    /// expires. Either way it is no longer deferred.
    pub fn on_deferred(
        &mut self,
        state: &mut PaperState,
        tickers: &BTreeMap<String, Ticker>,
        rows: &BTreeMap<String, Vec<(Ms, f64)>>,
        now: Ms,
    ) -> Vec<Fill> {
        let (Some(spec), Some(rel)) = (self.cfg.entry.spike.clone(), self.release()) else {
            return Vec::new();
        };
        let mut fills = Vec::new();
        let symbols: Vec<String> = state.deferred.keys().cloned().collect();
        for s in symbols {
            let d = state.deferred[&s].clone();
            let expires = d.expires(rel.max_wait_hours);
            let release = rows
                .get(&s)
                .and_then(|r| release_settlement(r, d.ts, rel.min_funding))
                .filter(|x| x.0 <= expires);
            let wait_hours = Some((now - d.ts) as f64 / HOUR_MS as f64);
            let Some((at, rate)) = release else {
                if now >= expires {
                    state.deferred.remove(&s);
                    self.desk.log.push(SpikeEvent {
                        ts: now,
                        symbol: s,
                        kind: "expire",
                        deferred_ts: Some(d.ts),
                        deferred_price: Some(d.price),
                        wait_hours,
                        ..SpikeEvent::default()
                    });
                }
                continue;
            };
            state.deferred.remove(&s);
            let late = at < self.started_ms;
            let tk = tickers.get(&s).copied().filter(|_| self.is_listed(&s));
            let minute = now.div_euclid(MINUTE_MS) * MINUTE_MS;
            let runup_low = spec
                .max_runup
                .and_then(|r| self.desk.runup.low_before(&s, minute, r.span()));
            let hours = spec.max_runup.map(|_| self.desk.runup.has_hours(&s));
            let positions = state.account.positions.len();
            let mut refused = if late && now - at > LATE_RELEASE_MS {
                Some("missed")
            } else if hours == Some(false) {
                Some("runup_unknown")
            } else if let Some(tk) = tk {
                if state.account.positions.contains_key(&s) {
                    Some("held")
                } else if self.desk.pending.iter().any(|p| p.symbol == s) {
                    Some("pending")
                } else if self.delisting.contains_key(&s) {
                    Some("delisting")
                } else {
                    refusal(
                        &spec,
                        &tk,
                        tk.price,
                        runup_low,
                        self.desk.facts.get(&s),
                        self.desk.t14(&s),
                    )
                }
            } else {
                Some("listed")
            };
            let mut opened = false;
            if let (None, Some(tk)) = (refused, tk) {
                let one = BTreeMap::from([(s.clone(), tk)]);
                let got = self.open_due(state, &one, std::slice::from_ref(&s), now);
                opened = got
                    .iter()
                    .any(|f| f.symbol == s && f.reason == Reason::Entry);
                if opened {
                    state.released.insert(s.clone());
                } else {
                    refused = Some("not_taken");
                }
                fills.extend(got);
            }
            let tk = tk.unwrap_or_default();
            let sq = self.desk.squeeze.read(&s, now, &tk);
            self.desk.log.push(SpikeEvent {
                ts: now,
                symbol: s,
                kind: "release",
                price: tk.price,
                bid: tk.bid,
                ask: tk.ask,
                change_24h: Some(tk.change_24h),
                refused,
                opened: Some(opened),
                runup_low,
                runup_hours: hours,
                positions: Some(positions),
                index_discount_now: sq.discount_now,
                oi_rise_30m: sq.oi_rise_30m,
                oi_rise_240m: sq.oi_rise_240m,
                oi_source: sq.oi_source,
                deferred_ts: Some(d.ts),
                deferred_price: Some(d.price),
                wait_hours,
                settlement_ts: Some(at),
                funding_rate: Some(rate),
                lag_seconds: Some((now - at) as f64 / 1000.0),
                since_deferred: (tk.price > 0.0).then(|| tk.price / d.price - 1.0),
                late: Some(late),
                ..SpikeEvent::default()
            });
        }
        fills
    }

    /// Opens the `due` symbols that `spike_entries` takes at `listed`'s
    /// prices; each takes its resting orders at once.
    fn open_due(
        &mut self,
        state: &mut PaperState,
        listed: &BTreeMap<String, Ticker>,
        due: &[String],
        now: Ms,
    ) -> Vec<Fill> {
        let mut prices = self.prices.clone();
        for s in due {
            prices.insert(s.clone(), listed[s].price);
        }
        let market = spike_entries(
            &self.cfg,
            &DecisionInput {
                now,
                instruments: &self.instruments,
                prices: &prices,
                features: &self.features,
                account: &state.account,
            },
            due,
        );
        if market.is_empty() {
            return Vec::new();
        }
        let plan = Plan {
            market,
            resting: state.resting.clone(),
        };
        let since = state.resting_since_ms;
        let placed_at = state.placed_at.clone();
        let mut fills = self.submit_plan(state, &plan, now, &prices);
        state.resting_since_ms = since;
        state.placed_at = placed_at;
        let opened: BTreeSet<String> = fills.iter().map(|f| f.symbol.clone()).collect();
        for s in &opened {
            self.prices.insert(s.clone(), prices[s]);
        }
        if !opened.is_empty() {
            fills.extend(self.replan_symbols(state, now, &prices, &BTreeSet::new(), &opened));
            state.resting_since_ms = since;
        }
        fills
    }

    pub fn instruments(&self) -> &[Instrument] {
        &self.instruments
    }

    pub fn set_instruments(&mut self, instruments: Vec<Instrument>) {
        self.min_qty = instruments
            .iter()
            .map(|i| (i.symbol.clone(), i.min_qty))
            .collect();
        self.instruments = instruments;
    }

    /// Pays `symbol`'s settlements on its position at the latest price;
    /// returns one row per settlement, none when nothing is held.
    pub fn settle_funding(
        &self,
        state: &mut PaperState,
        symbol: &str,
        rates: &[(Ms, f64)],
    ) -> Vec<FundingRow> {
        let Some((side, qty, avg)) = state
            .account
            .positions
            .get(symbol)
            .map(|p| (p.side, p.qty, p.avg_price))
        else {
            return Vec::new();
        };
        let price = self.prices.get(symbol).copied().unwrap_or(avg);
        let rows: Vec<FundingRow> = rates
            .iter()
            .filter_map(|&(ts, rate)| {
                Some(FundingRow {
                    ts,
                    symbol: symbol.to_string(),
                    side,
                    qty,
                    price,
                    rate,
                    paid: state.account.apply_funding(symbol, price, rate)?,
                })
            })
            .collect();
        state.funding_paid += rows.iter().map(|r| r.paid).sum::<f64>();
        rows
    }

    /// Closes every position of an account that no longer covers its
    /// maintenance margin, at prices that leave nothing: what it is worth is
    /// taken from the positions in proportion to their notional. Empty while
    /// the account stands.
    pub fn liquidate(&self, state: &mut PaperState, now: Ms) -> Vec<Fill> {
        let equity = state.account.equity(|s| self.prices.get(s).copied());
        if equity > self.maintenance_margin(state) {
            return Vec::new();
        }
        let held: Vec<(String, Position, f64)> = state
            .account
            .positions
            .iter()
            .map(|(s, p)| {
                let px = self.prices.get(s).copied().unwrap_or(p.avg_price);
                (s.clone(), p.clone(), px)
            })
            .collect();
        let notional: f64 = held.iter().map(|(_, p, px)| p.notional(*px)).sum();
        let mut broker = PaperBroker {
            state: &mut *state,
            params: &self.params,
            prices: &self.prices,
            min_qty: &self.min_qty,
        };
        let taker = self.params.taker_fee;
        let mut fills = Vec::new();
        for (symbol, p, px) in held {
            // What the close nets per unit, realized less its fee.
            let net = p.side.sign() * (px - p.avg_price) - equity * px / notional;
            let (order_side, price) = match p.side {
                Side::Long => (OrderSide::Sell, (p.avg_price + net) / (1.0 - taker)),
                Side::Short => (OrderSide::Buy, (p.avg_price - net) / (1.0 + taker)),
            };
            let order = Order {
                symbol,
                side: p.side,
                order_side,
                qty: p.qty,
                kind: OrderKind::Market,
                reduce_only: true,
                reason: Reason::Liquidation,
            };
            fills.push(broker.execute(&order, p.qty, price, taker, now));
        }
        if !fills.is_empty() {
            state.account.balance = 0.0;
            state.resting.clear();
        }
        fills
    }

    /// Maintenance margin of the open positions at the latest prices.
    pub fn maintenance_margin(&self, state: &PaperState) -> f64 {
        state
            .account
            .positions
            .iter()
            .map(|(s, p)| {
                let px = self.prices.get(s).copied().unwrap_or(p.avg_price);
                p.notional(px) * self.params.maintenance_margin_rate
            })
            .sum()
    }

    /// Feeds one completed 1h bar. Bars of one symbol must arrive in order.
    pub fn on_hour_bar(&mut self, symbol: &str, bar: &Candle) {
        self.features.on_bar(symbol, bar);
        self.prices.insert(symbol.to_string(), bar.close);
        self.last_bar.insert(symbol.to_string(), bar.ts);
    }

    /// Symbols whose 1m bars must be watched: every held symbol, observed
    /// each minute whether or not it has resting orders, every symbol with
    /// resting orders, and the symbols whose entries are decided each minute.
    pub fn watched(&self, state: &PaperState) -> BTreeSet<String> {
        state
            .account
            .positions
            .keys()
            .cloned()
            .chain(state.resting.iter().map(|o| o.symbol.clone()))
            .chain(self.cfg.minute_entry_symbols().iter().cloned())
            .collect()
    }

    /// The watched symbols that lack an intraday bar completed by `at`, with
    /// the start of the 1m bars that [`Self::fill_closes`] needs for them:
    /// after a start, or minutes that were never matched.
    pub fn missing_closes(&self, state: &PaperState, at: Ms) -> Option<(Ms, BTreeSet<String>)> {
        intraday::missing(&self.cfg, &state.account, self.watched(state), at)
    }

    /// Rebuilds the intraday bars of each symbol from its 1m bars up to
    /// `at`, and replaces the resting orders of the held ones, whose exits
    /// may rest at an average.
    pub fn fill_closes(
        &mut self,
        state: &mut PaperState,
        at: Ms,
        bars: &BTreeMap<String, Vec<Candle>>,
    ) {
        intraday::rebuild(&self.cfg, &mut state.account, bars);
        let held: BTreeSet<String> = bars
            .keys()
            .filter(|s| state.account.positions.contains_key(*s))
            .filter(|s| !self.cfg.timed_exits(s).is_empty())
            .cloned()
            .collect();
        if !held.is_empty() {
            let since = state.resting_since_ms;
            // After a restart the last known price is a 1h close; the bars
            // end at `at`.
            let mut prices = self.prices.clone();
            for (s, b) in bars.iter().filter_map(|(s, b)| Some((s, b.last()?))) {
                prices.insert(s.clone(), b.close);
            }
            self.replan_symbols(state, at, &prices, &BTreeSet::new(), &held);
            state.resting_since_ms = since;
        }
    }

    /// The hourly step at `t` (a whole hour): close held symbols with no bar
    /// for `stale_close_hours`, decide, execute market orders at `prices`,
    /// re-decide on the new account for the resting set, as the backtester
    /// does at each hour. The resting set meets 1m bars from `placed` on
    /// (never before `t`): a plan made late cannot fill on earlier prices.
    /// Market fills are stamped `now`, when `tickers` priced them. A symbol
    /// that enters by the minute never opens here: `now` may be long past
    /// `t`, and its entries are decided at each minute's close.
    pub fn on_hour(
        &mut self,
        state: &mut PaperState,
        t: Ms,
        tickers: &BTreeMap<String, f64>,
        placed: Ms,
        now: Ms,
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
        let mut plan = self.plan(state, t, &live);
        plan.market
            .retain(|o| o.reduce_only || !self.cfg.enters_by_the_minute(&o.symbol));
        // A placement from a fill whose orders have not met a bar yet stays.
        let pending = state.placed_at.clone();
        let mut broker = PaperBroker {
            state,
            params: &self.params,
            prices: &live,
            min_qty: &self.min_qty,
        };
        let now = now.max(t);
        let mut hour_fills = broker.submit(&plan, now).unwrap_or_default();
        if !plan.market.is_empty() {
            hour_fills.extend(self.replan(state, now, &live));
        }
        self.fill_placed.retain(|s| {
            state.placed_at.contains_key(s) && !hour_fills.iter().any(|f| &f.symbol == s)
        });
        for (s, px) in pending
            .into_iter()
            .filter(|(s, _)| self.fill_placed.contains(s))
        {
            state.placed_at.insert(s, px);
        }
        fills.extend(hour_fills);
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
        self.submit_plan(state, &plan, now, prices)
    }

    /// One decision at a minute's close, as the backtester makes it: the
    /// reduce-only market orders of `checked` symbols execute now, and only
    /// `symbols` (those that filled) have their resting orders replaced;
    /// every other symbol keeps its orders.
    fn replan_symbols(
        &mut self,
        state: &mut PaperState,
        now: Ms,
        prices: &BTreeMap<String, f64>,
        checked: &BTreeSet<String>,
        symbols: &BTreeSet<String>,
    ) -> Vec<Fill> {
        let mut plan = self.plan(state, now, prices);
        plan.market
            .retain(|o| o.reduce_only && checked.contains(&o.symbol));
        plan.resting.retain(|o| symbols.contains(&o.symbol));
        plan.resting.extend(
            state
                .resting
                .iter()
                .filter(|o| !symbols.contains(&o.symbol))
                .cloned(),
        );
        let mut kept = state.placed_at.clone();
        kept.retain(|s, _| !symbols.contains(s));
        let fills = self.submit_plan(state, &plan, now, prices);
        state.placed_at.retain(|s, _| symbols.contains(s));
        state.placed_at.extend(kept);
        fills
    }

    /// `entry.every_minute`: the plan's entries for `flat` symbols execute
    /// at the minute's close (a pullback or band reached inside the minute:
    /// there, `entry_trigger`), as in the backtest, and each position opened
    /// takes its resting orders at once; other symbols keep theirs.
    fn enter_at_close(
        &mut self,
        state: &mut PaperState,
        close: Ms,
        flat: &BTreeSet<String>,
        bars: &BTreeMap<String, &Candle>,
    ) -> Vec<Fill> {
        // A pullback or band reached inside the minute enters there.
        let mut prices = self.prices.clone();
        for (s, bar) in bars.iter().filter(|(s, _)| flat.contains(s.as_str())) {
            if let Some(px) = entry_trigger(&self.cfg, &state.account, s, bar) {
                prices.insert(s.clone(), px);
            }
        }
        let mut plan = self.plan(state, close, &prices);
        plan.market
            .retain(|o| o.reason == Reason::Entry && !o.reduce_only && flat.contains(&o.symbol));
        if plan.market.is_empty() {
            return Vec::new();
        }
        plan.resting = state.resting.clone();
        let since = state.resting_since_ms;
        let placed_at = state.placed_at.clone();
        let mut fills = self.submit_plan(state, &plan, close, &prices);
        state.resting_since_ms = since;
        state.placed_at = placed_at;
        let opened: BTreeSet<String> = fills.iter().map(|f| f.symbol.clone()).collect();
        if !opened.is_empty() {
            fills.extend(self.replan_symbols(state, close, &prices, &BTreeSet::new(), &opened));
        }
        fills
    }

    fn submit_plan(
        &mut self,
        state: &mut PaperState,
        plan: &Plan,
        now: Ms,
        prices: &BTreeMap<String, f64>,
    ) -> Vec<Fill> {
        let mut broker = PaperBroker {
            state,
            params: &self.params,
            prices,
            min_qty: &self.min_qty,
        };
        broker.submit(plan, now).unwrap_or_default()
    }

    /// After the take-profit `hits` of `mine` in `bar` are booked: each next
    /// scale-out part, planned at once on the reduced position and placed at
    /// the previous part's fill price, fills in the same minute if the minute
    /// reaches it or that price is already past its level (matching's
    /// [`further_parts`]), as in the backtest. Each fill comes with its
    /// price before slippage.
    fn fill_further_parts(
        &self,
        state: &mut PaperState,
        symbol: &str,
        bar: &Candle,
        mine: &[Order],
        hits: &[BarFill],
    ) -> Vec<(Fill, f64)> {
        let mut out = Vec::new();
        if self.cfg.exit.scale_out.is_none() {
            return out;
        }
        let Some(side) = state.account.positions.get(symbol).map(|p| p.side) else {
            return out;
        };
        let mut at = self.prices.clone();
        further_parts(
            state,
            mine,
            hits,
            side,
            bar,
            |state, filled| {
                let held = state.account.positions.get(symbol)?.qty;
                at.insert(symbol.to_string(), filled);
                let o = self
                    .plan(state, bar.ts, &at)
                    .resting
                    .into_iter()
                    .find(|o| o.symbol == symbol && o.reason == Reason::TakeProfit)?;
                Some((o, held))
            },
            |state, o, f| {
                let mut broker = PaperBroker {
                    state,
                    params: &self.params,
                    prices: &self.prices,
                    min_qty: &self.min_qty,
                };
                let (price, fee_rate) = match f.liquidity {
                    Liquidity::Maker => (f.price, self.params.maker_fee),
                    Liquidity::Taker => {
                        (broker.slipped(o.order_side, f.price), self.params.taker_fee)
                    }
                };
                out.push((broker.execute(o, f.qty, price, fee_rate, bar.ts), f.price));
            },
        );
        out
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
            min_qty: &self.min_qty,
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

    /// 1m bars per watched symbol, each oldest first, walked minute by
    /// minute across symbols as the backtester walks an hour on 1m candles.
    /// Each held symbol's bar meets its resting orders as they stood when the
    /// minute opened (a fill is stamped with the candle's open time), then
    /// the bar is observed and its close recorded. Once every symbol is done,
    /// one decision at the minute's close, on the latest closes: every held
    /// symbol with a bar this minute has its reduce-only market orders
    /// (stops, risk closes, trailing and signal exits, max hold) executed at that close, and
    /// the symbols that filled, or whose timed exits may move at that close,
    /// have their resting orders replaced. A flat symbol's bar extends its
    /// range for pullback entries, and with `entry.every_minute` the flat
    /// symbols with a bar may open at that close, or at a pullback or band
    /// level reached inside the minute.
    pub fn on_minute_bars(
        &mut self,
        state: &mut PaperState,
        bars: &BTreeMap<String, Vec<Candle>>,
    ) -> Vec<Fill> {
        let minutes: BTreeSet<Ms> = bars.values().flatten().map(|b| b.ts).collect();
        let mut fills = Vec::new();
        let history = self.cfg.intraday_history();
        for minute in minutes {
            let close = minute + MINUTE_MS;
            // Before `placed` no order was resting, and what a late hourly step
            // did had not happened yet; the minute's own decision still runs.
            let placed = state.resting_since_ms;
            let live = minute >= placed;
            let resting = state.resting.clone();
            let mut filled = BTreeSet::new();
            let mut checked = BTreeSet::new();
            // Each symbol's last fill price before slippage, where the orders
            // decided at the close are placed, except for symbols in `moved`
            // (their timed exits move): those stay at the close (3.6).
            let mut last_px: BTreeMap<String, f64> = BTreeMap::new();
            let mut moved = BTreeSet::new();
            for (symbol, symbol_bars) in bars {
                let Some(bar) = symbol_bars.iter().find(|b| b.ts == minute) else {
                    continue;
                };
                // A position opened inside this minute (a spike entry) never
                // meets prices from before its fill.
                let held = state.account.positions.contains_key(symbol);
                let settled = settled_by(&state.account, symbol, minute) || (live && !held);
                let placed_at = (live && settled)
                    .then(|| state.placed_at.remove(symbol))
                    .flatten();
                if placed_at.is_some() {
                    self.fill_placed.remove(symbol);
                }
                // Resting orders only manage an open position.
                if settled && state.account.positions.contains_key(symbol) {
                    checked.insert(symbol.clone());
                    let mine: Vec<Order> = resting
                        .iter()
                        .filter(|o| live && &o.symbol == symbol)
                        .cloned()
                        .collect();
                    let hits = match_bar(
                        &mine,
                        state.account.positions.get(symbol),
                        bar,
                        placed_at,
                        self.params.min_notional,
                    );
                    if !hits.is_empty() {
                        filled.insert(symbol.clone());
                    }
                    let mut broker = PaperBroker {
                        state: &mut *state,
                        params: &self.params,
                        prices: &self.prices,
                        min_qty: &self.min_qty,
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
                        fills.push(broker.execute(o, hit.qty, price, fee_rate, minute));
                        last_px.insert(symbol.clone(), hit.price);
                    }
                    for (f, px) in self.fill_further_parts(state, symbol, bar, &mine, &hits) {
                        fills.push(f);
                        last_px.insert(symbol.clone(), px);
                    }
                }
                // Matched, then observed, then priced: the backtest's order.
                if settled {
                    if let Some(p) = state.account.positions.get_mut(symbol) {
                        p.observe(bar.high, bar.low, bar.close);
                    } else if !checked.contains(symbol) {
                        state.account.observe_flat(symbol, bar.high, bar.low);
                    }
                }
                self.prices.insert(symbol.clone(), bar.close);
                if let Some(h) = &history {
                    state
                        .account
                        .observe_bar(symbol, close, bar.high, bar.close, h);
                }
                if checked.contains(symbol)
                    && state.account.positions.contains_key(symbol)
                    && self.cfg.exits_move_at(symbol, close)
                {
                    filled.insert(symbol.clone());
                    moved.insert(symbol.clone());
                }
            }
            if !checked.is_empty() {
                let prices = self.prices.clone();
                fills.extend(self.replan_symbols(state, close, &prices, &checked, &filled));
                for (s, px) in last_px.into_iter().filter(|(s, _)| !moved.contains(s)) {
                    if let Some(at) = state.placed_at.get_mut(&s) {
                        *at = px;
                        self.fill_placed.insert(s);
                    }
                }
            }
            let flat: BTreeSet<String> = self
                .cfg
                .minute_entry_symbols()
                .iter()
                .filter(|s| {
                    !state.account.positions.contains_key(s.as_str())
                        && (live || settled_by(&state.account, s, minute))
                        && bars
                            .get(s.as_str())
                            .is_some_and(|b| b.iter().any(|b| b.ts == minute))
                })
                .cloned()
                .collect();
            if !flat.is_empty() {
                let minute_bars: BTreeMap<String, &Candle> = flat
                    .iter()
                    .filter_map(|s| {
                        Some((s.clone(), bars.get(s)?.iter().find(|b| b.ts == minute)?))
                    })
                    .collect();
                fills.extend(self.enter_at_close(state, close, &flat, &minute_bars));
            }
            // A re-plan inside this minute does not make orders rest earlier.
            state.resting_since_ms = state.resting_since_ms.max(placed);
        }
        fills
    }
}

/// Whether what `symbol` holds, or its last exit when flat, dates from before
/// the minute opening at `minute`.
pub(crate) fn settled_by(account: &Account, symbol: &str, minute: Ms) -> bool {
    match account.positions.get(symbol) {
        Some(p) => p.opened_ms.max(p.last_fill_ms) <= minute,
        None => account
            .last_exit_ms
            .get(symbol)
            .is_none_or(|&t| t <= minute),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::domain::market::{Instrument, Side};
    use engine_core::domain::spike::{SymbolFacts, Turnover, TurnoverTable};
    use engine_core::domain::strategy::{SqueezeGuard, SqueezeIndex};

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
            min_qty: &BTreeMap::new(),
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
    fn funding_is_paid_at_the_latest_price_and_counted() {
        let cfg: StrategyConfig =
            serde_json::from_str(include_str!("../../../configs/example_short_ladder.json"))
                .unwrap();
        let mut t = PaperTrader::new(cfg, params());
        let mut state = short_with_take_profit();
        let sym = state.account.positions.keys().next().unwrap().clone();
        let qty = state.account.positions[&sym].qty;
        t.prices.insert(sym.clone(), 100.0);
        let before = state.account.balance;
        let rows = t.settle_funding(&mut state, &sym, &[(1, 0.001), (2, -0.003)]);
        assert_eq!(rows.iter().map(|r| r.ts).collect::<Vec<_>>(), vec![1, 2]);
        assert!(rows.iter().all(|r| r.qty == qty && r.price == 100.0));
        let paid: f64 = rows.iter().map(|r| r.paid).sum();
        // A short receives a positive rate and pays a negative one.
        assert!((paid - qty * 100.0 * 0.002).abs() < 1e-9);
        assert!((state.account.balance - (before - paid)).abs() < 1e-9);
        assert!((state.funding_paid - paid).abs() < 1e-12);
        assert!(t.settle_funding(&mut state, "NOPE", &[(1, 0.1)]).is_empty());
        let mm = t.maintenance_margin(&state);
        assert!((mm - qty * 100.0 * 0.01).abs() < 1e-9);
    }

    #[test]
    fn a_liquidation_closes_everything_and_leaves_nothing() {
        let cfg: StrategyConfig =
            serde_json::from_str(include_str!("../../../configs/example_short_ladder.json"))
                .unwrap();
        let mut state = PaperState::new(100.0, 0);
        let mut t = PaperTrader::new(cfg, params());
        t.prices = BTreeMap::from([("A".to_string(), 100.0), ("B".to_string(), 100.0)]);
        let plan = Plan {
            market: vec![
                order("A", OrderSide::Sell, 5.0, OrderKind::Market, false),
                order("B", OrderSide::Sell, 2.0, OrderKind::Market, false),
            ],
            resting: vec![],
        };
        let (p, prices) = (params(), t.prices.clone());
        let mut broker = PaperBroker {
            state: &mut state,
            params: &p,
            prices: &prices,
            min_qty: &BTreeMap::new(),
        };
        broker.submit(&plan, 1).unwrap();
        t.prices.insert("A".into(), 110.0);
        assert!(t.liquidate(&mut state, 2).is_empty());
        let before = state.account.balance;
        t.prices.insert("A".into(), 119.0);
        let entries: BTreeMap<String, f64> = state
            .account
            .positions
            .iter()
            .map(|(s, p)| (s.clone(), p.avg_price))
            .collect();
        let fills = t.liquidate(&mut state, 3);
        assert_eq!(fills.len(), 2);
        assert!(fills.iter().all(|f| f.reason == Reason::Liquidation));
        let net: f64 = fills
            .iter()
            .map(|f| (entries[&f.symbol] - f.price) * f.qty - f.fee)
            .sum();
        assert!((before + net).abs() < 1e-9, "{net}");
        assert!(state.account.positions.is_empty());
        assert_eq!(state.account.balance, 0.0);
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
            min_qty: &BTreeMap::new(),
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
            serde_json::from_str(include_str!("../../../configs/example_short_ladder.json"))
                .unwrap();
        let mut trader = PaperTrader::new(cfg, params());
        let mut state = PaperState::new(1000.0, 0);
        trader.prices.insert("A".into(), 100.0);
        {
            let mut broker = PaperBroker {
                state: &mut state,
                params: &trader.params,
                prices: &trader.prices,
                min_qty: &BTreeMap::new(),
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
            min_qty: &BTreeMap::new(),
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
    fn a_held_symbol_without_resting_orders_is_still_watched() {
        let mut state = short_with_take_profit();
        state.resting.clear();
        let cfg: StrategyConfig =
            serde_json::from_str(include_str!("../../../configs/example_short_ladder.json"))
                .unwrap();
        let trader = PaperTrader::new(cfg, params());
        assert!(trader.watched(&state).contains("A"));
    }

    #[test]
    fn every_watched_symbol_s_minute_close_is_recorded() {
        let cfg: StrategyConfig =
            serde_json::from_str(include_str!("../../../configs/example_short_ladder.json"))
                .unwrap();
        let mut trader = PaperTrader::new(cfg, PaperParams::default());
        trader.prices.insert("A".into(), 100.0);
        let mut state = short_with_take_profit();
        let bars = BTreeMap::from([("A".to_string(), vec![bar(0, 99.0, 97.0)])]);
        let fills = trader.on_minute_bars(&mut state, &bars);
        assert!(fills.is_empty(), "{fills:?}");
        assert_eq!(trader.prices["A"], bar(0, 99.0, 97.0).close);
    }

    #[test]
    fn opening_orders_and_adds_below_the_min_qty_are_not_placed() {
        let p = params();
        let mut state = PaperState::new(1000.0, 0);
        let prices = BTreeMap::from([("A".to_string(), 100.0)]);
        let min_qty = BTreeMap::from([("A".to_string(), 1.0)]);
        let mut broker = PaperBroker {
            state: &mut state,
            params: &p,
            prices: &prices,
            min_qty: &min_qty,
        };
        let add = order(
            "A",
            OrderSide::Sell,
            0.5,
            OrderKind::Limit { price: 110.0 },
            false,
        );
        let tp = order(
            "A",
            OrderSide::Buy,
            0.5,
            OrderKind::Limit { price: 90.0 },
            true,
        );
        let plan = Plan {
            market: vec![order("A", OrderSide::Sell, 0.5, OrderKind::Market, false)],
            resting: vec![add, tp],
        };
        let fills = broker.submit(&plan, 0).unwrap();
        assert!(fills.is_empty(), "{fills:?}");
        assert_eq!(state.resting.len(), 1);
        assert!(
            state.resting[0].reduce_only,
            "a reduce is kept whatever its size"
        );
    }

    #[test]
    fn risk_closes_are_checked_at_every_minute_close_without_a_fill() {
        let cfg: StrategyConfig =
            serde_json::from_str(include_str!("../../../configs/example_short_ladder.json"))
                .unwrap();
        let mut trader = PaperTrader::new(cfg, PaperParams::default());
        trader.prices.insert("A".into(), 100.0);
        let mut state = short_with_take_profit();
        // Closes at 160: a 60 loss on the 1-unit short breaches the 5% cap;
        // the take-profit at 96 is not reached.
        let bars = BTreeMap::from([("A".to_string(), vec![bar(0, 170.0, 150.0)])]);
        let fills = trader.on_minute_bars(&mut state, &bars);
        assert_eq!(fills.len(), 1, "{fills:?}");
        assert_eq!(fills[0].reason, Reason::RiskClose);
        assert_eq!(fills[0].ts, MINUTE_MS, "stamped with the minute's close");
        assert!(state.account.positions.is_empty());
    }

    #[test]
    fn a_take_profit_fills_as_maker_on_the_first_bar_through_it_then_replans() {
        let cfg: StrategyConfig =
            serde_json::from_str(include_str!("../../../configs/example_short_ladder.json"))
                .unwrap();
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
        assert_eq!(
            f.ts, MINUTE_MS,
            "stamped with the candle's open time, as the backtest"
        );
        assert!(state.account.positions.is_empty());
        // The re-plan at that close left nothing for the flat symbol.
        assert!(state.resting.iter().all(|o| o.symbol != "A"));
        assert_eq!(state.resting_since_ms, 2 * MINUTE_MS);
    }

    #[test]
    fn a_take_profit_already_reached_when_placed_fills_at_that_price_as_taker() {
        let cfg: StrategyConfig =
            serde_json::from_str(include_str!("../../../configs/example_short_ladder.json"))
                .unwrap();
        let mut trader = PaperTrader::new(cfg, PaperParams::default());
        trader.prices.insert("A".into(), 100.0);
        let mut state = short_with_take_profit();
        assert_eq!(state.placed_at.get("A"), Some(&100.0));
        // As if placed with the price at 95, under the short's target of 96.
        state.placed_at.insert("A".into(), 95.0);
        let bars = BTreeMap::from([("A".to_string(), vec![bar(0, 101.0, 97.0)])]);
        let fills = trader.on_minute_bars(&mut state, &bars);
        assert_eq!(fills.len(), 1, "{fills:?}");
        let p = PaperParams::default();
        let price = 95.0 * (1.0 + p.slippage);
        assert_eq!(fills[0].price, price);
        assert!((fills[0].fee - price * p.taker_fee).abs() < 1e-12);
        assert!(state.placed_at.get("A").is_none_or(|&p| p != 95.0));
    }

    #[test]
    fn a_late_plan_never_fills_on_bars_from_before_it_was_made() {
        let cfg: StrategyConfig =
            serde_json::from_str(include_str!("../../../configs/example_short_ladder.json"))
                .unwrap();
        let mut trader = PaperTrader::new(cfg, PaperParams::default());
        trader.prices.insert("A".into(), 100.0);
        let mut state = short_with_take_profit();
        let t = 10 * HOUR_MS;
        trader.last_bar.insert("A".into(), t - HOUR_MS);
        let placed = t + 40 * MINUTE_MS;
        trader.on_hour(&mut state, t, &BTreeMap::new(), placed, t);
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
            serde_json::from_str(include_str!("../../../configs/example_short_ladder.json"))
                .unwrap();
        let mut trader = PaperTrader::new(cfg, PaperParams::default());
        let mut state = PaperState::new(1000.0, 0);
        let prices = BTreeMap::from([("A".to_string(), 100.0), ("B".to_string(), 100.0)]);
        trader.prices = prices.clone();
        let p = PaperParams::default();
        let mut broker = PaperBroker {
            state: &mut state,
            params: &p,
            prices: &prices,
            min_qty: &BTreeMap::new(),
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
            serde_json::from_str(include_str!("../../../configs/example_short_ladder.json"))
                .unwrap();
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

    #[test]
    fn every_minute_entries_fill_at_the_close_and_pullbacks_wait() {
        let cfg: StrategyConfig =
            serde_json::from_str(include_str!("../../../configs/example_long_grid.json")).unwrap();
        let mut trader = PaperTrader::new(cfg, PaperParams::default());
        let inst = |s: &str, min: f64| Instrument {
            symbol: s.into(),
            listed_ms: 0,
            min_qty: min,
            qty_step: min,
            margin_tiers: Vec::new(),
        };
        trader.set_instruments(vec![inst("DOGEUSDT", 1.0), inst("HYPEUSDT", 0.01)]);
        for s in ["DOGEUSDT", "HYPEUSDT"] {
            trader.on_hour_bar(s, &bar(0, 100.0, 100.0));
            trader.on_hour_bar(s, &bar(HOUR_MS, 100.0, 100.0));
        }
        let mut state = PaperState::new(300.0, 0);
        assert!(trader.watched(&state).contains("HYPEUSDT"));
        let t = 2 * HOUR_MS;
        let bars = BTreeMap::from([
            ("DOGEUSDT".to_string(), vec![bar(t, 101.0, 99.0)]),
            (
                "HYPEUSDT".to_string(),
                vec![bar(t, 101.0, 100.0), bar(t + MINUTE_MS, 100.0, 98.0)],
            ),
        ]);
        let fills = trader.on_minute_bars(&mut state, &bars);
        let got: Vec<(&str, Ms, f64, f64)> = fills
            .iter()
            .map(|f| (f.symbol.as_str(), f.ts, f.price, f.qty))
            .collect();
        // DOGE: 0.6 USDT rounds to 0, raised to its 1-unit minimum. HYPE waits
        // for a pullback of 1.2% under its high of 101: the first minute's low
        // of 100 is not one, the second's low of 98 passes 99.788 and enters
        // there.
        assert_eq!(
            got,
            vec![
                ("DOGEUSDT", t + MINUTE_MS, 100.0, 1.0),
                ("HYPEUSDT", t + 2 * MINUTE_MS, 101.0 * 0.988, 0.01),
            ]
        );
        for s in ["DOGEUSDT", "HYPEUSDT"] {
            let reasons: Vec<Reason> = state
                .resting
                .iter()
                .filter(|o| o.symbol == s)
                .map(|o| o.reason)
                .collect();
            // The take-profit and the whole grid, legs 2 to 60.
            assert_eq!(reasons[0], Reason::TakeProfit, "{s}");
            assert_eq!(reasons[1..], [Reason::Add; 59], "{s}");
        }
    }

    #[test]
    fn a_restart_reloads_the_bars_and_a_signal_opens_after_an_unmatched_minute() {
        let cfg = StrategyConfig::from_json(
            &serde_json::json!({
                "version": 1, "name": "t", "side": "long",
                "features": {}, "universe": { "include": ["A"] }, "score": { "terms": [] },
                "intraday": { "bar_minutes": 1 },
                "entry": { "top_n": 1, "every_minute": true, "signals": [
                    { "signal": { "kind": "from_high", "bars": 30 }, "max": -0.05 }
                ] },
                "ladder": { "initial": { "quote": 95.0 }, "max_legs": 1 },
                "exit": { "take_profit": 0.05 }, "risk": { "max_positions": 1 }
            })
            .to_string(),
        )
        .unwrap();
        let mut trader = PaperTrader::new(cfg, params());
        trader.set_instruments(vec![Instrument {
            symbol: "A".into(),
            listed_ms: 0,
            min_qty: 0.0,
            qty_step: 0.0,
            margin_tiers: Vec::new(),
        }]);
        let t = 2 * HOUR_MS;
        let minutes = |from: Ms, n: i64, price: f64| {
            let bars: Vec<Candle> = (0..n)
                .map(|i| bar(from + i * MINUTE_MS, price, price))
                .collect();
            BTreeMap::from([("A".to_string(), bars)])
        };
        let mut state = PaperState::new(1000.0, 0);
        let (from, _) = trader.missing_closes(&state, t).unwrap();
        assert_eq!(from, t - 30 * MINUTE_MS);
        trader.fill_closes(&mut state, t, &minutes(from, 30, 100.0));
        assert_eq!(trader.missing_closes(&state, t), None);

        // The highs are not in the saved state: a restart loads them again.
        let saved = serde_json::to_string(&state).unwrap();
        let mut state: PaperState = serde_json::from_str(&saved).unwrap();
        assert!(trader.missing_closes(&state, t).is_some());
        trader.fill_closes(&mut state, t, &minutes(from, 30, 100.0));

        // The hour's plan rests three minutes late. The signal still opens at
        // the close of its own minute, and the take-profit waits to rest.
        let placed = t + 3 * MINUTE_MS;
        state.resting_since_ms = placed;
        let fills = trader.on_minute_bars(&mut state, &minutes(t, 1, 95.0));
        assert_eq!(fills.len(), 1);
        assert_eq!(
            (fills[0].reason, fills[0].ts),
            (Reason::Entry, t + MINUTE_MS)
        );
        assert_eq!(state.resting_since_ms, placed);
        let early = trader.on_minute_bars(&mut state, &minutes(t + MINUTE_MS, 2, 100.0));
        assert!(early.is_empty(), "{early:?}");
        assert_eq!(trader.missing_closes(&state, placed), None);
        let fills = trader.on_minute_bars(&mut state, &minutes(placed, 1, 100.0));
        assert_eq!((fills[0].reason, fills[0].ts), (Reason::TakeProfit, placed));
    }

    #[test]
    fn a_take_profit_planned_by_an_add_rests_from_the_add_over_the_hour() {
        let cfg = StrategyConfig::from_json(
            &serde_json::json!({
                "version": 1, "name": "t", "side": "short",
                "features": { "rise": { "kind": "rise_from_low", "hours": 2 } },
                "universe": {},
                "score": { "terms": [ { "feature": "rise", "weight": 1.0 } ] },
                "entry": { "top_n": 1 },
                "ladder": {
                    "initial": { "quote": 100.0 },
                    "legs": [ { "distance": 0.10, "from": "avg_price", "qty_mult": 1.0 } ],
                    "max_legs": 2
                },
                "exit": { "take_profit": 0.05 },
                "risk": { "max_positions": 1 }
            })
            .to_string(),
        )
        .unwrap();
        let mut trader = PaperTrader::new(cfg, PaperParams::default());
        let prices = BTreeMap::from([("A".to_string(), 100.0)]);
        trader.prices = prices.clone();
        let mut state = short_with_take_profit();
        trader.replan(&mut state, 0, &prices);
        let candle = |ts: Ms, high: f64, low: f64, close: f64| Candle {
            ts,
            open: 100.0,
            high,
            low,
            close,
            turnover: 1.0,
        };
        // The hour's last minute adds at 110 and closes at 99, under the new
        // take-profit at 99.75: none in that minute, and its orders rest from
        // 110 into the next hour.
        let last = HOUR_MS - MINUTE_MS;
        let bars = BTreeMap::from([("A".to_string(), vec![candle(last, 110.5, 99.0, 99.0)])]);
        let fills = trader.on_minute_bars(&mut state, &bars);
        assert_eq!(fills.len(), 1, "{fills:?}");
        let add = fills[0].price;
        assert_eq!(fills[0].reason, Reason::Add);
        assert!((add - 110.0).abs() < 1e-9);
        assert_eq!(state.placed_at["A"], add);
        trader.last_bar.insert("A".into(), 0);
        let at_hour = trader.on_hour(
            &mut state,
            HOUR_MS,
            &BTreeMap::from([("A".into(), 99.0)]),
            HOUR_MS,
            HOUR_MS,
        );
        assert!(at_hour.is_empty(), "{at_hour:?}");
        assert_eq!(state.placed_at["A"], add);
        let bars = BTreeMap::from([("A".to_string(), vec![candle(HOUR_MS, 99.0, 99.0, 99.0)])]);
        let fills = trader.on_minute_bars(&mut state, &bars);
        assert_eq!(fills.len(), 1, "{fills:?}");
        let f = &fills[0];
        assert_eq!(f.reason, Reason::TakeProfit);
        assert!((f.price - 99.75).abs() < 1e-9, "at its level, not at 99");
        assert!((f.fee - f.qty * f.price * PaperParams::default().maker_fee).abs() < 1e-12);
    }

    #[test]
    fn bars_from_before_a_late_hourly_fill_do_not_touch_its_position() {
        let cfg: StrategyConfig =
            serde_json::from_str(include_str!("../../../configs/example_short_ladder.json"))
                .unwrap();
        let mut trader = PaperTrader::new(cfg, PaperParams::default());
        trader.prices.insert("A".into(), 100.0);
        let mut state = short_with_take_profit();
        // Filled 90 s into the hour; the bar before it runs through the stop
        // and the target.
        let p = state.account.positions.get_mut("A").unwrap();
        (p.opened_ms, p.last_fill_ms) = (MINUTE_MS + 30_000, MINUTE_MS + 30_000);
        state.resting_since_ms = 2 * MINUTE_MS;
        let before = state.account.positions["A"].clone();
        let bars = BTreeMap::from([(
            "A".to_string(),
            vec![bar(0, 170.0, 150.0), bar(MINUTE_MS, 170.0, 50.0)],
        )]);
        assert!(trader.on_minute_bars(&mut state, &bars).is_empty());
        assert_eq!(state.account.positions["A"], before);
    }

    #[test]
    fn closes_are_rebuilt_then_a_band_entry_rests_and_exits_by_age() {
        let cfg = StrategyConfig::from_json(
            &serde_json::json!({
                "version": 1, "name": "t", "side": "long",
                "features": { "ret": { "kind": "return", "hours": 1 } },
                "universe": { "include": ["A"] },
                "score": { "terms": [ { "feature": "ret", "weight": 1.0 } ] },
                "intraday": { "bar_minutes": 15 },
                "entry": {
                    "top_n": 1, "every_minute": true,
                    "band": { "length": 2, "offset": -0.02 }
                },
                "ladder": { "initial": { "quote": 98.0 }, "max_legs": 1 },
                "exit": {
                    "take_profit": 0.05, "timed_step_minutes": 15,
                    "timed": [
                        { "after_minutes": 10, "target": { "ma": { "length": 2, "offset": 0.0 } } }
                    ]
                },
                "risk": { "max_positions": 1 }
            })
            .to_string(),
        )
        .unwrap();
        let mut trader = PaperTrader::new(cfg, params());
        trader.set_instruments(vec![Instrument {
            symbol: "A".into(),
            listed_ms: 0,
            min_qty: 0.0,
            qty_step: 0.0,
            margin_tiers: Vec::new(),
        }]);
        trader.on_hour_bar("A", &bar(0, 100.0, 100.0));
        trader.on_hour_bar("A", &bar(HOUR_MS, 100.0, 100.0));
        let mut state = PaperState::new(1000.0, 0);
        let t = 2 * HOUR_MS;
        let minutes = |from: Ms, n: i64, high: f64, low: f64| {
            let bars = (0..n)
                .map(|i| bar(from + i * MINUTE_MS, high, low))
                .collect();
            BTreeMap::from([("A".to_string(), bars)])
        };

        let (from, symbols) = trader.missing_closes(&state, t).unwrap();
        assert_eq!(from, t - 45 * MINUTE_MS);
        assert_eq!(symbols, BTreeSet::from(["A".to_string()]));
        trader.fill_closes(&mut state, t, &minutes(from, 45, 100.0, 100.0));
        assert_eq!(trader.missing_closes(&state, t), None);

        // An hourly step made late has no say on a band entry.
        let late = t + 41 * MINUTE_MS;
        let tickers = BTreeMap::from([("A".to_string(), 97.0)]);
        assert!(trader.on_hour(&mut state, t, &tickers, t, late).is_empty());
        state.resting_since_ms = t;

        // The band at 98 fills there as maker, without slippage.
        let fills = trader.on_minute_bars(&mut state, &minutes(t, 1, 100.0, 97.0));
        assert_eq!(fills.len(), 1);
        assert_eq!((fills[0].price, fills[0].ts), (98.0, t + MINUTE_MS));
        assert!((fills[0].fee - 98.0 * trader.params.maker_fee).abs() < 1e-9);
        let resting = |s: &PaperState| s.resting.iter().map(|o| o.kind).collect::<Vec<_>>();
        let tp = 98.0 * 1.05;
        assert_eq!(resting(&state), vec![OrderKind::Limit { price: tp }]);

        // At the 15-minute mark the closing limit moves to the average.
        let next = t + MINUTE_MS;
        trader.on_minute_bars(&mut state, &minutes(next, 13, 99.0, 99.0));
        assert_eq!(resting(&state), vec![OrderKind::Limit { price: tp }]);
        trader.on_minute_bars(&mut state, &minutes(t + 14 * MINUTE_MS, 1, 99.0, 99.0));
        assert_eq!(resting(&state), vec![OrderKind::Limit { price: 99.5 }]);

        // Lost closes leave no exit; loading them puts it back.
        let at = t + 15 * MINUTE_MS;
        let closes = std::mem::take(&mut state.account.closes);
        let prices = trader.prices.clone();
        trader.replan(&mut state, at, &prices);
        assert_eq!(resting(&state), vec![]);
        let (from, _) = trader.missing_closes(&state, at).unwrap();
        let mut bars = minutes(from, 30, 100.0, 100.0);
        bars.get_mut("A")
            .unwrap()
            .extend(minutes(t, 15, 99.0, 99.0).remove("A").unwrap());
        trader.prices.insert("A".into(), 105.0);
        trader.fill_closes(&mut state, at, &bars);
        assert_eq!(state.placed_at["A"], 99.0);
        assert_eq!(state.account.closes, closes);
        assert_eq!(resting(&state), vec![OrderKind::Limit { price: 99.5 }]);
        let fills = trader.on_minute_bars(&mut state, &minutes(t + 15 * MINUTE_MS, 1, 100.0, 99.0));
        assert_eq!(
            (fills[0].price, fills[0].reason),
            (99.5, Reason::TakeProfit)
        );
    }

    fn spike_trader() -> PaperTrader {
        let v = serde_json::json!({
            "version": 1, "name": "t", "side": "short",
            "features": {}, "universe": {}, "score": { "terms": [] },
            "entry": { "top_n": 1, "spike": {
                "rise": 0.12, "window_seconds": 540, "check_seconds": 2, "delay_seconds": 4,
                "min_circulating_ratio": 0.7 } },
            "ladder": { "initial": { "balance_fraction": 0.15 }, "max_legs": 1 },
            "exit": { "scale_out": { "step": 0.025, "parts": 2, "readd": 0.015 } },
            "risk": { "max_positions": 6 }
        });
        let cfg = StrategyConfig::from_json(&v.to_string()).unwrap();
        let mut t = PaperTrader::new(cfg, PaperParams::default());
        t.set_instruments(
            ["A", "B"]
                .iter()
                .map(|s| Instrument {
                    symbol: s.to_string(),
                    listed_ms: 0,
                    min_qty: 0.0,
                    qty_step: 0.0,
                    margin_tiers: Vec::new(),
                })
                .collect(),
        );
        let facts = SymbolFacts {
            circ_ratio: Some(0.9),
            ..SymbolFacts::default()
        };
        t.desk.facts = BTreeMap::from([("A".to_string(), facts)]);
        t
    }

    fn snapshot(a: f64, b: f64) -> BTreeMap<String, Ticker> {
        let t = |price| Ticker {
            price,
            bid: Some(price * 0.999),
            ask: Some(price * 1.001),
            ..Ticker::default()
        };
        BTreeMap::from([
            ("A".to_string(), t(a)),
            ("B".to_string(), t(b)),
            ("UNLISTED".to_string(), t(1.0)),
        ])
    }

    #[test]
    fn a_jump_far_above_the_run_up_low_is_refused() {
        let mut t = spike_trader();
        if let Some(s) = t.cfg.entry.spike.as_mut() {
            s.max_runup = Some(engine_core::domain::strategy::MaxRunup {
                days: 14.0,
                limit: 0.6,
            });
        }
        t.desk.runup.add_hour("A", -HOUR_MS, 0.5);
        let mut state = PaperState::new(100.0, 0);
        let mut now = 0;
        while now <= 600_000 {
            t.on_tickers(&mut state, &snapshot(1.0, 1.0), now, now);
            now += 3_000;
        }
        t.on_tickers(&mut state, &snapshot(1.2, 1.2), now, now);
        let a = t.desk.log.iter().find(|e| e.symbol == "A").unwrap();
        assert_eq!((a.refused, a.runup_low), (Some("runup"), Some(0.5)));
    }

    fn turnover_table(asof: &str, a: Option<f64>) -> TurnoverTable {
        TurnoverTable {
            asof: asof.into(),
            asof_ms: 0,
            symbols: BTreeMap::from([("A".to_string(), Turnover { t14: a })]),
        }
    }

    fn set_floor(t: &mut PaperTrader, floor: f64) {
        if let Some(s) = t.cfg.entry.spike.as_mut() {
            s.min_turnover_14d = Some(floor);
        }
    }

    #[test]
    fn a_turnover_floor_refuses_a_trigger_and_every_trigger_logs_the_table() {
        let other = TurnoverTable {
            symbols: BTreeMap::new(),
            ..turnover_table("d1", None)
        };
        for (table, refused_under_floor) in [
            (None, true),
            (Some(other), true),
            (Some(turnover_table("d1", None)), true),
            (Some(turnover_table("d1", Some(49.0))), true),
            (Some(turnover_table("d1", Some(50.0))), false),
            (Some(turnover_table("d1", Some(51.0))), false),
        ] {
            for floor in [false, true] {
                let mut t = spike_trader();
                if floor {
                    set_floor(&mut t, 50.0);
                }
                t.desk.turnover = table.clone();
                let mut state = PaperState::new(100.0, 0);
                let mut now = 0;
                while now <= 600_000 {
                    t.on_tickers(&mut state, &snapshot(1.0, 1.0), now, now);
                    now += 3_000;
                }
                t.on_tickers(&mut state, &snapshot(1.2, 1.0), now, now);
                let e = t.desk.log.iter().find(|e| e.kind == "trigger").unwrap();
                let refused = floor && refused_under_floor;
                assert_eq!(e.refused, refused.then_some("turnover"));
                let v = serde_json::to_value(e).unwrap();
                let t14 = table.as_ref().and_then(|x| x.t14("A"));
                let asof = table.as_ref().map(|x| x.asof.clone());
                assert_eq!(v.get("turnover_14d"), Some(&serde_json::json!(t14)));
                assert_eq!(v.get("turnover_asof"), Some(&serde_json::json!(asof)));
                t.on_tickers(&mut state, &snapshot(1.25, 1.0), now + 3_000, now + 3_000);
                let fills = t.on_tickers(&mut state, &snapshot(1.3, 1.0), now + 6_000, now + 6_000);
                assert_eq!(fills.is_empty(), refused);
                if let Some(due) = t.desk.log.iter().find(|e| e.kind == "due") {
                    let v = serde_json::to_value(due).unwrap();
                    assert!(v.get("turnover_14d").is_none() && v.get("turnover_asof").is_none());
                }
            }
        }
    }

    #[test]
    fn a_floor_refuses_at_once_with_no_delay() {
        for (t14, opens) in [(49.0, false), (50.0, true)] {
            let mut t = spike_trader();
            set_floor(&mut t, 50.0);
            if let Some(s) = t.cfg.entry.spike.as_mut() {
                s.delay_seconds = 0;
            }
            t.desk.turnover = Some(turnover_table("d1", Some(t14)));
            let mut state = PaperState::new(100.0, 0);
            let mut now = 0;
            while now <= 600_000 {
                t.on_tickers(&mut state, &snapshot(1.0, 1.0), now, now);
                now += 3_000;
            }
            let fills = t.on_tickers(&mut state, &snapshot(1.2, 1.0), now, now);
            assert_eq!(!fills.is_empty(), opens);
        }
    }

    #[test]
    fn a_table_reloaded_before_the_due_time_refuses_the_entry() {
        let mut t = spike_trader();
        set_floor(&mut t, 50.0);
        t.desk.turnover = Some(turnover_table("d1", Some(60.0)));
        let mut state = PaperState::new(100.0, 0);
        let mut now = 0;
        while now <= 600_000 {
            t.on_tickers(&mut state, &snapshot(1.0, 1.0), now, now);
            now += 3_000;
        }
        t.on_tickers(&mut state, &snapshot(1.2, 1.0), now, now);
        assert_eq!(t.desk.pending.len(), 1);
        t.desk.turnover = Some(turnover_table("d2", Some(40.0)));
        t.on_tickers(&mut state, &snapshot(1.25, 1.0), now + 3_000, now + 3_000);
        let fills = t.on_tickers(&mut state, &snapshot(1.3, 1.0), now + 6_000, now + 6_000);
        assert!(fills.is_empty());
        let due = t.desk.log.iter().find(|e| e.kind == "due").unwrap();
        assert_eq!((due.refused, due.opened), (Some("turnover"), Some(false)));
    }

    #[test]
    fn a_floor_refuses_a_release_and_leaves_a_held_position_its_exits() {
        for t14 in [None, Some(40.0), Some(60.0)] {
            let mut t = release_trader();
            set_floor(&mut t, 50.0);
            t.desk.turnover = Some(turnover_table("d1", Some(60.0)));
            let mut state = PaperState::new(100.0, 0);
            defer_a(&mut t, &mut state);
            assert!(state.deferred.contains_key("A"));
            t.desk.turnover = Some(turnover_table("d2", t14));
            let rows = BTreeMap::from([("A".to_string(), vec![(HOUR_MS, 0.0)])]);
            let now = HOUR_MS + MINUTE_MS;
            let fills = t.on_deferred(&mut state, &guarded_quotes(1.1), &rows, now);
            let opens = t14 == Some(60.0);
            assert_eq!(!fills.is_empty(), opens);
            let e = t.desk.log.last().unwrap();
            assert_eq!(
                (e.kind, e.refused),
                ("release", (!opens).then_some("turnover"))
            );
            if opens {
                // The table gone, the position's take-profit still fills.
                t.desk.turnover = None;
                let bars =
                    BTreeMap::from([("A".to_string(), vec![bar(now + MINUTE_MS, 1.1, 0.9)])]);
                let fills = t.on_minute_bars(&mut state, &bars);
                assert!(fills.iter().any(|f| f.reason != Reason::Entry));
            }
        }
    }

    #[test]
    fn a_jump_on_a_symbol_scheduled_to_delist_is_refused_when_due() {
        let mut t = spike_trader();
        let a = t.desk.facts["A"].clone();
        t.desk.facts.insert("B".to_string(), a);
        t.delisting.insert("A".to_string(), 10 * HOUR_MS);
        let mut state = PaperState::new(100.0, 0);
        let mut now = 0;
        while now <= 600_000 {
            t.on_tickers(&mut state, &snapshot(1.0, 1.0), now, now);
            now += 3_000;
        }
        t.on_tickers(&mut state, &snapshot(1.2, 1.2), now, now);
        t.on_tickers(&mut state, &snapshot(1.25, 1.25), now + 3_000, now + 3_000);
        let fills = t.on_tickers(&mut state, &snapshot(1.3, 1.3), now + 6_000, now + 6_000);
        assert!(fills.iter().all(|f| f.symbol != "A"));
        assert!(
            fills
                .iter()
                .any(|f| f.symbol == "B" && f.reason == Reason::Entry)
        );
        let due: Vec<(&str, Option<&str>, Option<bool>)> = t
            .desk
            .log
            .iter()
            .filter(|e| e.kind == "due")
            .map(|e| (e.symbol.as_str(), e.refused, e.opened))
            .collect();
        assert_eq!(
            due,
            vec![
                ("A", Some("delisting"), Some(false)),
                ("B", None, Some(true))
            ]
        );
    }

    #[test]
    fn hour_bars_read_after_a_trigger_refuse_it_when_due() {
        let mut t = spike_trader();
        if let Some(s) = t.cfg.entry.spike.as_mut() {
            s.max_runup = Some(engine_core::domain::strategy::MaxRunup {
                days: 14.0,
                limit: 0.6,
            });
        }
        let mut state = PaperState::new(100.0, 0);
        let mut now = 0;
        while now <= 600_000 {
            t.on_tickers(&mut state, &snapshot(1.0, 1.0), now, now);
            now += 3_000;
        }
        t.on_tickers(&mut state, &snapshot(1.2, 1.2), now, now);
        let a = t.desk.log.iter().find(|e| e.symbol == "A").unwrap();
        assert_eq!(
            (a.refused, a.runup_low, a.runup_hours),
            (None, Some(1.0), Some(false))
        );
        t.desk.runup.add_hour("A", -HOUR_MS, 0.5);
        t.desk.runup.mark_hours("A");
        t.on_tickers(&mut state, &snapshot(1.25, 1.25), now + 3_000, now + 3_000);
        let fills = t.on_tickers(&mut state, &snapshot(1.3, 1.3), now + 6_000, now + 6_000);
        assert!(fills.is_empty());
        let due = t.desk.log.iter().find(|e| e.kind == "due").unwrap();
        assert_eq!(
            (due.refused, due.runup_low, due.opened),
            (Some("runup"), Some(0.5), Some(false))
        );
    }

    #[test]
    fn a_stop_touch_and_a_time_limit_are_logged_once_with_the_quotes() {
        let mut t = spike_trader();
        t.cfg.exit.stop_loss = Some(1.0);
        t.cfg.exit.max_hold_hours = Some(1.0);
        let mut state = PaperState::new(100.0, 0);
        state.account.apply_fill(
            "A",
            &engine_core::domain::account::Execution {
                side: Side::Short,
                order_side: OrderSide::Sell,
                qty: 10.0,
                price: 1.0,
                fee: 0.0,
                ts: 0,
            },
        );
        state.resting.push(Order {
            symbol: "A".into(),
            side: Side::Short,
            order_side: OrderSide::Buy,
            qty: 10.0,
            kind: OrderKind::Stop { trigger: 2.0 },
            reduce_only: true,
            reason: Reason::StopLoss,
        });
        let at = |px: f64| {
            BTreeMap::from([(
                "A".to_string(),
                Ticker {
                    price: px,
                    bid: Some(px - 0.01),
                    ask: Some(px + 0.01),
                    ..Ticker::default()
                },
            )])
        };
        t.log_exit_quotes(&state, &at(1.9), 1_000);
        t.log_exit_quotes(&state, &at(2.1), 4_000);
        t.log_exit_quotes(&state, &at(2.2), 7_000);
        t.log_exit_quotes(&state, &at(2.2), HOUR_MS);
        state.account.positions.clear();
        t.log_exit_quotes(&state, &at(2.2), HOUR_MS + 3_000);
        assert!(t.exit_seen.is_empty(), "a flat symbol's entries go");
        state.account.apply_fill(
            "A",
            &engine_core::domain::account::Execution {
                side: Side::Short,
                order_side: OrderSide::Sell,
                qty: 10.0,
                price: 1.0,
                fee: 0.0,
                ts: HOUR_MS + 6_000,
            },
        );
        t.log_exit_quotes(&state, &at(2.2), HOUR_MS + 9_000);
        let log: Vec<(&str, Ms, Option<f64>, Option<f64>)> = t
            .desk
            .log
            .iter()
            .map(|e| (e.kind, e.ts, e.stop, e.bid))
            .collect();
        assert_eq!(
            log,
            vec![
                ("stop", 4_000, Some(2.0), Some(2.1 - 0.01)),
                ("time_limit", HOUR_MS, None, Some(2.2 - 0.01)),
                ("stop", HOUR_MS + 9_000, Some(2.0), Some(2.2 - 0.01)),
            ]
        );
    }

    #[test]
    fn a_squeeze_guard_refuses_a_jump_far_under_its_index_and_every_trigger_logs_it() {
        let quotes = |price: f64| {
            BTreeMap::from([(
                "A".to_string(),
                Ticker {
                    price,
                    index: Some(1.3),
                    open_interest: Some(1000.0 * price),
                    ..Ticker::default()
                },
            )])
        };
        for guarded in [false, true] {
            let mut t = spike_trader();
            if let Some(s) = t.cfg.entry.spike.as_mut() {
                s.squeeze_guard = guarded.then_some(engine_core::domain::strategy::SqueezeGuard {
                    max_index_discount: 0.05,
                    index: SqueezeIndex::BeforeMinute,
                    min_oi_rise_30m: None,
                    release: None,
                });
            }
            let mut state = PaperState::new(100.0, 0);
            let mut now = 0;
            while now <= 600_000 {
                t.on_tickers(&mut state, &quotes(1.0), now, now);
                now += 3_000;
            }
            t.on_tickers(&mut state, &quotes(1.2), now, now);
            let e = t.desk.log.iter().find(|e| e.kind == "trigger").unwrap();
            assert!((e.index_discount.unwrap() - (1.2 / 1.3 - 1.0)).abs() < 1e-12);
            // Ten minutes in, there is no boundary 30 minutes back yet.
            assert_eq!(e.oi_rise_30m, None);
            assert!((e.oi_rise_5m_now.unwrap() - 0.2).abs() < 1e-12);
            assert_eq!(e.squeeze_flagged, guarded.then_some(true));
            assert_eq!(e.refused, guarded.then_some("squeeze"));
            t.on_tickers(&mut state, &quotes(1.25), now + 3_000, now + 3_000);
            let fills = t.on_tickers(&mut state, &quotes(1.3), now + 6_000, now + 6_000);
            assert_eq!(fills.len(), usize::from(!guarded));
        }
    }

    fn release_trader() -> PaperTrader {
        let mut t = spike_trader();
        if let Some(s) = t.cfg.entry.spike.as_mut() {
            s.squeeze_guard = Some(engine_core::domain::strategy::SqueezeGuard {
                max_index_discount: 0.05,
                index: SqueezeIndex::BeforeMinute,
                min_oi_rise_30m: None,
                release: Some(engine_core::domain::strategy::SqueezeRelease {
                    min_funding: -0.0005,
                    max_wait_hours: 24.0,
                }),
            });
        }
        t
    }

    fn guarded_quotes(price: f64) -> BTreeMap<String, Ticker> {
        BTreeMap::from([(
            "A".to_string(),
            Ticker {
                price,
                index: Some(1.3),
                open_interest: Some(1000.0),
                ..Ticker::default()
            },
        )])
    }

    /// Ten minutes of quiet snapshots, then a jump the guard flags; returns
    /// the trigger's time.
    fn defer_a(t: &mut PaperTrader, state: &mut PaperState) -> Ms {
        let mut now = 0;
        while now <= 600_000 {
            t.on_tickers(state, &guarded_quotes(1.0), now, now);
            now += 3_000;
        }
        t.on_tickers(state, &guarded_quotes(1.2), now, now);
        t.on_tickers(state, &guarded_quotes(1.25), now + 3_000, now + 3_000);
        t.on_tickers(state, &guarded_quotes(1.3), now + 6_000, now + 6_000);
        now
    }

    #[test]
    fn a_released_jump_opens_at_the_first_settlement_back_at_the_rate() {
        let mut t = release_trader();
        let mut state = PaperState::new(100.0, 0);
        let t0 = defer_a(&mut t, &mut state);
        let kinds: Vec<(&str, Option<&str>)> =
            t.desk.log.iter().map(|e| (e.kind, e.refused)).collect();
        assert_eq!(kinds, vec![("trigger", Some("squeeze")), ("defer", None)]);
        assert!(state.account.positions.is_empty());
        let d = state.deferred["A"].clone();
        assert_eq!((d.ts, d.price), (t0, 1.2));
        // Nothing to read before a minute past the next hour.
        assert!(t.deferred_reads(&mut state, t0 + 10_000).is_empty());
        let h = HOUR_MS;
        assert_eq!(
            t.deferred_reads(&mut state, h + MINUTE_MS),
            vec![("A".to_string(), t0)]
        );
        assert!(
            t.deferred_reads(&mut state, h + MINUTE_MS + 1).is_empty(),
            "once per read time"
        );
        // A negative settlement keeps it waiting.
        let q = guarded_quotes(1.1);
        let rows = BTreeMap::from([("A".to_string(), vec![(h, -0.002)])]);
        assert!(
            t.on_deferred(&mut state, &q, &rows, h + MINUTE_MS)
                .is_empty()
        );
        assert!(state.deferred.contains_key("A"));
        // The next is back at the rate; it was published late and read 30
        // minutes after it.
        let rows = BTreeMap::from([("A".to_string(), vec![(h, -0.002), (2 * h, -0.0001)])]);
        let now = 2 * h + 30 * MINUTE_MS;
        let fills = t.on_deferred(&mut state, &q, &rows, now);
        assert!(
            fills
                .iter()
                .any(|f| f.symbol == "A" && f.reason == Reason::Entry && f.ts == now)
        );
        assert!(state.deferred.is_empty());
        assert!(state.released.contains("A"));
        let e = t.desk.log.last().unwrap();
        assert_eq!(
            (e.kind, e.opened, e.refused, e.late),
            ("release", Some(true), None, Some(false))
        );
        assert_eq!(
            (e.deferred_ts, e.settlement_ts, e.funding_rate),
            (Some(t0), Some(2 * h), Some(-0.0001))
        );
        assert_eq!(e.lag_seconds, Some(1800.0));
        assert!((e.since_deferred.unwrap() - (1.1 / 1.2 - 1.0)).abs() < 1e-12);
    }

    #[test]
    fn a_deferred_jump_is_dropped_without_a_second_try_and_one_waits_per_symbol() {
        let mut t = release_trader();
        let mut state = PaperState::new(100.0, 0);
        let t0 = defer_a(&mut t, &mut state);
        // A second flagged jump of the same symbol changes nothing.
        t.desk.flagged.push(crate::spike_desk::Flagged {
            symbol: "A".into(),
            ts: t0 + 60_000,
            price: 2.0,
            read: engine_core::domain::spike::SqueezeRead::default(),
        });
        t.defer(&mut state, &guarded_quotes(2.0), t0 + 60_000);
        assert_eq!(state.deferred["A"].ts, t0);
        assert_eq!(t.desk.log.iter().filter(|e| e.kind == "defer").count(), 1);
        // At the release the symbol is held: dropped.
        state.account.apply_fill(
            "A",
            &Execution {
                side: Side::Short,
                order_side: OrderSide::Sell,
                qty: 1.0,
                price: 1.0,
                fee: 0.0,
                ts: t0 + 1_000,
            },
        );
        let h = HOUR_MS;
        let rows = BTreeMap::from([("A".to_string(), vec![(h, 0.0001)])]);
        let fills = t.on_deferred(&mut state, &guarded_quotes(1.1), &rows, h + MINUTE_MS);
        assert!(fills.is_empty());
        let e = t.desk.log.last().unwrap();
        assert_eq!(
            (e.kind, e.opened, e.refused),
            ("release", Some(false), Some("held"))
        );
        assert!(state.deferred.is_empty());
        // A later settlement finds nothing deferred.
        state.account.positions.clear();
        let rows = BTreeMap::from([("A".to_string(), vec![(h, 0.0001), (2 * h, 0.0001)])]);
        assert!(
            t.on_deferred(&mut state, &guarded_quotes(1.1), &rows, 2 * h + MINUTE_MS)
                .is_empty()
        );
        assert_eq!(t.desk.log.iter().filter(|e| e.kind == "release").count(), 1);
    }

    #[test]
    fn a_release_without_the_symbols_hour_bars_is_dropped_under_max_runup() {
        for hours in [false, true] {
            let mut t = release_trader();
            if let Some(s) = t.cfg.entry.spike.as_mut() {
                s.max_runup = Some(engine_core::domain::strategy::MaxRunup {
                    days: 1.0,
                    limit: 0.5,
                });
            }
            let mut state = PaperState::new(100.0, 0);
            defer_a(&mut t, &mut state);
            assert!(state.deferred.contains_key("A"));
            if hours {
                t.desk.runup.mark_hours("A");
            }
            let h = HOUR_MS;
            let rows = BTreeMap::from([("A".to_string(), vec![(h, 0.0)])]);
            let fills = t.on_deferred(&mut state, &guarded_quotes(1.1), &rows, h + MINUTE_MS);
            let e = t.desk.log.last().unwrap();
            assert_eq!(
                (e.kind, e.runup_hours, e.positions),
                ("release", Some(hours), Some(0))
            );
            assert_eq!(e.refused, (!hours).then_some("runup_unknown"));
            assert_eq!(fills.is_empty(), !hours);
        }
    }

    #[test]
    fn a_release_on_a_symbol_scheduled_to_delist_is_refused() {
        let mut t = release_trader();
        let mut state = PaperState::new(100.0, 0);
        defer_a(&mut t, &mut state);
        t.delisting.insert("A".to_string(), 10 * HOUR_MS);
        let rows = BTreeMap::from([("A".to_string(), vec![(HOUR_MS, -0.0001)])]);
        let fills = t.on_deferred(&mut state, &guarded_quotes(1.1), &rows, HOUR_MS + MINUTE_MS);
        assert!(fills.is_empty());
        assert!(state.deferred.is_empty(), "dropped, no second try");
        let e = t.desk.log.last().unwrap();
        assert_eq!(
            (e.kind, e.opened, e.refused),
            ("release", Some(false), Some("delisting"))
        );
    }

    #[test]
    fn a_deferred_jump_expires_after_its_wait() {
        let mut t = release_trader();
        let mut state = PaperState::new(100.0, 0);
        let t0 = defer_a(&mut t, &mut state);
        let end = t0 + 24 * HOUR_MS;
        let rows = BTreeMap::from([("A".to_string(), vec![(HOUR_MS, -0.01)])]);
        t.on_deferred(&mut state, &guarded_quotes(1.1), &rows, end - 1);
        assert!(state.deferred.contains_key("A"));
        // A settlement after the wait does not release it.
        let rows = BTreeMap::from([("A".to_string(), vec![(end + 1, 0.01)])]);
        t.on_deferred(&mut state, &guarded_quotes(1.1), &rows, end + 1);
        assert!(state.deferred.is_empty());
        let e = t.desk.log.last().unwrap();
        assert_eq!(
            (e.kind, e.deferred_ts, e.wait_hours),
            (
                "expire",
                Some(t0),
                Some((end + 1 - t0) as f64 / HOUR_MS as f64)
            )
        );
        // The reads stop at the end of the wait.
        let mut t = release_trader();
        let mut state = PaperState::new(100.0, 0);
        let t0 = defer_a(&mut t, &mut state);
        state.deferred.get_mut("A").unwrap().next_read = t0 + 24 * HOUR_MS - 10;
        t.deferred_reads(&mut state, t0 + 24 * HOUR_MS - 10);
        assert_eq!(state.deferred["A"].next_read, t0 + 24 * HOUR_MS);
    }

    #[test]
    fn deferred_jumps_survive_a_restart_and_a_release_missed_while_down_is_dropped() {
        let h = HOUR_MS;
        for (settled, late_ok) in [(9 * h + 30 * MINUTE_MS, true), (8 * h, false)] {
            let mut t = release_trader();
            let mut state = PaperState::new(100.0, 0);
            let t0 = defer_a(&mut t, &mut state);
            let saved = serde_json::to_string(&state).unwrap();
            let mut state: PaperState = serde_json::from_str(&saved).unwrap();
            assert_eq!(state.deferred["A"].ts, t0);
            // A new run, started at 10h.
            let mut t = release_trader();
            t.started_ms = 10 * h;
            let now = 10 * h + MINUTE_MS;
            assert_eq!(t.deferred_reads(&mut state, now).len(), 1);
            let rows = BTreeMap::from([("A".to_string(), vec![(settled, 0.0)])]);
            let fills = t.on_deferred(&mut state, &guarded_quotes(1.1), &rows, now);
            let e = t.desk.log.last().unwrap();
            assert_eq!((e.kind, e.late), ("release", Some(true)));
            assert_eq!(e.opened, Some(late_ok));
            assert_eq!(e.refused, (!late_ok).then_some("missed"));
            assert_eq!(fills.is_empty(), !late_ok);
        }
        // A state saved before the release existed reads with nothing deferred.
        let mut v = serde_json::to_value(PaperState::new(100.0, 0)).unwrap();
        v.as_object_mut().unwrap().remove("deferred");
        let s: PaperState = serde_json::from_value(v).unwrap();
        assert!(s.deferred.is_empty() && s.released.is_empty());
    }

    #[test]
    fn a_jump_missing_open_interest_at_its_trigger_is_judged_on_the_history_when_due() {
        let quotes = |price: f64| {
            BTreeMap::from([(
                "A".to_string(),
                Ticker {
                    price,
                    index: Some(1.3),
                    open_interest: Some(1000.0),
                    ..Ticker::default()
                },
            )])
        };
        let min = 60_000;
        // None: no history read; then rows at the boundary 30 minutes back,
        // at a neighbouring stamp only, and a zero.
        for rows in [
            None,
            Some(vec![(-20 * min, 900.0)]),
            Some(vec![(-25 * min, 900.0)]),
            Some(vec![(-20 * min, 0.0)]),
        ] {
            let mut t = spike_trader();
            if let Some(s) = t.cfg.entry.spike.as_mut() {
                s.squeeze_guard = Some(engine_core::domain::strategy::SqueezeGuard {
                    max_index_discount: 0.05,
                    index: SqueezeIndex::BeforeMinute,
                    min_oi_rise_30m: Some(0.1),
                    release: None,
                });
            }
            let mut state = PaperState::new(100.0, 0);
            let mut now = 0;
            while now <= 600_000 {
                t.on_tickers(&mut state, &quotes(1.0), now, now);
                now += 3_000;
            }
            t.on_tickers(&mut state, &quotes(1.2), now, now);
            let e = t.desk.log.iter().find(|e| e.kind == "trigger").unwrap();
            assert_eq!(
                (e.oi_rise_30m, e.squeeze_flagged, e.refused),
                (None, Some(false), None)
            );
            let asked = t.desk.ask_oi_history();
            assert_eq!(asked, vec![("A".to_string(), vec![-230 * min, -20 * min])]);
            assert!(t.desk.ask_oi_history().is_empty(), "asked once");
            t.desk.unask_oi_history("A");
            assert_eq!(
                t.desk.ask_oi_history(),
                asked,
                "a round left over asks again"
            );
            if let Some(r) = &rows {
                t.desk.squeeze.fill_oi("A", r);
            }
            t.on_tickers(&mut state, &quotes(1.25), now + 3_000, now + 3_000);
            let fills = t.on_tickers(&mut state, &quotes(1.3), now + 6_000, now + 6_000);
            let due = t.desk.log.iter().find(|e| e.kind == "due").unwrap();
            let exact = rows.as_ref().is_some_and(|r| r[0] == (-20 * min, 900.0));
            assert_eq!(fills.len(), usize::from(!exact));
            assert_eq!(due.squeeze_flagged, Some(exact));
            assert_eq!(due.refused, exact.then_some("squeeze"));
            if exact {
                assert!((due.oi_rise_30m.unwrap() - (1000.0 / 900.0 - 1.0)).abs() < 1e-12);
                assert_eq!(
                    serde_json::to_value(due.oi_source).unwrap(),
                    serde_json::json!({"at": "snapshots", "before_30m": "history"})
                );
            } else {
                assert_eq!(due.oi_rise_30m, None);
            }
        }
    }

    fn index_guard_trader(
        index: Option<SqueezeIndex>,
        min_oi_rise_30m: Option<f64>,
    ) -> PaperTrader {
        let mut t = spike_trader();
        if let Some(s) = t.cfg.entry.spike.as_mut() {
            s.squeeze_guard = index.map(|index| SqueezeGuard {
                max_index_discount: 0.05,
                index,
                min_oi_rise_30m,
                release: None,
            });
        }
        t
    }

    fn indexed_quotes(price: f64, index: f64) -> BTreeMap<String, Ticker> {
        BTreeMap::from([(
            "A".to_string(),
            Ticker {
                price,
                index: Some(index),
                open_interest: Some(1000.0),
                ..Ticker::default()
            },
        )])
    }

    /// Ten minutes of quiet snapshots with the index at the price, then a
    /// jump to 1.2 in a snapshot whose own index is `index`; returns the
    /// trigger's time.
    fn jump_at_index(t: &mut PaperTrader, state: &mut PaperState, index: f64) -> Ms {
        let mut now = 0;
        while now <= 600_000 {
            t.on_tickers(state, &indexed_quotes(1.0, 1.0), now, now);
            now += 3_000;
        }
        t.on_tickers(state, &indexed_quotes(1.2, index), now, now);
        now
    }

    #[test]
    fn a_guard_on_the_snapshots_index_refuses_a_jump_only_that_index_flags() {
        for (index, name) in [
            (None, None),
            (Some(SqueezeIndex::BeforeMinute), Some("before_minute")),
            (Some(SqueezeIndex::Snapshot), Some("snapshot")),
        ] {
            let mut t = index_guard_trader(index, None);
            let mut state = PaperState::new(100.0, 0);
            let now = jump_at_index(&mut t, &mut state, 1.3);
            let flagged = index == Some(SqueezeIndex::Snapshot);
            let e = t.desk.log.iter().find(|e| e.kind == "trigger").unwrap();
            assert!((e.index_discount.unwrap() - 0.2).abs() < 1e-12);
            assert!((e.index_discount_now.unwrap() - (1.2 / 1.3 - 1.0)).abs() < 1e-12);
            assert_eq!(e.squeeze_flagged, index.map(|_| flagged));
            assert_eq!(e.refused, flagged.then_some("squeeze"));
            let line = serde_json::to_value(e).unwrap();
            assert_eq!(line.get("squeeze_index").and_then(|v| v.as_str()), name);
            assert_eq!(line.get("squeeze_index").is_some(), index.is_some());
            t.on_tickers(
                &mut state,
                &indexed_quotes(1.25, 1.3),
                now + 3_000,
                now + 3_000,
            );
            let fills = t.on_tickers(
                &mut state,
                &indexed_quotes(1.3, 1.3),
                now + 6_000,
                now + 6_000,
            );
            assert_eq!(fills.len(), usize::from(!flagged));
        }
    }

    #[test]
    fn a_jump_judged_again_when_due_keeps_the_discount_of_its_own_snapshot() {
        // The index of the trigger's snapshot, and of the ones after it: only
        // the first decides.
        for (at, after, flagged) in [(1.3, 1.0, true), (1.2, 2.0, false)] {
            let mut t = index_guard_trader(Some(SqueezeIndex::Snapshot), Some(0.1));
            let mut state = PaperState::new(100.0, 0);
            let now = jump_at_index(&mut t, &mut state, at);
            let e = t.desk.log.iter().find(|e| e.kind == "trigger").unwrap();
            assert_eq!(
                (e.oi_rise_30m, e.squeeze_flagged, e.refused),
                (None, Some(false), None)
            );
            t.desk.squeeze.fill_oi("A", &[(-20 * MINUTE_MS, 900.0)]);
            t.on_tickers(
                &mut state,
                &indexed_quotes(1.25, after),
                now + 3_000,
                now + 3_000,
            );
            let fills = t.on_tickers(
                &mut state,
                &indexed_quotes(1.3, after),
                now + 6_000,
                now + 6_000,
            );
            let due = t.desk.log.iter().find(|e| e.kind == "due").unwrap();
            assert!((due.oi_rise_30m.unwrap() - (1000.0 / 900.0 - 1.0)).abs() < 1e-12);
            assert_eq!(due.squeeze_flagged, Some(flagged));
            assert_eq!(due.squeeze_index, Some(SqueezeIndex::Snapshot));
            assert_eq!(due.refused, flagged.then_some("squeeze"));
            assert_eq!(fills.len(), usize::from(!flagged));
        }
    }

    fn oi_quotes(price: f64) -> BTreeMap<String, Ticker> {
        BTreeMap::from([(
            "A".to_string(),
            Ticker {
                price,
                index: Some(1.3),
                open_interest: Some(3000.0),
                ..Ticker::default()
            },
        )])
    }

    fn oi_limit_trader(limit: Option<f64>) -> PaperTrader {
        let mut t = spike_trader();
        t.cfg.entry.spike.as_mut().unwrap().max_oi_rise_240m = limit;
        t
    }

    /// Ten minutes of quiet snapshots, then a jump; returns the trigger's
    /// time.
    fn jump_with_oi(t: &mut PaperTrader, state: &mut PaperState) -> Ms {
        let mut now = 0;
        while now <= 600_000 {
            t.on_tickers(state, &oi_quotes(1.0), now, now);
            now += 3_000;
        }
        t.on_tickers(state, &oi_quotes(1.2), now, now);
        now
    }

    #[test]
    fn an_open_interest_rise_over_four_hours_at_the_limit_refuses_the_jump() {
        let min = MINUTE_MS;
        for (limit, base, refused) in [
            (Some(2.0), 500.0, true),
            (Some(2.0), 1000.0, true),
            (Some(2.0), 1001.0, false),
            (None, 500.0, false),
        ] {
            let mut t = oi_limit_trader(limit);
            t.desk
                .squeeze
                .fill_oi("A", &[(-230 * min, base), (-20 * min, 3000.0)]);
            let mut state = PaperState::new(100.0, 0);
            let now = jump_with_oi(&mut t, &mut state);
            let e = t.desk.log.iter().find(|e| e.kind == "trigger").unwrap();
            assert!((e.oi_rise_240m.unwrap() - (3000.0 / base - 1.0)).abs() < 1e-12);
            assert_eq!(e.refused, refused.then_some("oi_buildup"));
            assert_eq!(e.squeeze_flagged, None);
            if limit.is_some() {
                assert_eq!(
                    serde_json::to_value(e.oi_source).unwrap(),
                    serde_json::json!({
                        "at": "snapshots", "before_30m": "history", "before_240m": "history"
                    })
                );
            } else {
                assert!(e.oi_source.is_empty());
            }
            t.on_tickers(&mut state, &oi_quotes(1.25), now + 3_000, now + 3_000);
            let fills = t.on_tickers(&mut state, &oi_quotes(1.3), now + 6_000, now + 6_000);
            assert_eq!(fills.len(), usize::from(!refused));
            assert_eq!(t.desk.log.iter().any(|e| e.kind == "due"), !refused);
        }
    }

    #[test]
    fn a_jump_missing_its_four_hour_boundary_is_judged_when_due_on_the_history() {
        let min = MINUTE_MS;
        for (rows, refused) in [
            (None, false),
            (Some(vec![(-230 * min, 500.0)]), true),
            (Some(vec![(-230 * min, 1500.0)]), false),
        ] {
            let mut t = oi_limit_trader(Some(2.0));
            let mut state = PaperState::new(100.0, 0);
            let now = jump_with_oi(&mut t, &mut state);
            let e = t.desk.log.iter().find(|e| e.kind == "trigger").unwrap();
            assert_eq!(
                (e.oi_rise_240m, e.squeeze_flagged, e.refused),
                (None, None, None)
            );
            assert_eq!(
                t.desk.ask_oi_history(),
                vec![("A".to_string(), vec![-230 * min, -20 * min])]
            );
            if let Some(r) = &rows {
                t.desk.squeeze.fill_oi("A", r);
            }
            t.on_tickers(&mut state, &oi_quotes(1.25), now + 3_000, now + 3_000);
            let fills = t.on_tickers(&mut state, &oi_quotes(1.3), now + 6_000, now + 6_000);
            let due = t.desk.log.iter().find(|e| e.kind == "due").unwrap();
            assert_eq!(due.refused, refused.then_some("oi_buildup"));
            assert_eq!(due.opened, Some(!refused));
            assert_eq!(fills.len(), usize::from(!refused));
            assert_eq!(due.squeeze_flagged, None);
            assert_eq!(due.squeeze_index, None);
            if let Some(r) = &rows {
                assert!((due.oi_rise_240m.unwrap() - (3000.0 / r[0].1 - 1.0)).abs() < 1e-12);
                assert_eq!(
                    serde_json::to_value(due.oi_source).unwrap(),
                    serde_json::json!({"at": "snapshots", "before_240m": "history"})
                );
            } else {
                assert_eq!(due.oi_rise_240m, None);
            }
        }
        // Without a rule on the rises the history is not asked.
        let mut t = oi_limit_trader(None);
        jump_with_oi(&mut t, &mut PaperState::new(100.0, 0));
        assert!(t.desk.ask_oi_history().is_empty());
    }

    #[test]
    fn an_open_interest_build_up_is_named_only_when_no_other_rule_refuses() {
        let min = MINUTE_MS;
        let rows = [(-230 * min, 500.0), (-20 * min, 3000.0)];
        let mut t = oi_limit_trader(Some(2.0));
        t.cfg.entry.spike.as_mut().unwrap().squeeze_guard = Some(SqueezeGuard {
            max_index_discount: 0.05,
            index: SqueezeIndex::BeforeMinute,
            min_oi_rise_30m: None,
            release: None,
        });
        t.desk.squeeze.fill_oi("A", &rows);
        jump_with_oi(&mut t, &mut PaperState::new(100.0, 0));
        let e = t.desk.log.iter().find(|e| e.kind == "trigger").unwrap();
        assert_eq!(e.refused, Some("squeeze"));
        assert_eq!(e.squeeze_flagged, Some(true));
        assert!((e.oi_rise_240m.unwrap() - 5.0).abs() < 1e-12);

        let mut t = oi_limit_trader(Some(2.0));
        t.desk.squeeze.fill_oi("A", &rows);
        let spec = t.cfg.entry.spike.clone().unwrap();
        let mut now = 0;
        while now <= 600_000 {
            t.desk
                .snapshot(&spec, &oi_quotes(1.0), &BTreeSet::new(), now, now);
            now += 3_000;
        }
        let held = BTreeSet::from(["A".to_string()]);
        t.desk.snapshot(&spec, &oi_quotes(1.2), &held, now, now);
        let e = t.desk.log.iter().find(|e| e.kind == "trigger").unwrap();
        assert_eq!(e.refused, Some("held"));
        assert!((e.oi_rise_240m.unwrap() - 5.0).abs() < 1e-12);
    }

    #[test]
    fn a_due_jump_the_guard_flags_is_named_squeeze_before_an_open_interest_build_up() {
        let min = MINUTE_MS;
        // The boundaries the history fills before the jump comes due, and
        // what refuses it then.
        for (rows, refused) in [
            (
                vec![(-230 * min, 500.0), (-20 * min, 900.0)],
                Some("squeeze"),
            ),
            (vec![(-230 * min, 500.0)], Some("oi_buildup")),
            (vec![(-230 * min, 1500.0)], None),
        ] {
            let mut t = oi_limit_trader(Some(2.0));
            t.cfg.entry.spike.as_mut().unwrap().squeeze_guard = Some(SqueezeGuard {
                max_index_discount: 0.05,
                index: SqueezeIndex::BeforeMinute,
                min_oi_rise_30m: Some(0.1),
                release: None,
            });
            let mut state = PaperState::new(100.0, 0);
            let now = jump_with_oi(&mut t, &mut state);
            let e = t.desk.log.iter().find(|e| e.kind == "trigger").unwrap();
            assert_eq!((e.squeeze_flagged, e.refused), (Some(false), None));
            t.desk.squeeze.fill_oi("A", &rows);
            t.on_tickers(&mut state, &oi_quotes(1.25), now + 3_000, now + 3_000);
            let fills = t.on_tickers(&mut state, &oi_quotes(1.3), now + 6_000, now + 6_000);
            let due = t.desk.log.iter().find(|e| e.kind == "due").unwrap();
            assert_eq!(due.refused, refused);
            assert_eq!(due.squeeze_flagged, Some(refused == Some("squeeze")));
            assert_eq!(due.squeeze_index, Some(SqueezeIndex::BeforeMinute));
            assert_eq!(fills.len(), usize::from(refused.is_none()));
        }
    }

    #[test]
    fn a_later_jump_of_the_same_symbol_under_the_limit_opens() {
        let min = MINUTE_MS;
        let mut t = oi_limit_trader(Some(2.0));
        t.desk.squeeze.fill_oi(
            "A",
            &[
                (-230 * min, 500.0),
                (-225 * min, 1500.0),
                (-20 * min, 3000.0),
                (-15 * min, 3000.0),
            ],
        );
        let mut state = PaperState::new(100.0, 0);
        let mut now = jump_with_oi(&mut t, &mut state) + 3_000;
        while now <= 900_000 {
            t.on_tickers(&mut state, &oi_quotes(1.0), now, now);
            now += 3_000;
        }
        t.on_tickers(&mut state, &oi_quotes(1.2), now, now);
        t.on_tickers(&mut state, &oi_quotes(1.25), now + 3_000, now + 3_000);
        let fills = t.on_tickers(&mut state, &oi_quotes(1.3), now + 6_000, now + 6_000);
        assert_eq!(fills.len(), 1);
        let log: Vec<_> = t.desk.log.iter().map(|e| (e.kind, e.refused)).collect();
        assert_eq!(
            log,
            [
                ("trigger", Some("oi_buildup")),
                ("trigger", None),
                ("due", None)
            ]
        );
        assert!((t.desk.log[1].oi_rise_240m.unwrap() - 1.0).abs() < 1e-12);
    }

    #[test]
    fn a_jump_deferred_under_the_snapshots_index_saves_the_discount_before_the_minute() {
        let mut t = index_guard_trader(Some(SqueezeIndex::Snapshot), None);
        if let Some(g) = t
            .cfg
            .entry
            .spike
            .as_mut()
            .and_then(|s| s.squeeze_guard.as_mut())
        {
            g.release = Some(engine_core::domain::strategy::SqueezeRelease {
                min_funding: -0.0005,
                max_wait_hours: 24.0,
            });
        }
        let mut state = PaperState::new(100.0, 0);
        let now = jump_at_index(&mut t, &mut state, 1.3);
        t.on_tickers(
            &mut state,
            &indexed_quotes(1.25, 1.3),
            now + 3_000,
            now + 3_000,
        );
        t.on_tickers(
            &mut state,
            &indexed_quotes(1.3, 1.3),
            now + 6_000,
            now + 6_000,
        );
        let kinds: Vec<(&str, Option<&str>)> =
            t.desk.log.iter().map(|e| (e.kind, e.refused)).collect();
        assert_eq!(kinds, vec![("trigger", Some("squeeze")), ("defer", None)]);
        let defer = t.desk.log.iter().find(|e| e.kind == "defer").unwrap();
        assert!((defer.index_discount.unwrap() - 0.2).abs() < 1e-12);
        assert_eq!(defer.index_discount_now, None);
        assert!((state.deferred["A"].index_discount.unwrap() - 0.2).abs() < 1e-12);
        assert!(state.account.positions.is_empty());
    }

    #[test]
    fn a_spike_opens_after_its_delay_at_that_snapshot_and_rests_the_first_part() {
        let mut t = spike_trader();
        let mut state = PaperState::new(100.0, 0);
        let mut now = 0;
        while now <= 600_000 {
            assert!(
                t.on_tickers(&mut state, &snapshot(1.0, 1.0), now, now)
                    .is_empty()
            );
            now += 3_000;
        }
        // Both jump; B has no facts and is skipped.
        assert!(
            t.on_tickers(&mut state, &snapshot(1.2, 1.2), now, now)
                .is_empty()
        );
        assert!(
            t.on_tickers(&mut state, &snapshot(1.25, 1.25), now + 3_000, now + 3_000)
                .is_empty()
        );
        let fills = t.on_tickers(&mut state, &snapshot(1.3, 1.3), now + 6_000, now + 6_000);
        assert_eq!(fills.len(), 1);
        let log: Vec<(&str, &str, Option<&str>, Option<bool>)> = t
            .desk
            .log
            .iter()
            .map(|e| (e.symbol.as_str(), e.kind, e.refused, e.opened))
            .collect();
        assert_eq!(
            log,
            vec![
                ("A", "trigger", None, None),
                ("B", "trigger", Some("circulating"), None),
                ("A", "due", None, Some(true)),
            ]
        );
        assert!(
            t.desk.log[2]
                .bid
                .is_some_and(|b| (b - 1.3 * 0.999).abs() < 1e-12)
        );
        let f = &fills[0];
        assert_eq!((f.symbol.as_str(), f.ts), ("A", now + 6_000));
        assert!(
            (f.qty * 1.3 - 15.0).abs() < 1e-9,
            "15% of the balance at 1.3"
        );
        assert_eq!(state.resting.len(), 1);
        let tp = &state.resting[0];
        assert!(tp.reduce_only && (tp.qty * 2.0 - f.qty).abs() < 1e-9);
        assert!(
            matches!(tp.kind, OrderKind::Limit { price } if (price - f.price * 0.975).abs() < 1e-9)
        );
        assert!(!settled_by(
            &state.account,
            "A",
            (now + 6_000).div_euclid(MINUTE_MS) * MINUTE_MS
        ));
        // The bar of the entry's own minute holds the pre-jump prices: its
        // low is under both parts but fills neither; the next minute's low
        // reaches both, the second placed when the first filled.
        let price = f.price;
        let minute = (now + 6_000).div_euclid(MINUTE_MS) * MINUTE_MS;
        let bars = BTreeMap::from([("A".to_string(), vec![bar(minute, 1.3, 1.0)])]);
        assert!(t.on_minute_bars(&mut state, &bars).is_empty());
        let next = minute + MINUTE_MS;
        let bars = BTreeMap::from([("A".to_string(), vec![bar(next, 1.3, 1.0)])]);
        let fills = t.on_minute_bars(&mut state, &bars);
        assert_eq!(fills.len(), 2);
        assert!((fills[0].price - price * 0.975).abs() < 1e-9);
        assert!((fills[1].price - price * 0.95).abs() < 1e-9);
        assert!(fills.iter().all(|f| f.ts == next));
        assert!(state.account.positions.is_empty());
    }
}
