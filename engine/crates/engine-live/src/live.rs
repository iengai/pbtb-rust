//! The real account a live bot trades: what the exchange says happened goes
//! into the same `Account` the backtest and paper use, `decide()` says what
//! should rest, and the difference to what does rest becomes orders.
//!
//! The exchange is the truth. Executions change the account through
//! `Account::apply_fill`; the balance is read, never computed; a position
//! that keeps differing from the exchange's is replaced by it. Nothing is
//! ordered while the two disagree.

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

/// How long the account may differ from the exchange's positions before the
/// exchange's are taken: executions are listed later than positions move.
const ADOPT_AFTER_MS: Ms = 30_000;
/// How far back each pass re-reads executions, for ones listed late.
const FILL_OVERLAP_MS: Ms = 600_000;
/// A minute decided later than this after its close opens nothing: its price
/// is gone.
const ENTRY_FRESH_MS: Ms = 30_000;
/// How long a refused order waits before it is tried again.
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

/// Why this strategy cannot trade a real account, if it cannot: the
/// mechanisms below fill inside a minute in the backtest and paper, and
/// nothing here places them.
pub fn unsupported(cfg: &StrategyConfig) -> Option<&'static str> {
    let include = cfg.universe.include.as_deref().unwrap_or_default();
    if include.is_empty() {
        return Some("universe.include must name the symbols");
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

/// What one pass over the exchange found.
#[derive(Debug, Default)]
pub struct Synced {
    pub fills: Vec<Fill>,
    /// Whether every position agrees with the exchange's.
    pub agree: bool,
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
    /// Since when a symbol's position has differed from the exchange's.
    differs_since: BTreeMap<String, Ms>,
    /// Forced exits still to be done, with the time they were decided.
    exits: BTreeMap<String, (Reason, Ms)>,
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
        let state = match saved {
            Some(s) => s,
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

    /// Reads the exchange into the account: new executions, positions,
    /// balance, open orders.
    pub async fn sync(&mut self, now: Ms) -> Result<Synced, ExchangeError> {
        let from = (self.state.fills_through_ms - FILL_OVERLAP_MS).max(self.state.started_ms);
        let listed = self
            .exchange
            .fetch_fills(None, Some(from as u64), None)
            .await?;
        let positions = self.exchange.fetch_positions().await?;
        let orders = self.exchange.fetch_open_orders().await?;
        let balance = self.exchange.fetch_balance().await?;

        let mut fills = Vec::new();
        for f in &listed {
            fills.extend(self.on_execution(f));
        }
        self.state.fills_through_ms = now;
        let keep = from - FILL_OVERLAP_MS;
        self.state.seen_fills.retain(|_, ts| *ts >= keep);
        let agree = self.compare(&positions, now);
        self.state.account.balance = balance.total_usdt;
        self.open_orders = orders;
        Ok(Synced { fills, agree })
    }

    fn on_execution(&mut self, f: &ex::Fill) -> Option<Fill> {
        let ts = f.timestamp_ms as Ms;
        if self.state.seen_fills.insert(f.id.clone(), ts).is_some() {
            return None;
        }
        let spec = self.specs.values().find(|m| m.symbol == f.symbol)?;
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
        let same_order = self.state.opening_order.get(&symbol) == Some(&f.order_id);
        if opening && same_order {
            account.extend_fill(&symbol, &x);
        } else {
            account.apply_fill(&symbol, &x);
        }
        if opening {
            self.state
                .opening_order
                .insert(symbol.clone(), f.order_id.clone());
        } else if !account.positions.contains_key(&symbol) {
            self.state.opening_order.remove(&symbol);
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
    fn compare(&mut self, positions: &[ex::Position], now: Ms) -> bool {
        let mut agree = true;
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
                agree = false;
                continue;
            }
            tracing::error!(
                %symbol,
                ours = ours.map_or(0.0, |p| p.qty),
                exchange = real.map_or(0.0, |p| p.size),
                "the position differs from the exchange's; taking the exchange's"
            );
            self.differs_since.remove(symbol);
            self.state.adopted.insert(symbol.clone(), now);
            let account = &mut self.state.account;
            match (real, account.positions.get_mut(symbol)) {
                (Some(r), Some(p)) => {
                    p.qty = r.size;
                    p.avg_price = r.entry_price;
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
                        },
                    );
                    account.last_opened_ms = now;
                }
                (None, _) => {
                    account.positions.remove(symbol);
                    account.last_exit_ms.insert(symbol.clone(), now);
                    self.state.opening_order.remove(symbol);
                }
            }
        }
        agree
    }

    /// Walks new 1m bars into the account: ranges, intraday bars, prices.
    pub fn observe(&mut self, bars: &BTreeMap<String, Vec<Candle>>, to: Ms) {
        let history = self.cfg.intraday_history();
        let account = &mut self.state.account;
        for (symbol, bars) in bars {
            for b in bars {
                if settled_by(account, symbol, b.ts) {
                    match account.positions.get_mut(symbol) {
                        Some(p) => p.observe(b.high, b.low),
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
    /// line. The newest minute is decided once: its forced exits and, while
    /// it is fresh, its entries. Returns whether a market order was sent.
    /// Call only after a [`Self::sync`] that agreed.
    pub async fn act(&mut self, now: Ms) -> Result<bool, ExchangeError> {
        let at = self.state.observed_to_ms;
        let plan = self.plan(at);
        let mut entries = Vec::new();
        if at > self.state.decided_to_ms {
            self.state.decided_to_ms = at;
            let fresh = now - at <= ENTRY_FRESH_MS;
            for o in plan.market {
                if o.reduce_only {
                    self.exits.insert(o.symbol, (o.reason, now));
                } else if fresh && self.may_open(&o, at) {
                    entries.push(o);
                }
            }
        }
        let positions = &self.state.account.positions;
        self.exits
            .retain(|s, (_, t)| positions.contains_key(s) && now - *t <= EXIT_RETRY_MS);
        self.refused.retain(|_, until| *until > now);

        let desired: Vec<ex::NewOrder> = plan
            .resting
            .iter()
            .filter(|o| !self.exits.contains_key(&o.symbol))
            .filter_map(|o| self.new_order(o))
            .collect();
        let (stale, missing) = self.difference(desired);
        let mut moved = BTreeSet::new();
        for (order, ack) in stale.iter().zip(self.exchange.cancel_orders(&stale).await) {
            match ack {
                Ok(a) if !a.already_gone => {}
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
            .filter_map(|(s, (reason, _))| {
                let p = self.state.account.positions.get(s)?;
                Some(Order {
                    symbol: s.clone(),
                    side: p.side,
                    order_side: p.side.closing(),
                    qty: p.qty,
                    kind: OrderKind::Market,
                    reduce_only: true,
                    reason: *reason,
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
                Ok(_) => {
                    sent |= o.is_market();
                    tracing::info!(
                        symbol = %o.symbol, id = %o.client_id, side = ?o.side, qty = o.qty,
                        price = o.price, market = o.is_market(), "[order]"
                    );
                }
                Err(e @ ExchangeError::Auth(_)) => return Err(e),
                Err(e @ ExchangeError::Rejected { .. }) => {
                    tracing::error!(symbol = %o.symbol, id = %o.client_id, qty = o.qty, price = o.price, "refused: {e}");
                    // A market order is decided anew each time instead.
                    if !o.is_market() {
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
    fn difference(&self, desired: Vec<ex::NewOrder>) -> (Vec<(String, String)>, Vec<ex::NewOrder>) {
        let mut missing = desired;
        let mut stale = Vec::new();
        for (symbol, spec) in &self.specs {
            let held = self.state.account.positions.contains_key(symbol);
            for o in self.open_orders.iter().filter(|o| o.symbol == spec.symbol) {
                if !o
                    .client_id
                    .as_deref()
                    .is_some_and(|c| c.starts_with(ORDER_PREFIX))
                {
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
                let partly = held && self.state.opening_order.get(symbol) == Some(&o.id);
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
