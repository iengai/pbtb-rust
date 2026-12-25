//! The real account a live bot trades: what the exchange says happened goes
//! into the same `Account` the backtest and paper use, `decide()` says what
//! should rest, and the difference to what does rest becomes orders.
//!
//! The exchange is the truth. Executions change the account through
//! `Account::apply_fill`; the balance is read, never computed; a position
//! that keeps differing from the exchange's is replaced by it. A symbol whose
//! position differs, or whose order is gone without its execution, gets no
//! orders; while any does, no entry is opened.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use engine_core::domain::account::{Execution, Position};
use engine_core::domain::features::FeatureStore;
use engine_core::domain::market::{Candle, HOUR_MS, Instrument, MINUTE_MS, Ms, OrderSide, Side};
use engine_core::domain::order::{Order, OrderKind, Plan, Reason};
use engine_core::domain::strategy::{AddMode, StrategyConfig};
use engine_core::ports::Fill;
use engine_core::usecase::decide::{DecisionInput, decide};
use pb_exchange_bybit as ex;
use pb_exchange_bybit::{ExchangeClient, ExchangeError, MarketSpec};

use crate::intraday;
use crate::paper::settled_by;
use crate::store::LiveState;

/// How long the account may differ from the exchange before the exchange is
/// taken as it is: executions are listed later than positions and orders
/// move.
const ADOPT_AFTER_MS: Ms = 30_000;
/// How far back each pass re-reads executions, for ones listed late.
const FILL_OVERLAP_MS: Ms = 600_000;
/// A minute decided later than this after its close opens nothing: its price
/// is gone.
const ENTRY_FRESH_MS: Ms = 30_000;
/// How long a resting add the exchange refused waits before it is tried again.
const REFUSED_HOLD_MS: Ms = 300_000;
/// How long a forced exit is retried while the position is still there.
const EXIT_RETRY_MS: Ms = 60_000;
/// A flat account under this share of its starting balance is wiped out.
const WIPED_OUT_SHARE: f64 = 0.05;
/// Starts the `orderLinkId` of every order this engine places.
const ORDER_PREFIX: &str = "pbtb1-";

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Exchange(#[from] ExchangeError),
    #[error("{0}")]
    Refused(String),
}

/// Why this strategy cannot trade a real account, if it cannot: it must name
/// its symbols, and stops, scan adds, entry bands and pullbacks, spike
/// entries and scale-out exits, which paper fills, are not placed here.
pub fn unsupported(cfg: &StrategyConfig) -> Option<&'static str> {
    let include = cfg.universe.include.as_deref().unwrap_or_default();
    if include.is_empty() {
        return Some("universe.include must name the symbols");
    }
    if cfg.entry.spike.is_some() || cfg.exit.scale_out.is_some() {
        return Some("entry.spike and exit.scale_out run on paper only");
    }
    if cfg.exit.stop_loss.is_some() {
        return Some("exit.stop_loss is not placed on a real account");
    }
    if cfg.ladder.add_mode == AddMode::Scan {
        return Some("ladder.add_mode scan is not placed on a real account");
    }
    if include
        .iter()
        .any(|s| cfg.entry_band(s).is_some() || cfg.entry_pullback(s).is_some())
    {
        return Some("an entry band or pullback is not placed on a real account");
    }
    None
}

/// An order of ours last known to be open.
struct Working {
    symbol: String,
    qty: f64,
    /// Since when it is neither listed nor fully executed.
    lost_since: Option<Ms>,
}

/// A forced exit being done: the minute it is due in and when it was decided.
struct Exit {
    reason: Reason,
    minute: Ms,
    decided_ms: Ms,
}

/// Drives the strategy on a real account.
pub struct LiveTrader {
    pub cfg: StrategyConfig,
    pub features: FeatureStore,
    pub state: LiveState,
    /// Latest price per symbol: the last close fed.
    pub prices: BTreeMap<String, f64>,
    /// Open time of the last 1h bar fed per symbol.
    pub last_bar: BTreeMap<String, Ms>,
    exchange: Arc<dyn ExchangeClient>,
    instruments: Vec<Instrument>,
    /// By exchange symbol (`BTCUSDT`), the strategy's own symbols only.
    specs: BTreeMap<String, MarketSpec>,
    open_orders: Vec<ex::OpenOrder>,
    /// By order id.
    working: BTreeMap<String, Working>,
    /// Symbols whose position or orders the exchange has yet to explain.
    /// Nothing is ordered on them.
    unsettled: BTreeSet<String>,
    /// Since when a symbol's position has differed from the exchange's.
    differs_since: BTreeMap<String, Ms>,
    /// Forced exits still to be done.
    exits: BTreeMap<String, Exit>,
    /// Refused orders and when each may be tried again.
    refused: BTreeMap<(String, String), Ms>,
    next_id: u64,
}

impl LiveTrader {
    /// Reads the account, sets hedge mode and leverage, and resumes `saved`
    /// or starts anew. A new account must be flat: the ladder position of a
    /// holding the bot did not open is unknown.
    pub async fn start(
        cfg: StrategyConfig,
        exchange: Arc<dyn ExchangeClient>,
        saved: Option<LiveState>,
        leverage: u32,
        now: Ms,
    ) -> Result<Self, StartError> {
        if let Some(why) = unsupported(&cfg) {
            return Err(StartError::Refused(why.into()));
        }
        exchange.sync_time().await?;
        let markets = exchange.load_markets().await?;
        let scope = cfg.symbol_scope().unwrap_or_default();
        let specs: BTreeMap<String, MarketSpec> = markets
            .into_iter()
            .filter(|m| m.active && scope.contains(&m.id))
            .map(|m| (m.id.clone(), m))
            .collect();
        let include = cfg.universe.include.clone().unwrap_or_default();
        let gone: Vec<&String> = include.iter().filter(|s| !specs.contains_key(*s)).collect();
        if !gone.is_empty() {
            return Err(StartError::Refused(format!("not trading: {gone:?}")));
        }
        let positions = exchange.fetch_positions().await?;
        let orders = exchange.fetch_open_orders().await?;
        let balance = exchange.fetch_balance().await?.total_usdt;
        let other_side = |p: &&ex::Position| {
            side_of(p.pside) != cfg.side && specs.values().any(|m| m.symbol == p.symbol)
        };
        if let Some(p) = positions.iter().find(other_side) {
            return Err(StartError::Refused(format!(
                "{} is held on the other side",
                p.symbol
            )));
        }
        let state = match saved {
            Some(mut s) => {
                let held = &s.account.positions;
                let foreign = held
                    .iter()
                    .find(|(k, p)| !include.contains(k) || p.side != cfg.side);
                if let Some((symbol, _)) = foreign {
                    return Err(StartError::Refused(format!(
                        "the bot holds {symbol}, which this config does not trade"
                    )));
                }
                // Flat, the account may have been refilled or replaced.
                if held.is_empty() && positions.is_empty() {
                    s.starting_balance = balance;
                }
                s
            }
            None if positions.is_empty() && orders.is_empty() => LiveState::new(balance, now),
            None => {
                return Err(StartError::Refused(format!(
                    "a new live bot needs a flat account: {} positions, {} open orders",
                    positions.len(),
                    orders.len()
                )));
            }
        };
        exchange.set_hedge_mode().await?;
        for s in &include {
            let m = &specs[s];
            let leverage = f64::from(leverage).min(m.max_leverage);
            exchange
                .configure_symbol(&m.symbol, leverage, ex::MarginMode::Cross)
                .await?;
        }
        let instruments = specs
            .values()
            .map(|m| Instrument {
                symbol: m.id.clone(),
                listed_ms: m.launch_ms.unwrap_or_default() as Ms,
                min_qty: m.min_qty,
                qty_step: m.qty_step,
                margin_tiers: Vec::new(),
            })
            .collect();
        Ok(Self {
            features: FeatureStore::new(&cfg.features),
            cfg,
            state,
            prices: BTreeMap::new(),
            last_bar: BTreeMap::new(),
            exchange,
            instruments,
            specs,
            open_orders: Vec::new(),
            working: BTreeMap::new(),
            unsettled: BTreeSet::new(),
            differs_since: BTreeMap::new(),
            exits: BTreeMap::new(),
            refused: BTreeMap::new(),
            next_id: 0,
        })
    }

    pub fn instruments(&self) -> &[Instrument] {
        &self.instruments
    }

    /// The symbols whose 1m bars are walked: every one the strategy names.
    pub fn watched(&self) -> BTreeSet<String> {
        self.specs.keys().cloned().collect()
    }

    /// Feeds one completed 1h bar. Bars of one symbol must arrive in order.
    pub fn on_hour_bar(&mut self, symbol: &str, bar: &Candle) {
        self.features.on_bar(symbol, bar);
        self.prices.insert(symbol.to_string(), bar.close);
        self.last_bar.insert(symbol.to_string(), bar.ts);
    }

    /// Whether the account is flat and has lost its capital.
    pub fn wiped_out(&self) -> bool {
        self.state.account.positions.is_empty()
            && self.state.account.balance < WIPED_OUT_SHARE * self.state.starting_balance
    }

    /// Reads the exchange into the account and returns the new fills.
    ///
    /// The order of the reads matters. An order that fills after the open
    /// orders are read is still listed, so it is not placed again; a fill
    /// after the executions are read shows as a position that differs.
    pub async fn sync(&mut self, now: Ms) -> Result<Vec<Fill>, ExchangeError> {
        let orders = self.exchange.fetch_open_orders().await?;
        let from = (self.state.fills_through_ms - FILL_OVERLAP_MS).max(self.state.started_ms);
        let listed = self
            .exchange
            .fetch_fills(None, Some(from as u64), None)
            .await?;
        let positions = self.exchange.fetch_positions().await?;
        let balance = self.exchange.fetch_balance().await?;

        let mut fills = Vec::new();
        for f in &listed {
            fills.extend(self.on_execution(f));
        }
        self.state.fills_through_ms = now;
        let keep = from - FILL_OVERLAP_MS;
        self.state.seen_fills.retain(|_, ts| *ts >= keep);
        self.unsettled.clear();
        self.track(&orders, now);
        self.compare(&positions, now);
        self.state.account.balance = balance.total_usdt;
        self.open_orders = orders;
        Ok(fills)
    }

    /// Whether every symbol agrees with the exchange.
    pub fn settled(&self) -> bool {
        self.unsettled.is_empty()
    }

    /// Follows our orders: one that is no longer listed, was not cancelled
    /// here and is not fully executed may have an execution still to come. After
    /// `ADOPT_AFTER_MS` without one it is taken as cancelled by the exchange.
    fn track(&mut self, orders: &[ex::OpenOrder], now: Ms) {
        for o in orders.iter().filter(|o| ours(o)) {
            let executed = self.state.executed.get(&o.id).copied().unwrap_or(0.0);
            let w = self.working.entry(o.id.clone()).or_insert(Working {
                symbol: o.symbol.clone(),
                qty: o.qty + executed,
                lost_since: None,
            });
            w.lost_since = None;
        }
        let Self {
            working,
            specs,
            state,
            unsettled,
            ..
        } = self;
        working.retain(|id, w| {
            if orders.iter().any(|o| &o.id == id) {
                return true;
            }
            let Some(spec) = specs.values().find(|m| m.symbol == w.symbol) else {
                return false;
            };
            let executed = state.executed.get(id).copied().unwrap_or(0.0);
            if executed > w.qty - spec.qty_step / 2.0 {
                return false;
            }
            if now - *w.lost_since.get_or_insert(now) >= ADOPT_AFTER_MS {
                tracing::warn!(symbol = %spec.id, order = %id, "an order is gone without an execution");
                return false;
            }
            unsettled.insert(spec.id.clone());
            true
        });
        state.executed.retain(|id, _| {
            working.contains_key(id) || state.opening_orders.values().flatten().any(|o| o == id)
        });
    }

    fn on_execution(&mut self, f: &ex::Fill) -> Option<Fill> {
        let ts = f.timestamp_ms as Ms;
        if self.state.seen_fills.insert(f.id.clone(), ts).is_some() {
            return None;
        }
        let spec = self.specs.values().find(|m| m.symbol == f.symbol)?;
        *self.state.executed.entry(f.order_id.clone()).or_default() += f.qty;
        let symbol = spec.id.clone();
        if side_of(f.pside) != self.cfg.side {
            tracing::warn!(%symbol, "an execution on the other side; ignored");
            return None;
        }
        // Already part of a position taken over from the exchange.
        if self.state.adopted.get(&symbol).is_some_and(|&t| ts <= t) {
            return None;
        }
        let side = self.cfg.side;
        let order_side = match f.side {
            ex::Side::Buy => OrderSide::Buy,
            ex::Side::Sell => OrderSide::Sell,
        };
        let held = self
            .state
            .account
            .positions
            .get(&symbol)
            .map_or(0.0, |p| p.qty);
        let opening = order_side == side.opening();
        // Parts summed in floating point can miss the whole by a hair.
        let qty = if !opening && (held - f.qty).abs() < spec.qty_step / 2.0 {
            held
        } else {
            f.qty
        };
        let x = Execution {
            side,
            order_side,
            qty,
            price: f.price,
            fee: f.fee,
            ts,
        };
        let account = &mut self.state.account;
        if opening {
            let orders = self.state.opening_orders.entry(symbol.clone()).or_default();
            if orders.contains(&f.order_id) {
                let latest = orders.last() == Some(&f.order_id);
                account.extend_fill(&symbol, &x, latest);
            } else {
                account.apply_fill(&symbol, &x);
                orders.push(f.order_id.clone());
            }
        } else {
            account.apply_fill(&symbol, &x);
            if !account.positions.contains_key(&symbol) {
                self.state.opening_orders.remove(&symbol);
                self.state.no_adds.remove(&symbol);
            }
        }
        let reason =
            f.client_id
                .as_deref()
                .and_then(reason_of)
                .unwrap_or(match (opening, held > 0.0) {
                    (true, false) => Reason::Entry,
                    (true, true) => Reason::Add,
                    (false, _) => Reason::RiskClose,
                });
        Some(Fill {
            ts,
            symbol,
            side,
            order_side,
            qty: f.qty,
            price: f.price,
            fee: f.fee,
            reason,
        })
    }

    /// Compares every position with the exchange's and takes the exchange's
    /// where they have differed for `ADOPT_AFTER_MS`: a liquidation or an
    /// auto-deleveraging is not a trade execution.
    fn compare(&mut self, positions: &[ex::Position], now: Ms) {
        for (symbol, spec) in &self.specs {
            let real = positions
                .iter()
                .find(|p| p.symbol == spec.symbol && side_of(p.pside) == self.cfg.side);
            let ours = self.state.account.positions.get(symbol);
            let gap = real.map_or(0.0, |p| p.size) - ours.map_or(0.0, |p| p.qty);
            if gap.abs() < spec.qty_step / 2.0 {
                self.differs_since.remove(symbol);
                continue;
            }
            let since = *self.differs_since.entry(symbol.clone()).or_insert(now);
            if now - since < ADOPT_AFTER_MS {
                self.unsettled.insert(symbol.clone());
                continue;
            }
            tracing::error!(
                %symbol,
                ours = ours.map_or(0.0, |p| p.qty),
                exchange = real.map_or(0.0, |p| p.size),
                "the position differs from the exchange's; taking the exchange's"
            );
            self.differs_since.remove(symbol);
            // Executions up to the exchange's time of this size are part of it.
            let as_of = real.and_then(|p| p.updated_ms).map_or(now, |t| t as Ms);
            self.state.adopted.insert(symbol.clone(), as_of);
            if gap > 0.0 {
                self.state.no_adds.insert(symbol.clone());
            }
            let account = &mut self.state.account;
            match (real, account.positions.get_mut(symbol)) {
                (Some(r), Some(p)) => {
                    p.qty = r.size;
                    p.avg_price = r.entry_price;
                    // An add restarts the trailing run, explained or not.
                    if gap > 0.0 {
                        p.best_price = r.entry_price;
                        p.best_close = 0.0;
                        p.last_fill_ms = as_of.max(p.last_fill_ms);
                    }
                }
                (Some(r), None) => {
                    account.positions.insert(
                        symbol.clone(),
                        Position {
                            side: self.cfg.side,
                            qty: r.size,
                            avg_price: r.entry_price,
                            legs: 1,
                            last_fill_price: r.entry_price,
                            last_fill_qty: r.size,
                            first_fill_price: r.entry_price,
                            first_fill_qty: r.size,
                            opened_ms: now,
                            last_fill_ms: now,
                            best_price: r.entry_price,
                            best_close: 0.0,
                            reductions: 0,
                            reduced_qty: 0.0,
                        },
                    );
                    account.last_opened_ms = now;
                }
                (None, _) => {
                    account.positions.remove(symbol);
                    account.last_exit_ms.insert(symbol.clone(), now);
                    self.state.opening_orders.remove(symbol);
                    self.state.no_adds.remove(symbol);
                }
            }
        }
    }

    /// Walks new 1m bars into the account: ranges, intraday bars, prices.
    pub fn observe(&mut self, bars: &BTreeMap<String, Vec<Candle>>, to: Ms) {
        let history = self.cfg.intraday_history();
        let account = &mut self.state.account;
        for (symbol, bars) in bars {
            for b in bars {
                if settled_by(account, symbol, b.ts) {
                    match account.positions.get_mut(symbol) {
                        Some(p) => p.observe(b.high, b.low, b.close),
                        None => account.observe_flat(symbol, b.high, b.low),
                    }
                }
                if let Some(h) = &history {
                    account.observe_bar(symbol, b.ts + MINUTE_MS, b.high, b.close, h);
                }
                self.prices.insert(symbol.clone(), b.close);
            }
        }
        self.state.observed_to_ms = to;
    }

    /// The symbols lacking an intraday bar, and from when to read 1m bars.
    pub fn missing_closes(&self) -> Option<(Ms, BTreeSet<String>)> {
        intraday::missing(
            &self.cfg,
            &self.state.account,
            self.watched(),
            self.state.observed_to_ms,
        )
    }

    pub fn fill_closes(&mut self, bars: &BTreeMap<String, Vec<Candle>>) {
        intraday::rebuild(&self.cfg, &mut self.state.account, bars);
    }

    /// Decides on the minutes observed and brings the exchange's orders in
    /// line with the last [`Self::sync`], on settled symbols. The newest
    /// minute is decided once: a forced exit when its symbol is settled, the
    /// entries when every symbol is and the minute is still fresh. Returns
    /// whether a market order was sent.
    pub async fn act(&mut self, now: Ms) -> Result<bool, ExchangeError> {
        let at = self.state.observed_to_ms;
        let plan = self.plan(at);
        let mut entries = Vec::new();
        // Symbols with a forced exit due that is not being done: their orders stay.
        let mut due = BTreeSet::new();
        let undecided = at > self.state.decided_to_ms;
        let settled = self.settled();
        for o in plan.market {
            if o.reduce_only {
                if undecided && !self.unsettled.contains(&o.symbol) {
                    // The same minute never extends its own retry.
                    if self.exits.get(&o.symbol).is_none_or(|e| e.minute < at) {
                        let exit = Exit {
                            reason: o.reason,
                            minute: at,
                            decided_ms: now,
                        };
                        self.exits.insert(o.symbol, exit);
                    }
                } else {
                    due.insert(o.symbol);
                }
            } else if undecided && settled && now - at <= ENTRY_FRESH_MS && self.may_open(&o, at) {
                entries.push(o);
            }
        }
        if settled {
            self.state.decided_to_ms = at.max(self.state.decided_to_ms);
        }
        let positions = &self.state.account.positions;
        self.exits
            .retain(|s, e| positions.contains_key(s) && now - e.decided_ms <= EXIT_RETRY_MS);
        self.refused.retain(|_, until| *until > now);

        let desired: Vec<ex::NewOrder> = plan
            .resting
            .iter()
            .filter(|o| !self.exits.contains_key(&o.symbol))
            .filter(|o| o.reduce_only || !self.state.no_adds.contains(&o.symbol))
            .filter_map(|o| self.new_order(o))
            .collect();
        due.retain(|s| !self.exits.contains_key(s));
        let (stale, missing) = self.difference(desired, &due);
        let mut moved = BTreeSet::new();
        for (order, ack) in stale.iter().zip(self.exchange.cancel_orders(&stale).await) {
            match ack {
                Ok(a) if !a.already_gone => {
                    self.working.remove(&order.0);
                }
                // It may have filled: the next pass knows.
                Ok(_) => {
                    moved.insert(order.1.clone());
                }
                Err(e @ ExchangeError::Auth(_)) => return Err(e),
                Err(e) => {
                    tracing::warn!(symbol = %order.1, "cancel: {e}");
                    moved.insert(order.1.clone());
                }
            }
        }

        let mut orders: Vec<ex::NewOrder> = self
            .exits
            .iter()
            .filter(|(s, _)| !self.unsettled.contains(*s))
            .filter_map(|(s, exit)| {
                let p = self.state.account.positions.get(s)?;
                Some(Order {
                    symbol: s.clone(),
                    side: p.side,
                    order_side: p.side.closing(),
                    qty: p.qty,
                    kind: OrderKind::Market,
                    reduce_only: true,
                    reason: exit.reason,
                })
            })
            .chain(entries)
            .filter_map(|o| self.new_order(&o))
            .collect();
        orders.extend(missing);
        orders.retain(|o| !moved.contains(&o.symbol) && !self.refused.contains_key(&key(o)));
        for (i, o) in orders.iter_mut().enumerate() {
            o.client_id = format!("{}{now}-{}", o.client_id, self.next_id + i as u64);
        }
        self.next_id += orders.len() as u64;
        let mut sent = false;
        for (o, result) in orders
            .iter()
            .zip(self.exchange.create_orders(&orders).await)
        {
            match result {
                Ok(placed) => {
                    sent |= o.is_market();
                    self.working.insert(
                        placed.id,
                        Working {
                            symbol: o.symbol.clone(),
                            qty: o.qty,
                            lost_since: None,
                        },
                    );
                    tracing::info!(
                        symbol = %o.symbol, id = %o.client_id, side = ?o.side, qty = o.qty,
                        price = o.price, market = o.is_market(), "[order]"
                    );
                }
                Err(e @ ExchangeError::Auth(_)) => return Err(e),
                Err(ref e @ ExchangeError::Rejected { ref code, .. }) => {
                    tracing::error!(symbol = %o.symbol, id = %o.client_id, qty = o.qty, price = o.price, "refused: {e}");
                    // Only an add refused for itself (codes 11xxx) is held
                    // back. A take-profit is sent again at the next pass, a
                    // forced exit while it is due, an entry never.
                    if !o.is_market() && !o.reduce_only && code.starts_with("11") {
                        self.refused.insert(key(o), now + REFUSED_HOLD_MS);
                    }
                }
                // It may have been placed all the same: the next pass knows.
                Err(e) => {
                    sent |= o.is_market();
                    tracing::warn!(symbol = %o.symbol, id = %o.client_id, "order: {e}");
                }
            }
        }
        Ok(sent)
    }

    fn plan(&self, at: Ms) -> Plan {
        decide(
            &self.cfg,
            &DecisionInput {
                now: at,
                instruments: &self.instruments,
                prices: &self.prices,
                features: &self.features,
                account: &self.state.account,
            },
        )
    }

    /// A symbol entered by the minute opens at any minute; another only at
    /// the whole hour, with that hour's bar.
    fn may_open(&self, o: &Order, at: Ms) -> bool {
        self.cfg.minute_entry_symbols().contains(&o.symbol)
            || (at.rem_euclid(HOUR_MS) == 0
                && self.last_bar.get(&o.symbol) == Some(&(at - HOUR_MS)))
    }

    /// `o` as the exchange takes it, its id still without the unique part;
    /// `None` for an opening order under the symbol's minimum quantity.
    fn new_order(&self, o: &Order) -> Option<ex::NewOrder> {
        let spec = self.specs.get(&o.symbol)?;
        if !o.reduce_only && o.qty < spec.min_qty {
            return None;
        }
        let (order_type, price) = match o.kind {
            OrderKind::Limit { price } => {
                let ticks = (price / spec.price_step).round();
                (ex::OrderType::Limit, ticks * spec.price_step)
            }
            _ => (ex::OrderType::Market, 0.0),
        };
        Some(ex::NewOrder {
            client_id: format!("{ORDER_PREFIX}{}-", reason_code(o.reason)),
            symbol: spec.symbol.clone(),
            side: match o.order_side {
                OrderSide::Buy => ex::Side::Buy,
                OrderSide::Sell => ex::Side::Sell,
            },
            pside: match o.side {
                Side::Long => ex::PositionSide::Long,
                Side::Short => ex::PositionSide::Short,
            },
            qty: o.qty,
            price,
            reduce_only: o.reduce_only,
            post_only: false,
            order_type,
        })
    }

    /// The engine's open orders no longer wanted, as `(id, symbol)`, and the
    /// wanted ones not open. Orders placed by hand are left alone.
    /// Nothing of a symbol in `due` changes.
    fn difference(
        &self,
        desired: Vec<ex::NewOrder>,
        due: &BTreeSet<String>,
    ) -> (Vec<(String, String)>, Vec<ex::NewOrder>) {
        let mut missing = desired;
        let mut stale = Vec::new();
        missing.retain(|d| {
            let unsettled = |s: &String| self.specs.get(s).is_some_and(|m| m.symbol == d.symbol);
            !self.unsettled.iter().any(unsettled)
        });
        for (symbol, spec) in &self.specs {
            let held = self.state.account.positions.contains_key(symbol);
            // Without a price nothing is decided for a held symbol.
            let undecided = held && !self.prices.contains_key(symbol);
            if undecided || due.contains(symbol) || self.unsettled.contains(symbol) {
                continue;
            }
            for o in self.open_orders.iter().filter(|o| o.symbol == spec.symbol) {
                if !ours(o) {
                    continue;
                }
                let same = missing.iter().position(|d| {
                    d.symbol == o.symbol
                        && d.side == o.side
                        && d.pside == o.pside
                        && (d.price - o.price).abs() < spec.price_step / 2.0
                        && (d.qty - o.qty).abs() < spec.qty_step / 2.0
                });
                // The rest of an add already counted as a leg.
                let partly = held
                    && !self.exits.contains_key(symbol)
                    && self
                        .state
                        .opening_orders
                        .get(symbol)
                        .is_some_and(|ids| ids.contains(&o.id));
                match same {
                    Some(i) => {
                        missing.remove(i);
                    }
                    None if partly => {}
                    None => stale.push((o.id.clone(), o.symbol.clone())),
                }
            }
        }
        (stale, missing)
    }
}

/// Whether this engine placed `o`.
fn ours(o: &ex::OpenOrder) -> bool {
    let id = o.client_id.as_deref();
    id.is_some_and(|c| c.starts_with(ORDER_PREFIX))
}

fn key(o: &ex::NewOrder) -> (String, String) {
    (
        o.symbol.clone(),
        format!("{:?} {} {}", o.side, o.price, o.qty),
    )
}

fn side_of(p: ex::PositionSide) -> Side {
    match p {
        ex::PositionSide::Long => Side::Long,
        ex::PositionSide::Short => Side::Short,
    }
}

const REASONS: [(char, Reason); 8] = [
    ('e', Reason::Entry),
    ('a', Reason::Add),
    ('p', Reason::TakeProfit),
    ('t', Reason::TrailingExit),
    ('g', Reason::SignalExit),
    ('s', Reason::StopLoss),
    ('h', Reason::TimeExit),
    ('r', Reason::RiskClose),
];

fn reason_code(r: Reason) -> char {
    REASONS
        .iter()
        .find(|(_, x)| *x == r)
        .map_or('r', |(c, _)| *c)
}

fn reason_of(client_id: &str) -> Option<Reason> {
    let code = client_id.strip_prefix(ORDER_PREFIX)?.chars().next()?;
    REASONS.iter().find(|(c, _)| *c == code).map(|(_, r)| *r)
}

#[cfg(test)]
mod tests;
