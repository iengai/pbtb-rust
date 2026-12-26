//! Paper account on live Bybit market data: the pbtb paper mode
//! (`deploy/passivbot-image-v9/pbtb_paper.py`) for the runner. A bot whose
//! API key is the word `paper` trades a simulated account whose start
//! balance is the key's secret; markets, tickers and candles come from
//! Bybit's public endpoints and the clock is the wall clock.
//!
//! The account model is passivbot's fake exchange (`fake.py` `_fill_order`,
//! as `mock_exchange.rs` ports it): per-side netting at the average entry,
//! pnl on the closing side clamped to the position, fees on the notional at
//! the market's maker / taker rate, balance += pnl - fee.
//!
//! Fill rule, the backtester's and `pbtb_paper.py`'s:
//! - a resting buy fills at its price on the first whole 1m candle opened
//!   after the order was placed whose low is below `price * (1 - buffer)`;
//!   a sell when the high is above `price * (1 + buffer)`. `buffer` is
//!   `backtest.limit_order_fill_buffer_fraction` (0 when unset). The candle
//!   the order was placed in never fills it.
//! - a limit order that already crosses the last price, and a market order,
//!   fill at the last price as taker.
//! - no partial fills.
//!
//! Funding: every settlement in the exchange's own history, whatever its
//! interval, is booked on the size held at that moment, valued at the mark
//! price. The size comes from the fills, so a settlement read late, or one
//! older than the account's funding record, is still booked right.
//!
//! Liquidation: as on a cross-margin account, once the balance and the
//! unrealised pnl at a closed minute's worst mark prices no longer cover the
//! maintenance margin (the exchange's tiers plus the taker fee to close).
//! Every position then closes at its bankruptcy price, which leaves nothing,
//! and the account trades no more.
//!
//! The closed 1m candles come from the runner's [`MinuteTap`] when it holds
//! every minute a sweep needs (line 9 publishes its REST and kline-stream
//! bars there), else from Bybit's REST kline endpoint.
//!
//! The account is saved through a [`PaperStore`] after every change, so a
//! restarted task resumes it. Its JSON is the runner's own: a Python paper
//! account (`paper_state.json`) is not read, and the runner keeps its own
//! object beside it.

use crate::paper_perp::{maintenance_margin, MarginTier, MarkCandle, MarkSpan, PerpData};
use async_trait::async_trait;
use pb_exchange_bybit::{
    Balance, CancelAck, ClosedPnl, ExchangeClient, ExchangeError, Fill, MarginMode, MarketSpec,
    NewOrder, OpenOrder, OrderResult, Position, PositionSide, Side, Ticker,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

pub const PAPER_API_KEY: &str = "paper";
pub const DEFAULT_BALANCE: f64 = 1000.0;
const ONE_MIN_MS: u64 = 60_000;
/// Resting orders are checked against closed candles at most this often.
const SWEEP_INTERVAL_MS: u64 = 10_000;
/// Funding history is asked for this long after a whole hour, the only times
/// Bybit settles at; a failed read is asked again after as long.
const FUNDING_SETTLE_MS: u64 = 60_000;
/// The most minutes one sweep tests the margin on; what a long stop left
/// behind takes several.
const MARGIN_WINDOW_MINUTES: u64 = 1000;
/// How many closed minutes may wait for their mark price: orders are placed
/// meanwhile, and a minute still without one after as many has none.
const MARGIN_LAG_MINUTES: u64 = 5;
/// The client id of the fills that close a liquidated account.
pub const LIQUIDATION: &str = "liquidation";
/// Closed 1m bars a [`MinuteTap`] keeps per symbol.
const TAP_ROWS: usize = 30;

/// Closed 1m bars the runner already read (REST or the kline stream), at
/// full precision, shared with the paper sweep: a sweep whose window they
/// cover needs no REST read.
#[derive(Clone, Default)]
pub struct MinuteTap(Arc<Mutex<HashMap<String, Vec<pb_exchange_bybit::Candle>>>>);

impl MinuteTap {
    /// Add closed bars of `symbol`, keeping the newest `TAP_ROWS`; a bar
    /// replaces a kept one at the same minute.
    pub fn publish(&self, symbol: &str, rows: &[pb_exchange_bybit::Candle]) {
        if rows.is_empty() {
            return;
        }
        let mut map = self.0.lock().expect("tap");
        let kept = map.entry(symbol.to_string()).or_default();
        let mut by_ts: BTreeMap<u64, pb_exchange_bybit::Candle> =
            kept.iter().map(|c| (c[0] as u64, *c)).collect();
        by_ts.extend(rows.iter().map(|c| (c[0] as u64, *c)));
        let skip = by_ts.len().saturating_sub(TAP_ROWS);
        *kept = by_ts.into_values().skip(skip).collect();
    }

    /// The bars of `symbol` for every minute from `since` through
    /// `last_closed`, or `None` when one is missing.
    fn covering(
        &self,
        symbol: &str,
        since: u64,
        last_closed: u64,
    ) -> Option<Vec<pb_exchange_bybit::Candle>> {
        let map = self.0.lock().expect("tap");
        let rows: Vec<pb_exchange_bybit::Candle> = map
            .get(symbol)?
            .iter()
            .filter(|c| (since..=last_closed).contains(&(c[0] as u64)))
            .copied()
            .collect();
        let want = ((last_closed - since) / ONE_MIN_MS + 1) as usize;
        let whole = rows.len() == want
            && rows
                .iter()
                .enumerate()
                .all(|(i, c)| c[0] as u64 == since + i as u64 * ONE_MIN_MS);
        whole.then_some(rows)
    }
}

/// `pbtb_prepare.py`'s match: a key typed `Paper` on a phone is still one.
pub fn is_paper_key(key: &str) -> bool {
    key.trim().eq_ignore_ascii_case(PAPER_API_KEY)
}

/// The start balance a paper key's secret stands for: a positive number,
/// else [`DEFAULT_BALANCE`] (`pbtb_prepare.py`).
pub fn starting_balance(secret: &str) -> f64 {
    match secret.trim().parse::<f64>() {
        Ok(v) if v.is_finite() && v > 0.0 => v,
        _ => DEFAULT_BALANCE,
    }
}

/// Where the account is kept between tasks.
#[async_trait]
pub trait PaperStore: Send + Sync {
    /// The saved account, `None` when there is none yet. Any other failure
    /// is an error: starting a new account over an unreadable one would
    /// overwrite it on the first save.
    async fn load(&self) -> anyhow::Result<Option<String>>;
    async fn save(&self, text: String) -> anyhow::Result<()>;
}

/// `s3://<bucket>/<key>`.
pub struct S3Store {
    client: aws_sdk_s3::Client,
    bucket: String,
    key: String,
}

impl S3Store {
    pub fn new(client: aws_sdk_s3::Client, bucket: String, key: String) -> Self {
        Self {
            client,
            bucket,
            key,
        }
    }
}

#[async_trait]
impl PaperStore for S3Store {
    async fn load(&self) -> anyhow::Result<Option<String>> {
        match self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(&self.key)
            .send()
            .await
        {
            Ok(out) => {
                let bytes = out.body.collect().await?.into_bytes();
                Ok(Some(String::from_utf8(bytes.to_vec())?))
            }
            Err(e) => {
                if e.as_service_error().is_some_and(|s| s.is_no_such_key()) {
                    Ok(None)
                } else {
                    Err(anyhow::anyhow!(
                        "s3://{}/{}: {}",
                        self.bucket,
                        self.key,
                        aws_sdk_s3::error::DisplayErrorContext(e)
                    ))
                }
            }
        }
    }

    async fn save(&self, text: String) -> anyhow::Result<()> {
        self.client
            .put_object()
            .bucket(&self.bucket)
            .key(&self.key)
            .content_type("application/json")
            .body(text.into_bytes().into())
            .send()
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "s3://{}/{}: {}",
                    self.bucket,
                    self.key,
                    aws_sdk_s3::error::DisplayErrorContext(e)
                )
            })?;
        Ok(())
    }
}

/// An in-memory store (tests, and a paper run without S3).
#[derive(Default)]
pub struct MemoryStore {
    pub text: Mutex<Option<String>>,
}

#[async_trait]
impl PaperStore for MemoryStore {
    async fn load(&self) -> anyhow::Result<Option<String>> {
        Ok(self.text.lock().expect("store lock").clone())
    }
    async fn save(&self, text: String) -> anyhow::Result<()> {
        *self.text.lock().expect("store lock") = Some(text);
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaperOrder {
    pub id: String,
    pub client_id: String,
    pub symbol: String,
    pub side: Side,
    pub pside: PositionSide,
    pub qty: f64,
    pub price: f64,
    pub reduce_only: bool,
    pub created_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaperFill {
    pub id: String,
    pub order_id: String,
    pub client_id: String,
    pub symbol: String,
    pub side: Side,
    pub pside: PositionSide,
    pub qty: f64,
    pub price: f64,
    pub pnl: f64,
    pub fee: f64,
    pub is_maker: bool,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaperPosition {
    pub symbol: String,
    pub pside: PositionSide,
    pub size: f64,
    pub entry_price: f64,
}

/// One funding settlement booked on a position.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaperFunding {
    pub symbol: String,
    pub pside: PositionSide,
    pub size: f64,
    /// Mark price at the settlement.
    pub price: f64,
    pub rate: f64,
    /// What the position paid; negative when it received.
    pub paid: f64,
    pub timestamp_ms: u64,
}

/// The saved account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaperState {
    pub started_ms: u64,
    pub starting_balance: f64,
    pub balance_total: f64,
    pub realized_pnl: f64,
    pub realized_fees: f64,
    pub positions: Vec<PaperPosition>,
    pub open_orders: Vec<PaperOrder>,
    pub fills: Vec<PaperFill>,
    pub next_order_id: u64,
    pub next_trade_id: u64,
    /// Per symbol: the open time of the first 1m candle not yet swept.
    pub swept_until: BTreeMap<String, u64>,
    #[serde(default)]
    pub funding: Vec<PaperFunding>,
    /// Per symbol, the newest settlement accounted for. A symbol without one
    /// owes from its first fill.
    #[serde(default)]
    pub funding_through: BTreeMap<String, u64>,
    /// Sum of `funding[].paid`.
    #[serde(default)]
    pub funding_paid: f64,
    /// The open time of the first minute whose margin is not yet tested; 0
    /// until the first sweep that has markets sets it.
    #[serde(default)]
    pub margin_from: u64,
    /// When the account was liquidated.
    #[serde(default)]
    pub liquidated_ms: Option<u64>,
}

impl PaperState {
    pub fn new(balance: f64, now_ms: u64) -> Self {
        Self {
            started_ms: now_ms,
            starting_balance: balance,
            balance_total: balance,
            realized_pnl: 0.0,
            realized_fees: 0.0,
            positions: Vec::new(),
            open_orders: Vec::new(),
            fills: Vec::new(),
            next_order_id: 1,
            next_trade_id: 1,
            swept_until: BTreeMap::new(),
            funding: Vec::new(),
            funding_through: BTreeMap::new(),
            funding_paid: 0.0,
            margin_from: 0,
            liquidated_ms: None,
        }
    }

    fn position_mut(&mut self, symbol: &str, pside: PositionSide) -> &mut PaperPosition {
        let i = match self
            .positions
            .iter()
            .position(|p| p.symbol == symbol && p.pside == pside)
        {
            Some(i) => i,
            None => {
                self.positions.push(PaperPosition {
                    symbol: symbol.to_string(),
                    pside,
                    size: 0.0,
                    entry_price: 0.0,
                });
                self.positions.len() - 1
            }
        };
        &mut self.positions[i]
    }

    fn position_size(&self, symbol: &str, pside: PositionSide) -> f64 {
        self.positions
            .iter()
            .find(|p| p.symbol == symbol && p.pside == pside)
            .map_or(0.0, |p| p.size)
    }

    /// When the side last changed. The runner anchors a trailing position on
    /// it once the fill is older than the fill lookback it loads.
    fn last_fill_ms(&self, symbol: &str, pside: PositionSide) -> Option<u64> {
        self.fills
            .iter()
            .filter(|f| f.symbol == symbol && f.pside == pside)
            .map(|f| f.timestamp_ms)
            .max()
    }

    /// The size `symbol` held just before `ts`, from the fills.
    fn size_at(&self, symbol: &str, pside: PositionSide, ts: u64) -> f64 {
        let size = self
            .fills
            .iter()
            .filter(|f| f.symbol == symbol && f.pside == pside && f.timestamp_ms < ts)
            .fold(0.0_f64, |size, f| {
                if increases(f.pside, f.side) {
                    size + f.qty
                } else {
                    (size - f.qty).max(0.0)
                }
            });
        if size < DUST_SIZE {
            0.0
        } else {
            size
        }
    }

    /// The settlement after which `symbol` may still owe funding; `None`
    /// when nothing was held since the newest one accounted for.
    fn owes_funding_after(&self, symbol: &str) -> Option<u64> {
        let mut fills = self.fills.iter().filter(|f| f.symbol == symbol);
        let Some(&after) = self.funding_through.get(symbol) else {
            return fills.map(|f| f.timestamp_ms).min();
        };
        let held = PSIDES.iter().any(|&p| self.size_at(symbol, p, after) > 0.0);
        (held || fills.any(|f| f.timestamp_ms >= after)).then_some(after)
    }

    /// Whether a resting order of `symbol` may still fill on a candle that
    /// opened before `ts`.
    fn unswept_before(&self, symbol: &str, ts: u64) -> bool {
        let swept = self.swept_until.get(symbol).copied().unwrap_or(0);
        self.open_orders
            .iter()
            .any(|o| o.symbol == symbol && o.first_candle().max(swept) < ts)
    }

    /// Book the settlement of `symbol` at `ts` on what it held then: a
    /// positive rate moves money from longs to shorts.
    pub fn settle_funding(&mut self, symbol: &str, ts: u64, rate: f64, mark: f64, c_mult: f64) {
        for pside in PSIDES {
            let size = self.size_at(symbol, pside, ts);
            if size == 0.0 {
                continue;
            }
            let sign = match pside {
                PositionSide::Long => 1.0,
                PositionSide::Short => -1.0,
            };
            let paid = sign * size * mark * c_mult * rate;
            self.balance_total -= paid;
            self.funding_paid += paid;
            self.funding.push(PaperFunding {
                symbol: symbol.to_string(),
                pside,
                size,
                price: mark,
                rate,
                paid,
                timestamp_ms: ts,
            });
            tracing::info!(symbol, ?pside, size, mark, rate, paid, "[paper] funding");
        }
        self.funding_through.insert(symbol.to_string(), ts);
    }

    /// The mark prices that liquidate the account in the minute opened at
    /// `minute`, by symbol; `None` when it stands. Each symbol counts at the
    /// worse end of its candle, all of them at once; a side that filled in
    /// this minute counts at the close, since the candle may hold prices from
    /// before it. A minute that ended before a side's last fill stands: what
    /// was held in it is not what is held now. A symbol without a mark price
    /// is left out.
    fn breach(
        &self,
        minute: u64,
        marks: &HashMap<String, HashMap<u64, MarkCandle>>,
        rules: &HashMap<String, MarginRule>,
    ) -> Option<BTreeMap<String, f64>> {
        let filled_later = |p: &PaperPosition| {
            self.last_fill_ms(&p.symbol, p.pside)
                .is_some_and(|t| t >= minute + ONE_MIN_MS)
        };
        if self.positions.iter().any(filled_later) {
            return None;
        }
        let mut margin = self.balance_total;
        let mut prices = BTreeMap::new();
        for p in &self.positions {
            if prices.contains_key(&p.symbol) {
                continue;
            }
            let mark = marks.get(&p.symbol).and_then(|m| m.get(&minute));
            let (Some(c), Some(rule)) = (mark, rules.get(&p.symbol)) else {
                continue;
            };
            let settled = |p: &PaperPosition| {
                self.last_fill_ms(&p.symbol, p.pside)
                    .is_none_or(|t| t < minute)
            };
            let spare = |price: f64| -> f64 {
                self.positions
                    .iter()
                    .filter(|q| q.symbol == p.symbol)
                    .map(|q| {
                        let at = if settled(q) { price } else { c[4] };
                        q.unrealized(at, rule.c_mult) - rule.margin(q.size, at)
                    })
                    .sum()
            };
            let (at_high, at_low) = (spare(c[2]), spare(c[3]));
            let (worst, price) = if at_high < at_low {
                (at_high, c[2])
            } else {
                (at_low, c[3])
            };
            margin += worst;
            prices.insert(p.symbol.clone(), price);
        }
        (margin <= 0.0 && !prices.is_empty()).then_some(prices)
    }

    /// Close everything at the prices that leave nothing: what the account is
    /// worth at `prices` is taken from the positions in proportion to their
    /// maintenance margin. A symbol without a price stays listed on the dead
    /// account.
    fn liquidate(
        &mut self,
        ts: u64,
        prices: &BTreeMap<String, f64>,
        rules: &HashMap<String, MarginRule>,
        specs: &HashMap<String, MarketSpec>,
    ) {
        self.open_orders.clear();
        let held: Vec<(PaperPosition, f64, f64)> = self
            .positions
            .iter()
            .filter_map(|p| {
                let (price, rule) = (*prices.get(&p.symbol)?, rules.get(&p.symbol)?);
                Some((
                    p.clone(),
                    p.unrealized(price, rule.c_mult),
                    rule.margin(p.size, price),
                ))
            })
            .collect();
        let equity = self.balance_total + held.iter().map(|h| h.1).sum::<f64>();
        let margin: f64 = held.iter().map(|h| h.2).sum();
        for (p, unrealized, own) in held {
            let Some(spec) = specs.get(&p.symbol) else {
                continue;
            };
            let per_unit =
                (unrealized - equity * own / margin) / (p.size * rules[&p.symbol].c_mult);
            // What the close nets, pnl less its taker fee, is `per_unit`.
            let (side, price) = match p.pside {
                PositionSide::Long => (
                    Side::Sell,
                    (p.entry_price + per_unit) / (1.0 - spec.taker_fee),
                ),
                PositionSide::Short => (
                    Side::Buy,
                    (p.entry_price - per_unit) / (1.0 + spec.taker_fee),
                ),
            };
            let order = PaperOrder {
                id: self.next_order_id.to_string(),
                client_id: LIQUIDATION.into(),
                symbol: p.symbol.clone(),
                side,
                pside: p.pside,
                qty: p.size,
                price,
                reduce_only: true,
                created_ms: ts,
            };
            self.next_order_id += 1;
            self.fill(&order, price, false, spec, ts);
            tracing::error!(symbol = %p.symbol, pside = ?p.pside, qty = p.size, mark = prices[&p.symbol], price, "[paper] liquidated");
        }
        self.balance_total = 0.0;
        self.liquidated_ms = Some(ts);
    }

    /// `_fill_order` (fake.py): netting, pnl, fee, balance, one trade. The
    /// size is kept on the market's quantity step, as an exchange keeps it:
    /// float sums of steps (0.8 + 0.9 + 1.6) would otherwise leave a dust
    /// position after the close that holds a slot.
    pub fn fill(
        &mut self,
        order: &PaperOrder,
        price: f64,
        maker: bool,
        spec: &MarketSpec,
        ts: u64,
    ) {
        let qty = order.qty.abs();
        let c_mult = c_mult(spec);
        let increases = increases(order.pside, order.side);
        let pos = self.position_mut(&order.symbol, order.pside);
        let mut pnl = 0.0;
        if increases {
            let new_size = pos.size + qty;
            pos.entry_price = if new_size == 0.0 {
                0.0
            } else {
                (pos.entry_price * pos.size + price * qty) / new_size
            };
            pos.size = on_step(new_size, spec.qty_step);
        } else {
            let close_qty = pos.size.min(qty);
            pnl = match order.pside {
                PositionSide::Long => (price - pos.entry_price) * close_qty * c_mult,
                PositionSide::Short => (pos.entry_price - price) * close_qty * c_mult,
            };
            pos.size = on_step((pos.size - close_qty).max(0.0), spec.qty_step);
            if pos.size == 0.0 {
                pos.entry_price = 0.0;
            }
        }
        self.positions.retain(|p| p.size != 0.0);
        let rate = if maker {
            spec.maker_fee
        } else {
            spec.taker_fee
        };
        let fee = price * qty * c_mult * rate;
        self.realized_pnl += pnl;
        self.realized_fees += fee;
        self.balance_total += pnl - fee;
        let id = self.next_trade_id.to_string();
        self.next_trade_id += 1;
        self.fills.push(PaperFill {
            id,
            order_id: order.id.clone(),
            client_id: order.client_id.clone(),
            symbol: order.symbol.clone(),
            side: order.side,
            pside: order.pside,
            qty,
            price,
            pnl,
            fee,
            is_maker: maker,
            timestamp_ms: ts,
        });
    }

    /// Fill the resting orders of `symbol` from its closed 1m candles
    /// (ascending). True when the account changed.
    pub fn sweep_symbol(
        &mut self,
        symbol: &str,
        candles: &[pb_exchange_bybit::Candle],
        last_closed_ms: u64,
        buffer: f64,
        spec: &MarketSpec,
    ) -> bool {
        let mut changed = false;
        for c in candles {
            let ts = c[0] as u64;
            if ts > last_closed_ms || ts < self.swept_until.get(symbol).copied().unwrap_or(0) {
                continue;
            }
            let (high, low) = (c[2], c[3]);
            let hits: Vec<PaperOrder> = self
                .open_orders
                .iter()
                .filter(|o| o.symbol == symbol)
                .filter(|o| ts >= o.first_candle())
                .filter(|o| match o.side {
                    Side::Buy => low < o.price * (1.0 - buffer),
                    Side::Sell => high > o.price * (1.0 + buffer),
                })
                .cloned()
                .collect();
            for o in hits {
                self.open_orders.retain(|x| x.id != o.id);
                self.fill(&o, o.price, true, spec, ts + ONE_MIN_MS - 1);
                tracing::info!(symbol, side = ?o.side, pside = ?o.pside, qty = o.qty, price = o.price, "[paper] filled");
            }
            self.swept_until.insert(symbol.to_string(), ts + ONE_MIN_MS);
            changed = true;
        }
        changed
    }
}

impl PaperOrder {
    /// Open time of the first candle that may fill it.
    fn first_candle(&self) -> u64 {
        self.created_ms / ONE_MIN_MS * ONE_MIN_MS + ONE_MIN_MS
    }
}

impl PaperPosition {
    fn unrealized(&self, price: f64, c_mult: f64) -> f64 {
        let gain = match self.pside {
            PositionSide::Long => price - self.entry_price,
            PositionSide::Short => self.entry_price - price,
        };
        gain * self.size * c_mult
    }
}

const PSIDES: [PositionSide; 2] = [PositionSide::Long, PositionSide::Short];

fn increases(pside: PositionSide, side: Side) -> bool {
    matches!(
        (pside, side),
        (PositionSide::Long, Side::Buy) | (PositionSide::Short, Side::Sell)
    )
}

/// The open time of the last minute closed at `now`.
fn last_closed(now: u64) -> u64 {
    (now / ONE_MIN_MS * ONE_MIN_MS).saturating_sub(ONE_MIN_MS)
}

fn c_mult(spec: &MarketSpec) -> f64 {
    if spec.contract_size > 0.0 {
        spec.contract_size
    } else {
        1.0
    }
}

/// What a symbol's positions must keep covered.
#[derive(Debug, Clone)]
struct MarginRule {
    tiers: Vec<MarginTier>,
    taker_fee: f64,
    c_mult: f64,
}

impl MarginRule {
    /// Maintenance margin of `size` at `price`, with the fee to close it.
    fn margin(&self, size: f64, price: f64) -> f64 {
        let value = size * price * self.c_mult;
        maintenance_margin(&self.tiers, value) + value * self.taker_fee
    }
}

/// The mark candles of a run of closed minutes, for every symbol that may be
/// held in it.
struct MarginWindow {
    from: u64,
    through: u64,
    marks: HashMap<String, HashMap<u64, MarkCandle>>,
    rules: HashMap<String, MarginRule>,
}

/// `x` on the nearest multiple of `step`, rounded to the step's own decimal
/// places (0.25 has two); `x` itself when `step` is not positive.
fn on_step(x: f64, step: f64) -> f64 {
    if !(step > 0.0 && step.is_finite()) {
        return x;
    }
    let scale = (0..=12)
        .map(|d| 10f64.powi(d))
        .find(|scale| {
            let scaled = step * scale;
            (scaled - scaled.round()).abs() <= 1e-9 * scaled.max(1.0)
        })
        .unwrap_or(1e12);
    ((x / step).round() * step * scale).round() / scale
}

/// A stored size below this is float dust, not a position; no market's
/// step is this small.
const DUST_SIZE: f64 = 1e-9;

/// The paper exchange: public Bybit data, simulated account.
pub struct PaperExchange {
    public: Arc<dyn ExchangeClient>,
    perp: Arc<dyn PerpData>,
    store: Arc<dyn PaperStore>,
    state: tokio::sync::Mutex<PaperState>,
    markets: Mutex<HashMap<String, MarketSpec>>,
    prices: Mutex<HashMap<String, f64>>,
    buffer: f64,
    wall: Arc<dyn Fn() -> u64 + Send + Sync>,
    last_sweep_ms: Mutex<u64>,
    /// Per symbol, when its funding history is asked for next.
    funding_due_ms: Mutex<HashMap<String, u64>>,
    tiers: Mutex<HashMap<String, Vec<MarginTier>>>,
    /// Runs once the liquidated account is saved.
    on_liquidated: Box<dyn Fn() + Send + Sync>,
    tap: MinuteTap,
}

impl PaperExchange {
    /// Resume the stored account, or start one at `balance`.
    pub async fn open(
        public: Arc<dyn ExchangeClient>,
        perp: Arc<dyn PerpData>,
        store: Arc<dyn PaperStore>,
        balance: f64,
        buffer: f64,
        wall: Arc<dyn Fn() -> u64 + Send + Sync>,
    ) -> anyhow::Result<Self> {
        let state = match store.load().await? {
            Some(text) => {
                // Exact float parsing: the workspace's serde_json is built
                // without `float_roundtrip` (D8), so a plain parse would move
                // the balance by an ulp on every restart.
                let mut s: PaperState =
                    serde_json::from_value(crate::jsonexact::parse_exact(&text)?)?;
                s.positions.retain(|p| p.size.abs() >= DUST_SIZE);
                tracing::info!(
                    balance = s.balance_total,
                    positions = s.positions.len(),
                    open_orders = s.open_orders.len(),
                    fills = s.fills.len(),
                    "[paper] resumed account"
                );
                s
            }
            None => {
                tracing::info!(balance, "[paper] new account");
                PaperState::new(balance, wall())
            }
        };
        Ok(Self {
            public,
            perp,
            store,
            state: tokio::sync::Mutex::new(state),
            markets: Mutex::new(HashMap::new()),
            prices: Mutex::new(HashMap::new()),
            buffer: buffer.max(0.0),
            wall,
            last_sweep_ms: Mutex::new(0),
            funding_due_ms: Mutex::new(HashMap::new()),
            tiers: Mutex::new(HashMap::new()),
            on_liquidated: Box::new(|| {}),
            tap: MinuteTap::default(),
        })
    }

    /// What to do once the account is liquidated and saved.
    pub fn on_liquidated(mut self, f: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_liquidated = Box::new(f);
        self
    }

    /// The tap the runner publishes its closed 1m bars into.
    pub fn minute_tap(&self) -> MinuteTap {
        self.tap.clone()
    }

    pub async fn state(&self) -> PaperState {
        self.state.lock().await.clone()
    }

    fn spec(&self, symbol: &str) -> Option<MarketSpec> {
        self.markets.lock().expect("markets").get(symbol).cloned()
    }

    async fn save(&self, st: &PaperState) {
        match serde_json::to_string(st) {
            Ok(text) => {
                if let Err(e) = self.store.save(text).await {
                    tracing::warn!(error = %format!("{e:#}"), "[paper] account save failed");
                }
            }
            Err(e) => tracing::warn!(error = %e, "[paper] account encode failed"),
        }
    }

    /// Bring the account up to the last closed minute: fill resting orders
    /// from its 1m candles, test its margin, book its funding.
    async fn sweep(&self, force: bool) -> Result<(), ExchangeError> {
        let now = (self.wall)();
        {
            let mut last = self.last_sweep_ms.lock().expect("sweep");
            if !force && now.saturating_sub(*last) < SWEEP_INTERVAL_MS {
                return Ok(());
            }
            *last = now;
        }
        let mut st = self.state.lock().await;
        if st.liquidated_ms.is_some() {
            return Ok(());
        }
        let last_closed = last_closed(now);
        let mut changed = false;
        loop {
            let from = st.margin_from;
            changed |= self.sweep_window(&mut st, last_closed).await;
            if st.liquidated_ms.is_some() {
                self.save(&st).await;
                (self.on_liquidated)();
                return Ok(());
            }
            // One window reaches the present but after a long stop.
            if st.margin_from == from || st.margin_from > last_closed {
                break;
            }
        }
        changed |= self.settle_due_funding(&mut st, now).await;
        if changed {
            self.save(&st).await;
        }
        Ok(())
    }

    /// [`Self::sweep`] over the next run of minutes, margin and fills in the
    /// order of the minutes. True when the account changed.
    async fn sweep_window(&self, st: &mut PaperState, last_closed: u64) -> bool {
        let mut candles = self.order_candles(st, last_closed).await;
        let window = self.margin_window(st, last_closed).await;
        // The fills of a minute wait until its margin can be tested.
        let through = match &window {
            Ok(Some(w)) => w.through,
            Ok(None) => last_closed,
            Err(e) => {
                tracing::warn!(error = %e, "[paper] margin not tested");
                st.margin_from.saturating_sub(ONE_MIN_MS)
            }
        };
        let window = window.ok().flatten();
        for (_, _, rows) in &mut candles {
            rows.retain(|c| c[0] as u64 <= through);
        }
        let mut minutes: Vec<u64> = candles
            .iter()
            .flat_map(|(_, _, rows)| rows.iter().map(|c| c[0] as u64))
            .collect();
        if let Some(w) = &window {
            minutes.extend((w.from..=w.through).step_by(ONE_MIN_MS as usize));
        }
        minutes.sort_unstable();
        minutes.dedup();
        let mut changed = false;
        for minute in minutes {
            // Before the minute's fills: a take-profit never rescues a
            // minute that liquidates.
            if let Some(w) = window.as_ref().filter(|w| minute >= w.from) {
                if let Some(prices) = st.breach(minute, &w.marks, &w.rules) {
                    let specs = self.markets.lock().expect("markets").clone();
                    st.liquidate(minute + ONE_MIN_MS - 1, &prices, &w.rules, &specs);
                    return true;
                }
            }
            for (symbol, spec, rows) in &candles {
                let row = rows.partition_point(|c| (c[0] as u64) < minute);
                if let Some(c) = rows.get(row).filter(|c| c[0] as u64 == minute) {
                    changed |= st.sweep_symbol(
                        symbol,
                        std::slice::from_ref(c),
                        last_closed,
                        self.buffer,
                        spec,
                    );
                }
            }
        }
        if let Some(w) = window {
            st.margin_from = w.through + ONE_MIN_MS;
            changed |= !st.positions.is_empty();
        }
        changed
    }

    /// An error while more than `allowed` of the minutes closed at the last
    /// sweep wait for their margin test, and with them their fills.
    fn caught_up(&self, st: &PaperState, allowed: u64) -> Result<(), ExchangeError> {
        let swept = *self.last_sweep_ms.lock().expect("sweep");
        let waiting = (last_closed(swept) + ONE_MIN_MS).saturating_sub(st.margin_from);
        if st.margin_from > 0 && waiting > allowed * ONE_MIN_MS {
            return Err(ExchangeError::Network(format!(
                "paper account is {} min behind: mark prices unavailable",
                waiting / ONE_MIN_MS
            )));
        }
        Ok(())
    }

    /// The closed candles the resting orders have not met yet, by symbol. A
    /// symbol whose candles cannot be read is left out and asked again.
    async fn order_candles(
        &self,
        st: &PaperState,
        last_closed: u64,
    ) -> Vec<(String, MarketSpec, Vec<pb_exchange_bybit::Candle>)> {
        let mut symbols: Vec<String> = st.open_orders.iter().map(|o| o.symbol.clone()).collect();
        symbols.sort();
        symbols.dedup();
        let mut out = Vec::new();
        for symbol in symbols {
            let Some(spec) = self.spec(&symbol) else {
                continue;
            };
            let first_eligible = st
                .open_orders
                .iter()
                .filter(|o| o.symbol == symbol)
                .map(PaperOrder::first_candle)
                .min()
                .unwrap_or(u64::MAX);
            let since = first_eligible.max(st.swept_until.get(&symbol).copied().unwrap_or(0));
            if since > last_closed {
                continue;
            }
            let candles = match self.tap.covering(&symbol, since, last_closed) {
                Some(c) => c,
                None => match self
                    .public
                    .fetch_ohlcv(&symbol, "1m", Some(since), 1000)
                    .await
                {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::warn!(%symbol, error = %e, "[paper] candles unavailable");
                        continue;
                    }
                },
            };
            out.push((symbol, spec, candles));
        }
        out
    }

    /// The closed minutes whose margin is not tested yet, with what the test
    /// needs; `None` when there are none, an error when some of it cannot be
    /// read yet.
    async fn margin_window(
        &self,
        st: &mut PaperState,
        last_closed: u64,
    ) -> Result<Option<MarginWindow>, ExchangeError> {
        if self.markets.lock().expect("markets").is_empty() {
            return Ok(None);
        }
        if st.margin_from == 0 || (st.positions.is_empty() && st.open_orders.is_empty()) {
            st.margin_from = last_closed + ONE_MIN_MS;
            return Ok(None);
        }
        let from = st.margin_from;
        if from > last_closed {
            return Ok(None);
        }
        let through = last_closed.min(from + (MARGIN_WINDOW_MINUTES - 1) * ONE_MIN_MS);
        let mut symbols: Vec<String> = st.positions.iter().map(|p| p.symbol.clone()).collect();
        if through > from {
            // A resting order may open a position that a later minute tests.
            symbols.extend(st.open_orders.iter().map(|o| o.symbol.clone()));
        }
        symbols.sort();
        symbols.dedup();
        let mut window = MarginWindow {
            from,
            through,
            marks: HashMap::new(),
            rules: HashMap::new(),
        };
        for symbol in symbols {
            // No market: the exchange has delisted it, and has no mark price.
            let Some(spec) = self.spec(&symbol) else {
                continue;
            };
            let tiers = self.margin_tiers(&symbol).await?;
            let marks = self
                .perp
                .mark_candles(&symbol, MarkSpan::Minute, from, through)
                .await?;
            // Minutes missing at the end may be published yet.
            let next = marks.last().map_or(from, |c| c[0] as u64 + ONE_MIN_MS);
            if next + MARGIN_LAG_MINUTES * ONE_MIN_MS > last_closed {
                if next == from {
                    return Err(ExchangeError::Other(format!("no mark price of {symbol}")));
                }
                window.through = window.through.min(next - ONE_MIN_MS);
            }
            let rule = MarginRule {
                tiers,
                taker_fee: spec.taker_fee,
                c_mult: c_mult(&spec),
            };
            window.rules.insert(symbol.clone(), rule);
            let by_minute = marks.into_iter().map(|c| (c[0] as u64, c)).collect();
            window.marks.insert(symbol, by_minute);
        }
        Ok(Some(window))
    }

    async fn margin_tiers(&self, symbol: &str) -> Result<Vec<MarginTier>, ExchangeError> {
        if let Some(t) = self.tiers.lock().expect("tiers").get(symbol) {
            return Ok(t.clone());
        }
        let tiers = self.perp.margin_tiers(symbol).await?;
        self.tiers
            .lock()
            .expect("tiers")
            .insert(symbol.to_string(), tiers.clone());
        Ok(tiers)
    }

    /// Book the settlements published since the last ones, for every symbol
    /// held in between. True when the account changed.
    async fn settle_due_funding(&self, st: &mut PaperState, now: u64) -> bool {
        const HOUR_MS: u64 = 60 * ONE_MIN_MS;
        let hour = now.saturating_sub(FUNDING_SETTLE_MS) / HOUR_MS * HOUR_MS;
        let symbols: std::collections::BTreeSet<String> =
            st.fills.iter().map(|f| f.symbol.clone()).collect();
        let mut changed = false;
        for symbol in symbols {
            let due = |at: u64| {
                self.funding_due_ms
                    .lock()
                    .expect("funding")
                    .insert(symbol.clone(), at);
            };
            let next = self
                .funding_due_ms
                .lock()
                .expect("funding")
                .get(&symbol)
                .copied();
            if next.is_some_and(|at| now < at) {
                continue;
            }
            let Some(after) = st.owes_funding_after(&symbol).filter(|&a| a < hour) else {
                due(hour + HOUR_MS + FUNDING_SETTLE_MS);
                continue;
            };
            match self.settle_symbol(st, &symbol, after, hour).await {
                Ok(settled) => {
                    changed |= settled;
                    due(hour + HOUR_MS + FUNDING_SETTLE_MS);
                }
                Err(e) => {
                    tracing::warn!(%symbol, error = %e, "[paper] funding not settled");
                    due(now + FUNDING_SETTLE_MS);
                }
            }
        }
        changed
    }

    /// Book `symbol`'s settlements after `after`, through `hour`, oldest
    /// first; what a failure leaves is still owed.
    async fn settle_symbol(
        &self,
        st: &mut PaperState,
        symbol: &str,
        after: u64,
        hour: u64,
    ) -> Result<bool, ExchangeError> {
        if st.unswept_before(symbol, hour) {
            return Err(ExchangeError::Other(
                "resting orders not swept up to the settlement".into(),
            ));
        }
        let rates = self.perp.funding(symbol, after, hour).await?;
        let (Some(first), Some(last)) = (rates.first(), rates.last()) else {
            return Ok(false);
        };
        let span = MarkSpan::Hour.ms();
        let marks = self
            .perp
            .mark_candles(symbol, MarkSpan::Hour, first.0 / span * span, last.0)
            .await?;
        // A candle opens at the mark price of the settlement on its hour.
        let mut opens = Vec::with_capacity(rates.len());
        for (ts, rate) in rates {
            let mark = marks
                .iter()
                .find(|c| c[0] as u64 == ts / span * span)
                .map(|c| c[1])
                .ok_or_else(|| ExchangeError::Other(format!("no mark price at {ts}")))?;
            opens.push((ts, rate, mark));
        }
        let c_mult = self.spec(symbol).map_or(1.0, |s| c_mult(&s));
        for (ts, rate, mark) in opens {
            st.settle_funding(symbol, ts, rate, mark, c_mult);
        }
        Ok(true)
    }

    async fn last_price(&self, symbol: &str) -> Result<f64, ExchangeError> {
        if let Some(p) = self.prices.lock().expect("prices").get(symbol).copied() {
            return Ok(p);
        }
        // The public client directly: the caller holds the account lock,
        // which `fetch_tickers`'s sweep would take again.
        let tickers = self.public.fetch_tickers().await?;
        if let Some(t) = tickers.iter().find(|t| t.symbol == symbol && t.last > 0.0) {
            self.prices
                .lock()
                .expect("prices")
                .insert(symbol.to_string(), t.last);
        }
        tickers
            .iter()
            .find(|t| t.symbol == symbol)
            .map(|t| t.last)
            .ok_or_else(|| ExchangeError::Rejected {
                code: "paper_no_price".into(),
                msg: format!("no last price for {symbol}"),
            })
    }

    /// `create_order` of the paper client: a crossing limit is a market
    /// order; a market order fills at the last price as taker.
    async fn create_one(&self, st: &mut PaperState, o: &NewOrder) -> OrderResult<OpenOrder> {
        let spec = self
            .spec(&o.symbol)
            .ok_or_else(|| ExchangeError::Rejected {
                code: "paper_unknown_symbol".into(),
                msg: format!("unknown symbol {}", o.symbol),
            })?;
        let qty = o.qty.abs();
        if o.reduce_only {
            let opens = matches!(
                (o.pside, o.side),
                (PositionSide::Long, Side::Buy) | (PositionSide::Short, Side::Sell)
            );
            if opens || qty > st.position_size(&o.symbol, o.pside) + 1e-12 {
                return Err(ExchangeError::Rejected {
                    code: "110017".into(),
                    msg: format!(
                        "paper: reduce-only order exceeds the {:?} position",
                        o.pside
                    ),
                });
            }
        }
        let last = self.last_price(&o.symbol).await?;
        let crosses = match o.side {
            Side::Buy => o.price >= last,
            Side::Sell => o.price <= last,
        };
        let now = (self.wall)();
        let id = st.next_order_id.to_string();
        st.next_order_id += 1;
        let market = o.is_market() || crosses;
        let order = PaperOrder {
            id: id.clone(),
            client_id: o.client_id.clone(),
            symbol: o.symbol.clone(),
            side: o.side,
            pside: o.pside,
            qty,
            price: if market { last } else { o.price },
            reduce_only: o.reduce_only,
            created_ms: now,
        };
        let ack = OpenOrder {
            id,
            client_id: Some(o.client_id.clone()),
            symbol: o.symbol.clone(),
            side: o.side,
            pside: o.pside,
            qty,
            price: order.price,
            reduce_only: o.reduce_only,
            created_ms: Some(now),
        };
        if market {
            st.fill(&order, last, false, &spec, now);
            tracing::info!(symbol = %o.symbol, side = ?o.side, pside = ?o.pside, qty, price = last, "[paper] filled as taker");
        } else {
            st.open_orders.push(order);
        }
        Ok(ack)
    }
}

#[async_trait]
impl ExchangeClient for PaperExchange {
    async fn sync_time(&self) -> Result<i64, ExchangeError> {
        self.public.sync_time().await
    }

    async fn load_markets(&self) -> Result<Vec<MarketSpec>, ExchangeError> {
        let markets = self.public.load_markets().await?;
        *self.markets.lock().expect("markets") = markets
            .iter()
            .map(|m| (m.symbol.clone(), m.clone()))
            .collect();
        Ok(markets)
    }

    async fn fetch_balance(&self) -> Result<Balance, ExchangeError> {
        self.sweep(false).await?;
        let st = self.state.lock().await;
        Ok(Balance {
            total_usdt: st.balance_total,
            available_usdt: st.balance_total,
            account_type: "PAPER".into(),
        })
    }

    async fn fetch_positions(&self) -> Result<Vec<Position>, ExchangeError> {
        self.sweep(false).await?;
        let st = self.state.lock().await;
        let mut out: Vec<Position> = st
            .positions
            .iter()
            .filter(|p| p.size != 0.0)
            .map(|p| Position {
                symbol: p.symbol.clone(),
                pside: p.pside,
                size: p.size,
                entry_price: p.entry_price,
                leverage: None,
                margin_mode: None,
                updated_ms: st.last_fill_ms(&p.symbol, p.pside),
            })
            .collect();
        out.sort_by(|a, b| (&a.symbol, a.pside).cmp(&(&b.symbol, b.pside)));
        Ok(out)
    }

    async fn fetch_open_orders(&self) -> Result<Vec<OpenOrder>, ExchangeError> {
        self.sweep(false).await?;
        let st = self.state.lock().await;
        let mut orders = st.open_orders.clone();
        orders.sort_by(|a, b| (a.created_ms, &a.id).cmp(&(b.created_ms, &b.id)));
        Ok(orders
            .into_iter()
            .map(|o| OpenOrder {
                id: o.id,
                client_id: (!o.client_id.is_empty()).then_some(o.client_id),
                symbol: o.symbol,
                side: o.side,
                pside: o.pside,
                qty: o.qty,
                price: o.price,
                reduce_only: o.reduce_only,
                created_ms: Some(o.created_ms),
            })
            .collect())
    }

    async fn fetch_tickers(&self) -> Result<Vec<Ticker>, ExchangeError> {
        let tickers = self.public.fetch_tickers().await?;
        {
            let mut prices = self.prices.lock().expect("prices");
            for t in &tickers {
                if t.last.is_finite() && t.last > 0.0 {
                    prices.insert(t.symbol.clone(), t.last);
                }
            }
        }
        self.sweep(false).await?;
        Ok(tickers)
    }

    async fn fetch_ohlcv(
        &self,
        symbol: &str,
        timeframe: &str,
        since_ms: Option<u64>,
        limit: usize,
    ) -> Result<Vec<pb_exchange_bybit::Candle>, ExchangeError> {
        self.public
            .fetch_ohlcv(symbol, timeframe, since_ms, limit)
            .await
    }

    async fn fetch_ohlcv_page(
        &self,
        symbol: &str,
        timeframe: &str,
        since_ms: u64,
        limit: usize,
    ) -> Result<Vec<pb_exchange_bybit::Candle>, ExchangeError> {
        self.public
            .fetch_ohlcv_page(symbol, timeframe, since_ms, limit)
            .await
    }

    async fn fetch_fills(
        &self,
        symbol: Option<&str>,
        start_ms: Option<u64>,
        end_ms: Option<u64>,
    ) -> Result<Vec<Fill>, ExchangeError> {
        self.sweep(false).await?;
        let st = self.state.lock().await;
        let mut out: Vec<Fill> = st
            .fills
            .iter()
            .filter(|f| symbol.is_none_or(|s| f.symbol == s))
            .filter(|f| start_ms.is_none_or(|s| f.timestamp_ms >= s))
            .filter(|f| end_ms.is_none_or(|e| f.timestamp_ms <= e))
            .map(|f| Fill {
                id: f.id.clone(),
                order_id: f.order_id.clone(),
                client_id: (!f.client_id.is_empty()).then(|| f.client_id.clone()),
                symbol: f.symbol.clone(),
                side: f.side,
                pside: f.pside,
                qty: f.qty,
                price: f.price,
                fee: f.fee,
                is_maker: f.is_maker,
                timestamp_ms: f.timestamp_ms,
            })
            .collect();
        out.sort_by(|a, b| (a.timestamp_ms, &a.id).cmp(&(b.timestamp_ms, &b.id)));
        Ok(out)
    }

    /// One record per position-reducing fill, as `mock_exchange.rs` does for
    /// the fake.
    async fn fetch_closed_pnl(
        &self,
        start_ms: Option<u64>,
        end_ms: Option<u64>,
    ) -> Result<Vec<ClosedPnl>, ExchangeError> {
        self.sweep(false).await?;
        let st = self.state.lock().await;
        let mut out: Vec<ClosedPnl> = st
            .fills
            .iter()
            .filter(|f| start_ms.is_none_or(|s| f.timestamp_ms >= s))
            .filter(|f| end_ms.is_none_or(|e| f.timestamp_ms <= e))
            .filter(|f| {
                matches!(
                    (f.pside, f.side),
                    (PositionSide::Long, Side::Sell) | (PositionSide::Short, Side::Buy)
                )
            })
            .map(|f| ClosedPnl {
                order_id: f.order_id.clone(),
                symbol: f.symbol.clone(),
                pside: f.pside,
                pnl: f.pnl,
                timestamp_ms: f.timestamp_ms,
            })
            .collect();
        out.sort_by(|a, b| (a.timestamp_ms, &a.order_id).cmp(&(b.timestamp_ms, &b.order_id)));
        Ok(out)
    }

    async fn create_orders(&self, orders: &[NewOrder]) -> Vec<OrderResult<OpenOrder>> {
        // Fills due before the new orders rest are settled first.
        if let Err(e) = self.sweep(true).await {
            return orders.iter().map(|_| Err(e.clone())).collect();
        }
        let mut st = self.state.lock().await;
        if let Err(e) = self.caught_up(&st, MARGIN_LAG_MINUTES) {
            return orders.iter().map(|_| Err(e.clone())).collect();
        }
        let mut out = Vec::with_capacity(orders.len());
        for o in orders {
            out.push(self.create_one(&mut st, o).await);
        }
        self.save(&st).await;
        out
    }

    async fn cancel_orders(&self, orders: &[(String, String)]) -> Vec<OrderResult<CancelAck>> {
        if let Err(e) = self.sweep(true).await {
            return orders.iter().map(|_| Err(e.clone())).collect();
        }
        let mut st = self.state.lock().await;
        // An order may have filled in a minute that waits. No answer is a
        // batch not acknowledged, which charges no error budget.
        if let Err(e) = self.caught_up(&st, 0) {
            tracing::warn!(error = %e, "[paper] cancels wait");
            return Vec::new();
        }
        let out = orders
            .iter()
            .map(|(id, _)| {
                let before = st.open_orders.len();
                st.open_orders.retain(|o| &o.id != id);
                Ok(CancelAck {
                    id: id.clone(),
                    already_gone: st.open_orders.len() == before,
                })
            })
            .collect();
        self.save(&st).await;
        out
    }

    async fn set_hedge_mode(&self) -> Result<(), ExchangeError> {
        Ok(())
    }

    async fn configure_symbol(
        &self,
        _symbol: &str,
        _leverage: f64,
        _margin_mode: MarginMode,
    ) -> Result<(), ExchangeError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> MarketSpec {
        MarketSpec {
            symbol: "A/USDT:USDT".into(),
            id: "AUSDT".into(),
            qty_step: 0.1,
            price_step: 0.01,
            min_qty: 0.1,
            min_cost: 0.1,
            min_notional: None,
            contract_size: 1.0,
            max_leverage: 10.0,
            maker_fee: 0.0002,
            taker_fee: 0.00055,
            active: true,
            launch_ms: None,
        }
    }

    fn order(side: Side, pside: PositionSide, qty: f64, price: f64, created_ms: u64) -> PaperOrder {
        PaperOrder {
            id: "1".into(),
            client_id: String::new(),
            symbol: "A/USDT:USDT".into(),
            side,
            pside,
            qty,
            price,
            reduce_only: false,
            created_ms,
        }
    }

    #[test]
    fn a_paper_key_is_matched_as_pbtb_prepare_does() {
        assert!(is_paper_key("paper"));
        assert!(is_paper_key(" Paper "));
        assert!(!is_paper_key("paperx"));
        assert!(!is_paper_key("AbCdEf123"));
    }

    #[test]
    fn starting_balance_reads_the_secret() {
        assert_eq!(starting_balance("2500"), 2500.0);
        assert_eq!(starting_balance(" 0 "), DEFAULT_BALANCE);
        assert_eq!(starting_balance("x"), DEFAULT_BALANCE);
    }

    #[test]
    fn fills_net_per_side_with_fees() {
        let mut st = PaperState::new(1000.0, 0);
        let s = spec();
        st.fill(
            &order(Side::Buy, PositionSide::Long, 2.0, 100.0, 0),
            100.0,
            true,
            &s,
            1,
        );
        st.fill(
            &order(Side::Buy, PositionSide::Long, 2.0, 90.0, 0),
            90.0,
            true,
            &s,
            2,
        );
        assert_eq!(st.position_size("A/USDT:USDT", PositionSide::Long), 4.0);
        assert!((st.positions[0].entry_price - 95.0).abs() < 1e-12);
        st.fill(
            &order(Side::Sell, PositionSide::Long, 4.0, 100.0, 0),
            100.0,
            false,
            &s,
            3,
        );
        assert!(st.positions.is_empty());
        let fees = 100.0 * 2.0 * 0.0002 + 90.0 * 2.0 * 0.0002 + 100.0 * 4.0 * 0.00055;
        assert!((st.realized_pnl - 20.0).abs() < 1e-9);
        assert!((st.balance_total - (1000.0 + 20.0 - fees)).abs() < 1e-9);
        assert_eq!(st.fills.len(), 3);
    }

    #[test]
    fn a_resting_order_fills_on_a_later_whole_candle_through_its_price() {
        let mut st = PaperState::new(1000.0, 0);
        let s = spec();
        // Placed at 00:00:30: the 00:00 candle never fills it.
        st.open_orders
            .push(order(Side::Buy, PositionSide::Long, 1.0, 99.0, 30_000));
        let c = |ts: u64, high: f64, low: f64| [ts as f64, 100.0, high, low, 100.0, 1.0];
        let candles = [
            c(0, 101.0, 98.0),
            c(60_000, 101.0, 99.0),
            c(120_000, 100.0, 98.9),
        ];
        // The touch at 99.0 is not through the price; with a buffer the
        // 98.9 low is not far enough either.
        assert!(st.sweep_symbol("A/USDT:USDT", &candles, 120_000, 0.002, &s));
        assert_eq!(st.open_orders.len(), 1);
        assert_eq!(st.swept_until["A/USDT:USDT"], 180_000);
        let later = [c(180_000, 100.0, 98.5)];
        assert!(st.sweep_symbol("A/USDT:USDT", &later, 180_000, 0.002, &s));
        assert!(st.open_orders.is_empty());
        assert_eq!(st.fills[0].timestamp_ms, 239_999);
        assert!(st.fills[0].is_maker);
        // An already swept candle is not read again.
        assert!(!st.sweep_symbol("A/USDT:USDT", &later, 180_000, 0.0, &s));
    }

    /// Public data only: one market at last 100, a flat candle history up to
    /// `now`, with one minute's low at 90.
    struct Public {
        now: Arc<std::sync::atomic::AtomicU64>,
        dip_ms: u64,
    }

    #[async_trait]
    impl ExchangeClient for Public {
        async fn load_markets(&self) -> Result<Vec<MarketSpec>, ExchangeError> {
            Ok(vec![spec()])
        }
        async fn fetch_balance(&self) -> Result<Balance, ExchangeError> {
            unreachable!("private")
        }
        async fn fetch_positions(&self) -> Result<Vec<Position>, ExchangeError> {
            unreachable!("private")
        }
        async fn fetch_open_orders(&self) -> Result<Vec<OpenOrder>, ExchangeError> {
            unreachable!("private")
        }
        async fn fetch_tickers(&self) -> Result<Vec<Ticker>, ExchangeError> {
            Ok(vec![Ticker {
                symbol: "A/USDT:USDT".into(),
                bid: 100.0,
                ask: 100.0,
                last: 100.0,
                quote_volume_24h: 0.0,
            }])
        }
        async fn fetch_ohlcv(
            &self,
            _symbol: &str,
            timeframe: &str,
            since_ms: Option<u64>,
            limit: usize,
        ) -> Result<Vec<pb_exchange_bybit::Candle>, ExchangeError> {
            let step = match timeframe {
                "1m" => ONE_MIN_MS,
                "1h" => 60 * ONE_MIN_MS,
                other => unreachable!("{other}"),
            };
            let now = self.now.load(std::sync::atomic::Ordering::Relaxed);
            let first = since_ms.unwrap_or(0).div_ceil(step) * step;
            // Five pages a call, as the Bybit client serves them.
            Ok((0..5 * limit as u64)
                .map(|i| first + i * step)
                .take_while(|ts| *ts <= now)
                .map(|ts| {
                    let low = if ts == self.dip_ms { 90.0 } else { 99.5 };
                    [ts as f64, 100.0, 100.5, low, 100.0, 1.0]
                })
                .collect())
        }
        async fn fetch_fills(
            &self,
            _: Option<&str>,
            _: Option<u64>,
            _: Option<u64>,
        ) -> Result<Vec<Fill>, ExchangeError> {
            unreachable!("private")
        }
        async fn fetch_closed_pnl(
            &self,
            _: Option<u64>,
            _: Option<u64>,
        ) -> Result<Vec<ClosedPnl>, ExchangeError> {
            unreachable!("private")
        }
        async fn create_orders(&self, _: &[NewOrder]) -> Vec<OrderResult<OpenOrder>> {
            unreachable!("private")
        }
        async fn cancel_orders(&self, _: &[(String, String)]) -> Vec<OrderResult<CancelAck>> {
            unreachable!("private")
        }
        async fn set_hedge_mode(&self) -> Result<(), ExchangeError> {
            unreachable!("private")
        }
        async fn configure_symbol(
            &self,
            _: &str,
            _: f64,
            _: MarginMode,
        ) -> Result<(), ExchangeError> {
            unreachable!("private")
        }
    }

    /// Settlements by time, and mark candles flat at 100 but for the ones
    /// given.
    #[derive(Default)]
    struct Perp {
        rates: Vec<(u64, f64)>,
        marks: HashMap<u64, MarkCandle>,
        down: std::sync::atomic::AtomicBool,
    }

    fn quiet() -> Arc<Perp> {
        Arc::new(Perp::default())
    }

    #[async_trait]
    impl PerpData for Perp {
        async fn funding(
            &self,
            _: &str,
            after: u64,
            through: u64,
        ) -> Result<Vec<(u64, f64)>, ExchangeError> {
            if self.down.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(ExchangeError::Network("down".into()));
            }
            Ok(self
                .rates
                .iter()
                .filter(|r| r.0 > after && r.0 <= through)
                .copied()
                .collect())
        }
        async fn mark_candles(
            &self,
            _: &str,
            span: MarkSpan,
            from: u64,
            through: u64,
        ) -> Result<Vec<MarkCandle>, ExchangeError> {
            if self.down.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(ExchangeError::Network("down".into()));
            }
            Ok((from..=through)
                .step_by(span.ms() as usize)
                .map(|ts| {
                    let flat = [ts as f64, 100.0, 100.0, 100.0, 100.0];
                    self.marks.get(&ts).copied().unwrap_or(flat)
                })
                .collect())
        }
        async fn margin_tiers(&self, _: &str) -> Result<Vec<MarginTier>, ExchangeError> {
            Ok(vec![MarginTier {
                limit: 1e6,
                rate: 0.01,
                deduction: 0.0,
            }])
        }
    }

    const HOUR: u64 = 60 * ONE_MIN_MS;

    /// An exchange over `perp` whose clock the test moves, with `st` saved.
    async fn exchange(
        perp: Arc<Perp>,
        st: &PaperState,
        now_ms: u64,
    ) -> (
        PaperExchange,
        Arc<std::sync::atomic::AtomicU64>,
        Arc<MemoryStore>,
    ) {
        let now = Arc::new(std::sync::atomic::AtomicU64::new(now_ms));
        let clock = now.clone();
        let store = Arc::new(MemoryStore::default());
        store
            .save(serde_json::to_string(st).unwrap())
            .await
            .unwrap();
        let public = Arc::new(Public {
            now: now.clone(),
            dip_ms: u64::MAX,
        });
        let ex = PaperExchange::open(
            public,
            perp,
            store.clone(),
            1000.0,
            0.0,
            Arc::new(move || clock.load(std::sync::atomic::Ordering::Relaxed)),
        )
        .await
        .unwrap();
        ex.load_markets().await.unwrap();
        (ex, now, store)
    }

    fn holding(balance: f64, side: Side, pside: PositionSide, qty: f64, ts: u64) -> PaperState {
        let mut st = PaperState::new(balance, ts);
        st.fill(
            &order(side, pside, qty, 100.0, ts),
            100.0,
            true,
            &spec(),
            ts,
        );
        st
    }

    #[tokio::test]
    async fn funding_is_booked_on_the_size_held_at_each_settlement() {
        // Short 2 from 00:10, 1 more at 04:30, all closed at 05:30. The
        // interval changes from 4 h to 1 h.
        let mut st = holding(1000.0, Side::Sell, PositionSide::Short, 2.0, HOUR / 6);
        for (side, qty, ts) in [
            (Side::Sell, 1.0, 4 * HOUR + HOUR / 2),
            (Side::Buy, 3.0, 5 * HOUR + HOUR / 2),
        ] {
            let o = order(side, PositionSide::Short, qty, 100.0, ts);
            st.fill(&o, 100.0, true, &spec(), ts);
        }
        let before = st.balance_total;
        let perp = Arc::new(Perp {
            rates: vec![
                (0, 0.5),
                (4 * HOUR, 0.001),
                (5 * HOUR, -0.02),
                (6 * HOUR, 0.5),
            ],
            marks: HashMap::from([(5 * HOUR, [5.0 * HOUR as f64, 110.0, 120.0, 90.0, 95.0])]),
            ..Perp::default()
        });
        let (ex, now, store) = exchange(perp.clone(), &st, 6 * HOUR + 30_000).await;
        ex.fetch_balance().await.unwrap();
        // 06:00:30 is too early for the 06:00 settlement; the two before it
        // are booked: received 2*100*0.1%, paid 3*110*2%.
        let got = ex.state().await;
        let paid: Vec<(u64, f64, f64)> = got
            .funding
            .iter()
            .map(|f| (f.timestamp_ms, f.size, f.paid))
            .collect();
        assert_eq!(paid.len(), 2);
        assert_eq!((paid[0].0, paid[0].1), (4 * HOUR, 2.0));
        assert!((paid[0].2 + 0.2).abs() < 1e-12);
        assert_eq!((paid[1].0, paid[1].1), (5 * HOUR, 3.0));
        assert!((paid[1].2 - 6.6).abs() < 1e-12);
        assert!((got.balance_total - (before - 6.4)).abs() < 1e-9);
        assert!((got.funding_paid - 6.4).abs() < 1e-9);
        // Nothing held at 06:00: accounted for, nothing booked, and nothing
        // is owed after it.
        now.store(
            6 * HOUR + FUNDING_SETTLE_MS,
            std::sync::atomic::Ordering::Relaxed,
        );
        ex.sweep(true).await.unwrap();
        now.store(
            7 * HOUR + FUNDING_SETTLE_MS,
            std::sync::atomic::Ordering::Relaxed,
        );
        ex.sweep(true).await.unwrap();
        let end = ex.state().await;
        assert_eq!(end.funding.len(), 2);
        assert_eq!(end.balance_total, got.balance_total);
        assert_eq!(end.owes_funding_after("A/USDT:USDT"), None);
        // A new process books nothing twice.
        let saved = store.text.lock().unwrap().clone().unwrap();
        let saved: PaperState = serde_json::from_str(&saved).unwrap();
        let (again, _, _) = exchange(perp, &saved, 8 * HOUR).await;
        again.sweep(true).await.unwrap();
        assert_eq!(again.state().await.funding, end.funding);
    }

    #[tokio::test]
    async fn funding_that_cannot_be_read_is_booked_later() {
        let st = holding(1000.0, Side::Buy, PositionSide::Long, 1.0, HOUR / 2);
        let perp = Arc::new(Perp {
            rates: vec![(HOUR, 0.01)],
            ..Perp::default()
        });
        perp.down.store(true, std::sync::atomic::Ordering::Relaxed);
        let (ex, now, _) = exchange(perp.clone(), &st, HOUR + FUNDING_SETTLE_MS).await;
        ex.sweep(true).await.unwrap();
        assert!(ex.state().await.funding.is_empty());
        perp.down.store(false, std::sync::atomic::Ordering::Relaxed);
        now.store(
            HOUR + 2 * FUNDING_SETTLE_MS,
            std::sync::atomic::Ordering::Relaxed,
        );
        ex.sweep(true).await.unwrap();
        assert_eq!(ex.state().await.funding[0].timestamp_ms, HOUR);
        assert!((ex.state().await.funding_paid - 1.0).abs() < 1e-12);
    }

    #[tokio::test]
    async fn an_account_past_its_maintenance_margin_loses_everything() {
        // Long 5 at 100 on 100 USDT: liquidated near 80.8.
        let mut st = holding(100.0, Side::Buy, PositionSide::Long, 5.0, 30_000);
        st.margin_from = ONE_MIN_MS;
        st.open_orders
            .push(order(Side::Sell, PositionSide::Long, 5.0, 100.2, 30_000));
        let bar = |m: u64, low: f64| {
            let ts = m * ONE_MIN_MS;
            (ts, [ts as f64, 100.0, 100.0, low, 100.0])
        };
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for (low, dead) in [(81.5, false), (80.5, true)] {
            let perp = Arc::new(Perp {
                marks: HashMap::from([bar(1, low)]),
                ..Perp::default()
            });
            let (ex, _, store) = exchange(perp, &st, 2 * ONE_MIN_MS + 1000).await;
            let count = hits.clone();
            let ex = ex.on_liquidated(move || {
                count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            });
            ex.sweep(true).await.unwrap();
            let got = ex.state().await;
            assert_eq!(got.liquidated_ms.is_some(), dead);
            // The take-profit the same minute reaches (its high is 100.5)
            // saves only the account that stands.
            assert!(got.positions.is_empty() && got.open_orders.is_empty());
            let last = got.fills.last().unwrap();
            assert_eq!(last.client_id == LIQUIDATION, dead);
            if dead {
                assert_eq!(got.balance_total, 0.0);
                let spent = got.realized_pnl - got.realized_fees - got.funding_paid;
                assert!((spent + 100.0).abs() < 1e-9, "{spent}");
                assert!((80.0..80.5).contains(&last.price), "{}", last.price);
                let saved = store.text.lock().unwrap().clone().unwrap();
                let saved: PaperState = serde_json::from_str(&saved).unwrap();
                assert_eq!(saved.liquidated_ms, Some(2 * ONE_MIN_MS - 1));
            }
        }
        assert_eq!(hits.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn a_minute_whose_mark_price_is_missing_holds_its_fills() {
        // The mark falls through the liquidation price in the minute the
        // take-profit is reached, and cannot be read at first.
        let mut st = holding(100.0, Side::Buy, PositionSide::Long, 5.0, 30_000);
        st.margin_from = ONE_MIN_MS;
        st.open_orders
            .push(order(Side::Sell, PositionSide::Long, 5.0, 100.2, 30_000));
        let id = st.open_orders[0].id.clone();
        let low = [ONE_MIN_MS as f64, 100.0, 100.0, 80.5, 100.0];
        let perp = Arc::new(Perp {
            marks: HashMap::from([(ONE_MIN_MS, low)]),
            ..Perp::default()
        });
        let down = |on| perp.down.store(on, std::sync::atomic::Ordering::Relaxed);
        down(true);
        let (ex, _, _) = exchange(perp.clone(), &st, 2 * ONE_MIN_MS + 1000).await;
        ex.sweep(true).await.unwrap();
        assert_eq!(ex.state().await.positions.len(), 1);
        let cancel = ex.cancel_orders(&[(id, "A/USDT:USDT".into())]).await;
        assert!(cancel.is_empty());
        assert_eq!(ex.state().await.open_orders.len(), 1);
        down(false);
        ex.sweep(true).await.unwrap();
        assert!(ex.state().await.liquidated_ms.is_some());
    }

    #[tokio::test]
    async fn a_long_stop_is_caught_up_before_an_order_is_placed() {
        // Stopped 2,500 minutes; the mark fell deep in the second window.
        let mut st = holding(100.0, Side::Buy, PositionSide::Long, 5.0, 30_000);
        st.margin_from = ONE_MIN_MS;
        let now = 2500 * ONE_MIN_MS + 1000;
        let (ex, _, _) = exchange(quiet(), &st, now).await;
        ex.sweep(true).await.unwrap();
        assert_eq!(ex.state().await.margin_from, 2500 * ONE_MIN_MS);
        let at = 1500 * ONE_MIN_MS;
        let perp = Arc::new(Perp {
            marks: HashMap::from([(at, [at as f64, 100.0, 100.0, 70.0, 100.0])]),
            ..Perp::default()
        });
        let (ex, _, _) = exchange(perp, &st, now).await;
        ex.sweep(true).await.unwrap();
        assert_eq!(ex.state().await.liquidated_ms, Some(at + ONE_MIN_MS - 1));
        // Out of reach, the mark prices keep new orders back.
        let perp = quiet();
        perp.down.store(true, std::sync::atomic::Ordering::Relaxed);
        let (ex, _, _) = exchange(perp, &st, now).await;
        ex.sweep(true).await.unwrap();
        assert!(ex.caught_up(&ex.state().await, MARGIN_LAG_MINUTES).is_err());
    }

    #[test]
    fn a_minute_before_the_last_fill_does_not_liquidate_it() {
        let st = holding(100.0, Side::Sell, PositionSide::Short, 5.0, 10 * ONE_MIN_MS);
        let rule = MarginRule {
            tiers: vec![],
            taker_fee: 0.0,
            c_mult: 1.0,
        };
        let sym = st.positions[0].symbol.clone();
        let rules = HashMap::from([(sym.clone(), rule)]);
        let at = |m: u64| {
            let ts = m * ONE_MIN_MS;
            HashMap::from([(
                sym.clone(),
                HashMap::from([(ts, [ts as f64, 130.0, 130.0, 130.0, 130.0])]),
            )])
        };
        assert!(st.breach(9 * ONE_MIN_MS, &at(9), &rules).is_none());
        assert!(st.breach(10 * ONE_MIN_MS, &at(10), &rules).is_some());
    }

    #[test]
    fn every_position_shares_a_liquidation_and_a_hedge_counts_one_price() {
        let rule = MarginRule {
            tiers: vec![MarginTier {
                limit: 1e6,
                rate: 0.01,
                deduction: 0.0,
            }],
            taker_fee: spec().taker_fee,
            c_mult: 1.0,
        };
        let rules: HashMap<String, MarginRule> = ["A/USDT:USDT", "B/USDT:USDT"]
            .map(|s| (s.to_string(), rule.clone()))
            .into();
        let specs: HashMap<String, MarketSpec> = ["A/USDT:USDT", "B/USDT:USDT"]
            .map(|s| (s.to_string(), spec()))
            .into();
        let marks = |a: MarkCandle, b: MarkCandle| {
            HashMap::from([
                ("A/USDT:USDT".to_string(), HashMap::from([(0, a)])),
                ("B/USDT:USDT".to_string(), HashMap::from([(0, b)])),
            ])
        };
        let mut st = PaperState::new(100.0, 0);
        let hold = |symbol: &str, pside, size| PaperPosition {
            symbol: symbol.into(),
            pside,
            size,
            entry_price: 100.0,
        };
        // Long and short of one symbol: neither end of a wide candle hurts.
        st.positions = vec![
            hold("A/USDT:USDT", PositionSide::Long, 5.0),
            hold("A/USDT:USDT", PositionSide::Short, 5.0),
        ];
        let wide = [0.0, 100.0, 140.0, 60.0, 100.0];
        assert_eq!(st.breach(0, &marks(wide, wide), &rules), None);
        // Two symbols lose together what neither loses alone.
        st.positions = vec![
            hold("A/USDT:USDT", PositionSide::Long, 5.0),
            hold("B/USDT:USDT", PositionSide::Short, 2.0),
        ];
        let flat = [0.0, 100.0, 100.0, 100.0, 100.0];
        let down = [0.0, 100.0, 100.0, 85.0, 90.0];
        let up = [0.0, 100.0, 112.0, 100.0, 110.0];
        assert_eq!(st.breach(0, &marks(down, flat), &rules), None);
        assert_eq!(st.breach(0, &marks(flat, up), &rules), None);
        let prices = st.breach(0, &marks(down, up), &rules).unwrap();
        assert_eq!(prices["A/USDT:USDT"], 85.0);
        assert_eq!(prices["B/USDT:USDT"], 112.0);
        st.liquidate(1, &prices, &rules, &specs);
        assert!(st.positions.is_empty());
        let net: f64 = st.fills.iter().map(|f| f.pnl - f.fee).sum();
        assert!((net + 100.0).abs() < 1e-9, "{net}");
        assert_eq!(st.balance_total, 0.0);
    }

    #[tokio::test]
    async fn an_account_saved_before_funding_and_margin_existed_resumes() {
        let st = holding(1000.0, Side::Buy, PositionSide::Long, 1.0, HOUR / 2);
        let mut old = serde_json::to_value(&st).unwrap();
        for k in [
            "funding",
            "funding_through",
            "funding_paid",
            "margin_from",
            "liquidated_ms",
        ] {
            old.as_object_mut().unwrap().remove(k).unwrap();
        }
        let read: PaperState = serde_json::from_value(old).unwrap();
        assert_eq!(read, st);
        assert_eq!(read.owes_funding_after("A/USDT:USDT"), Some(HOUR / 2));
    }

    fn new_order(side: Side, pside: PositionSide, price: f64, reduce_only: bool) -> NewOrder {
        NewOrder {
            client_id: "c".into(),
            symbol: "A/USDT:USDT".into(),
            side,
            pside,
            qty: 1.0,
            price,
            reduce_only,
            post_only: false,
            order_type: pb_exchange_bybit::OrderType::Limit,
        }
    }

    #[tokio::test]
    async fn the_paper_exchange_trades_and_resumes_from_its_store() {
        let store = Arc::new(MemoryStore::default());
        let now = Arc::new(std::sync::atomic::AtomicU64::new(30_000));
        let clock = now.clone();
        let wall: Arc<dyn Fn() -> u64 + Send + Sync> =
            Arc::new(move || clock.load(std::sync::atomic::Ordering::Relaxed));
        let public = Arc::new(Public {
            now: now.clone(),
            dip_ms: u64::MAX,
        });
        let ex = PaperExchange::open(
            public.clone(),
            quiet(),
            store.clone(),
            500.0,
            0.0,
            wall.clone(),
        )
        .await
        .unwrap();
        ex.load_markets().await.unwrap();
        ex.fetch_tickers().await.unwrap();
        // A reduce-only close with nothing held is refused.
        let r = ex
            .create_orders(&[new_order(Side::Sell, PositionSide::Long, 101.0, true)])
            .await;
        assert!(r[0].is_err());
        // A buy above the last price crosses: taker fill at 100. A buy at
        // 99.8 rests.
        let r = ex
            .create_orders(&[
                new_order(Side::Buy, PositionSide::Long, 101.0, false),
                new_order(Side::Buy, PositionSide::Long, 99.8, false),
            ])
            .await;
        assert!(r.iter().all(Result::is_ok));
        assert_eq!(ex.fetch_open_orders().await.unwrap().len(), 1);
        let fills = ex.fetch_fills(None, None, None).await.unwrap();
        assert_eq!(
            (fills.len(), fills[0].price, fills[0].is_maker),
            (1, 100.0, false)
        );
        // Two minutes on, the 99.5 lows fill the resting buy as maker.
        now.store(150_000, std::sync::atomic::Ordering::Relaxed);
        let positions = ex.fetch_positions().await.unwrap();
        assert_eq!(positions[0].size, 2.0);
        assert!(ex.fetch_open_orders().await.unwrap().is_empty());
        // A new process on the same store resumes the account.
        let again = PaperExchange::open(public, quiet(), store, 500.0, 0.0, wall)
            .await
            .unwrap();
        assert_eq!(again.state().await, ex.state().await);
    }

    #[test]
    fn sizes_stay_on_the_quantity_step() {
        assert_eq!(on_step(0.8 + 0.9 + 1.6, 0.1), 3.3);
        assert_eq!(on_step(3.3 - 3.3000000000000003, 0.1), 0.0);
        assert_eq!(on_step(83.0, 1.0), 83.0);
        assert_eq!(on_step(0.41 + 0.2, 0.01), 0.61);
        assert_eq!(on_step(1.234, 0.0), 1.234);
        assert_eq!(on_step(0.75, 0.25), 0.75);
        assert_eq!(on_step(0.0075, 0.0025), 0.0075);
        assert_eq!(on_step(13.0, 5.0), 15.0);
        // Three buys and a close of the summed size leave no position.
        let mut st = PaperState::new(1000.0, 0);
        for q in [0.8, 0.9, 1.6] {
            st.fill(
                &order(Side::Buy, PositionSide::Long, q, 1.0, 0),
                1.0,
                true,
                &spec(),
                0,
            );
        }
        assert_eq!(st.position_size("A/USDT:USDT", PositionSide::Long), 3.3);
        st.fill(
            &order(Side::Sell, PositionSide::Long, 3.3, 1.0, 0),
            1.0,
            true,
            &spec(),
            0,
        );
        assert!(st.positions.is_empty());
    }

    #[tokio::test]
    async fn a_resumed_account_drops_dust_positions() {
        let mut st = PaperState::new(500.0, 0);
        st.fill(
            &order(Side::Buy, PositionSide::Long, 1.0, 1.0, 0),
            1.0,
            true,
            &spec(),
            0,
        );
        let mut text = serde_json::to_value(&st).unwrap();
        text["positions"][0]["size"] = serde_json::json!(4.4e-16);
        let store = Arc::new(MemoryStore::default());
        store.save(text.to_string()).await.unwrap();
        let public = Arc::new(Public {
            now: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            dip_ms: u64::MAX,
        });
        let ex = PaperExchange::open(public, quiet(), store, 500.0, 0.0, Arc::new(|| 0))
            .await
            .unwrap();
        assert!(ex.state().await.positions.is_empty());
    }

    #[test]
    fn the_tap_covers_only_whole_minute_runs() {
        let bar = |m: u64, low: f64| [(m * ONE_MIN_MS) as f64, 100.0, 100.0, low, 100.0, 1.0];
        let tap = MinuteTap::default();
        tap.publish("A", &[bar(1, 100.0), bar(2, 100.0), bar(4, 100.0)]);
        // A later bar for a held minute replaces it.
        tap.publish("A", &[bar(2, 99.0)]);
        let lows = |r: Option<Vec<pb_exchange_bybit::Candle>>| {
            r.map(|r| r.iter().map(|c| c[3]).collect::<Vec<_>>())
        };
        assert_eq!(
            lows(tap.covering("A", ONE_MIN_MS, 2 * ONE_MIN_MS)),
            Some(vec![100.0, 99.0])
        );
        // Minute 3 is missing; another symbol has nothing.
        assert_eq!(tap.covering("A", ONE_MIN_MS, 4 * ONE_MIN_MS), None);
        assert_eq!(tap.covering("B", ONE_MIN_MS, ONE_MIN_MS), None);
        // Only the newest TAP_ROWS are kept.
        let many: Vec<_> = (10..10 + TAP_ROWS as u64 + 5)
            .map(|m| bar(m, 100.0))
            .collect();
        tap.publish("A", &many);
        let last = 10 + TAP_ROWS as u64 + 4;
        assert!(tap
            .covering(
                "A",
                (last - TAP_ROWS as u64 + 1) * ONE_MIN_MS,
                last * ONE_MIN_MS
            )
            .is_some());
        assert_eq!(
            tap.covering(
                "A",
                (last - TAP_ROWS as u64) * ONE_MIN_MS,
                last * ONE_MIN_MS
            ),
            None
        );
    }

    #[tokio::test]
    async fn a_covering_tap_fills_without_rest() {
        let now = Arc::new(std::sync::atomic::AtomicU64::new(30_000));
        let clock = now.clone();
        let wall: Arc<dyn Fn() -> u64 + Send + Sync> =
            Arc::new(move || clock.load(std::sync::atomic::Ordering::Relaxed));
        // REST shows no dip at all; only the tap's minute-1 bar dips.
        let public = Arc::new(Public {
            now: now.clone(),
            dip_ms: u64::MAX,
        });
        let ex = PaperExchange::open(
            public,
            quiet(),
            Arc::new(MemoryStore::default()),
            500.0,
            0.0,
            wall,
        )
        .await
        .unwrap();
        ex.load_markets().await.unwrap();
        ex.fetch_tickers().await.unwrap();
        let r = ex
            .create_orders(&[new_order(Side::Buy, PositionSide::Long, 99.8, false)])
            .await;
        assert!(r[0].is_ok());
        ex.minute_tap().publish(
            "A/USDT:USDT",
            &[[ONE_MIN_MS as f64, 100.0, 100.0, 99.5, 100.0, 1.0]],
        );
        now.store(150_000, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(ex.fetch_positions().await.unwrap()[0].size, 1.0);
    }

    /// The line-8 runner on a paper account: the entry it plans rests there,
    /// fills, and gets its close. A position held past the fill lookback
    /// still has its trailing anchor after a restart.
    #[cfg(feature = "engine-v8")]
    #[tokio::test]
    async fn line_8_trades_a_paper_account() {
        use crate::bot_params::ConfigView;
        use crate::exchange_config::ExchangeConfigurator;
        use crate::execute::Executor;
        use crate::live::LiveRunner;
        use std::sync::atomic::{AtomicU64, Ordering};

        let mut raw: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/configs/fake_v8/grid_v7.json"
        ))
        .unwrap();
        raw["live"]["approved_coins"] = serde_json::json!({"long": ["A"], "short": []});
        raw["live"]["minimum_coin_age_days"] = serde_json::json!(0);
        raw["coin_overrides"] = serde_json::json!({});
        let strategy = &mut raw["bot"]["long"]["strategy"]["trailing_grid_v7"];
        strategy["entry"]["initial_ema_dist"] = serde_json::json!(0.01);
        strategy["close"]["grid_markup_start"] = serde_json::json!(0.05);
        strategy["close"]["grid_markup_end"] = serde_json::json!(0.05);
        strategy["close"]["trailing_grid_ratio"] = serde_json::json!(-0.5);
        let cfg = ConfigView::new(raw).unwrap();

        let t0 = 1_800_000_000_000 / ONE_MIN_MS * ONE_MIN_MS;
        let now = Arc::new(AtomicU64::new(t0 + 30_000));
        let clock = now.clone();
        let wall: Arc<dyn Fn() -> u64 + Send + Sync> =
            Arc::new(move || clock.load(Ordering::Relaxed));
        let clock = now.clone();
        let mono: Arc<dyn Fn() -> f64 + Send + Sync> =
            Arc::new(move || clock.load(Ordering::Relaxed) as f64 / 1000.0);
        let public = Arc::new(Public {
            now: now.clone(),
            dip_ms: t0 + ONE_MIN_MS,
        });
        let store = Arc::new(MemoryStore::default());
        let ex = Arc::new(
            PaperExchange::open(public, quiet(), store, 10_000.0, 0.0, wall.clone())
                .await
                .unwrap(),
        );
        let start = || LiveRunner::with_clocks(cfg.clone(), ex.clone(), wall.clone(), mono.clone());

        let mut runner = start().unwrap();
        runner.warmup().await.unwrap();
        runner.configure_exchange().await.unwrap();
        let mut configurator = ExchangeConfigurator::from_config(&cfg);
        configurator.set_markets(runner.markets().values());
        let mut executor = Executor::new(ex.clone(), false, configurator);

        let cycle = runner.plan(&[]).await.unwrap();
        executor.execute(&cycle.plan, t0 + 30_000).await.unwrap();
        let orders = ex.fetch_open_orders().await.unwrap();
        assert_eq!(orders.len(), 1);
        assert_eq!((orders[0].side, orders[0].reduce_only), (Side::Buy, false));
        assert!(orders[0].price < 99.5);

        // The dip fills the entry; the next cycle rests its close.
        let t = t0 + 3 * ONE_MIN_MS;
        now.store(t, Ordering::Relaxed);
        let cycle = runner.plan(&[]).await.unwrap();
        executor.execute(&cycle.plan, t).await.unwrap();
        let positions = ex.fetch_positions().await.unwrap();
        assert_eq!(positions[0].size, orders[0].qty);
        assert_eq!(positions[0].updated_ms, Some(t0 + 2 * ONE_MIN_MS - 1));
        assert!(ex
            .fetch_open_orders()
            .await
            .unwrap()
            .iter()
            .any(|o| o.side == Side::Sell && o.reduce_only));

        // Past the 30-day fill lookback, in a new process.
        now.store(t0 + 31 * 24 * 60 * ONE_MIN_MS, Ordering::Relaxed);
        let mut runner = start().unwrap();
        runner.warmup().await.unwrap();
        let cycle = runner.plan(&[]).await.unwrap();
        assert!(
            cycle.output.diagnostics.warnings.is_empty(),
            "{:?}",
            cycle.output.diagnostics.warnings
        );
        assert!(cycle.planned.len() > 1);
    }

    /// The line-8 runner on a short: the engine takes a short position as a
    /// negative size, and with the wrong sign it plans no close at all.
    #[cfg(feature = "engine-v8")]
    #[tokio::test]
    async fn line_8_closes_and_adds_to_a_short() {
        use crate::bot_params::ConfigView;
        use crate::exchange_config::ExchangeConfigurator;
        use crate::execute::Executor;
        use crate::live::LiveRunner;
        use std::sync::atomic::{AtomicU64, Ordering};

        let mut raw: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/configs/fake_v8/grid_v7.json"
        ))
        .unwrap();
        raw["live"]["approved_coins"] = serde_json::json!({"long": [], "short": ["A"]});
        raw["live"]["minimum_coin_age_days"] = serde_json::json!(0);
        raw["live"]["market_orders_allowed"] = serde_json::json!(true);
        raw["coin_overrides"] = serde_json::json!({});
        let bot = raw["bot"].as_object_mut().unwrap();
        let (long, short) = (bot["long"].clone(), bot["short"].clone());
        bot.insert("short".into(), long);
        bot.insert("long".into(), short);
        raw["bot"]["short"]["risk"]["entry_cooldown_minutes"] = serde_json::json!(0.0);
        let strategy = &mut raw["bot"]["short"]["strategy"]["trailing_grid_v7"];
        strategy["entry"]["initial_ema_dist"] = serde_json::json!(-0.03);
        strategy["entry"]["trailing_grid_ratio"] = serde_json::json!(0.0);
        strategy["close"]["grid_markup_start"] = serde_json::json!(0.04);
        strategy["close"]["grid_markup_end"] = serde_json::json!(0.04);
        strategy["close"]["grid_qty_pct"] = serde_json::json!(1.0);
        strategy["close"]["trailing_grid_ratio"] = serde_json::json!(0.0);
        let cfg = ConfigView::new(raw).unwrap();

        let t0 = 1_800_000_000_000 / ONE_MIN_MS * ONE_MIN_MS;
        let now = Arc::new(AtomicU64::new(t0 + 30_000));
        let clock = now.clone();
        let wall: Arc<dyn Fn() -> u64 + Send + Sync> =
            Arc::new(move || clock.load(Ordering::Relaxed));
        let clock = now.clone();
        let mono: Arc<dyn Fn() -> f64 + Send + Sync> =
            Arc::new(move || clock.load(Ordering::Relaxed) as f64 / 1000.0);
        let public = Arc::new(Public {
            now: now.clone(),
            dip_ms: u64::MAX,
        });
        let ex = Arc::new(
            PaperExchange::open(
                public,
                quiet(),
                Arc::new(MemoryStore::default()),
                10_000.0,
                0.0,
                wall.clone(),
            )
            .await
            .unwrap(),
        );
        let mut runner =
            LiveRunner::with_clocks(cfg.clone(), ex.clone(), wall.clone(), mono).unwrap();
        runner.warmup().await.unwrap();
        runner.configure_exchange().await.unwrap();
        let mut configurator = ExchangeConfigurator::from_config(&cfg);
        configurator.set_markets(runner.markets().values());
        let mut executor = Executor::new(ex.clone(), false, configurator);

        // The entry threshold is below the market: the first entry fills at once.
        let cycle = runner.plan(&[]).await.unwrap();
        executor.execute(&cycle.plan, t0 + 30_000).await.unwrap();
        let positions = ex.fetch_positions().await.unwrap();
        assert_eq!(positions.len(), 1);
        assert_eq!(positions[0].pside, PositionSide::Short);
        let (size, entry) = (positions[0].size, positions[0].entry_price);

        let t = t0 + 3 * ONE_MIN_MS;
        now.store(t, Ordering::Relaxed);
        let cycle = runner.plan(&[]).await.unwrap();
        executor.execute(&cycle.plan, t).await.unwrap();
        let orders = ex.fetch_open_orders().await.unwrap();
        let (closes, entries): (Vec<_>, Vec<_>) = orders.iter().partition(|o| o.reduce_only);
        assert_eq!(closes.len(), 1, "{orders:?}");
        assert_eq!((closes[0].side, closes[0].qty), (Side::Buy, size));
        assert!((closes[0].price - entry * 0.96).abs() <= 0.1);
        // The adds rest as a ladder above the entry, as a long's do below it.
        assert!(entries.len() > 1, "{orders:?}");
        assert!(entries
            .iter()
            .all(|o| o.side == Side::Sell && o.price > entry));
    }

    /// The line-9 runner on a short with the coin HSL on: the close rests and
    /// the HSL scope is usable, so the hard stop can act on the pair.
    #[cfg(feature = "engine-v9")]
    #[tokio::test]
    async fn line_9_closes_a_short_and_its_hsl_reads_it() {
        use crate::v9::bot_params::ConfigV9;
        use crate::v9::live::{executor, LiveRunner9};
        use std::sync::atomic::{AtomicU64, Ordering};

        let mut raw: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/configs/fake_v9/tm_hslcoin.json"
        ))
        .unwrap();
        let bot = &mut raw["bot"];
        bot["short"] = bot["long"].clone();
        bot["long"] = serde_json::json!({"enabled": false});
        bot["global"]["universe"]["approved_coins"] = serde_json::json!(["A"]);
        let close = &mut bot["global"]["strategy"]["trailing_martingale"]["close"];
        for (key, value) in close.as_object_mut().unwrap() {
            *value = serde_json::json!(match key.as_str() {
                "qty_fraction" => 1.0,
                "threshold_base" => 0.04,
                _ => 0.0,
            });
        }
        let cfg = ConfigV9::new(raw).unwrap();

        let t0 = 1_800_000_000_000 / ONE_MIN_MS * ONE_MIN_MS;
        let now = Arc::new(AtomicU64::new(t0 + 30_000));
        let clock = now.clone();
        let wall: Arc<dyn Fn() -> u64 + Send + Sync> =
            Arc::new(move || clock.load(Ordering::Relaxed));
        let public = Arc::new(Public {
            now: now.clone(),
            dip_ms: u64::MAX,
        });
        let ex = Arc::new(
            PaperExchange::open(
                public,
                quiet(),
                Arc::new(MemoryStore::default()),
                10_000.0,
                0.0,
                wall.clone(),
            )
            .await
            .unwrap(),
        );
        let mut runner = LiveRunner9::new(cfg, ex.clone(), wall, false).unwrap();
        let clock = now.clone();
        runner.set_monotonic_clock(Arc::new(move || {
            clock.load(Ordering::Relaxed) as f64 / 1000.0
        }));
        runner.warmup().await.unwrap();
        runner.configure_exchange().await.unwrap();
        let mut exec = executor(runner.config(), ex.clone());
        exec.exchange_config_mut()
            .set_markets(runner.markets().values());

        // The entry rests just above the market; the next bar's high fills it.
        // The first cycle only ranks the coins.
        runner.plan().await.unwrap();
        let cycle = runner.plan().await.unwrap();
        let plan = runner.plan_orders(&cycle, &[]).await.unwrap();
        let report = exec.execute(&plan, t0 + 30_000).await.unwrap();
        runner.record_wave(&cycle, &report);
        let t = t0 + 3 * ONE_MIN_MS;
        now.store(t, Ordering::Relaxed);
        let cycle = runner.plan().await.unwrap();
        assert_eq!(cycle.positions.len(), 1);
        let (size, entry) = (cycle.positions[0].size, cycle.positions[0].entry_price);
        assert_eq!(cycle.positions[0].pside, PositionSide::Short);

        assert!(cycle.hsl_overrides.is_empty(), "{:?}", cycle.hsl_overrides);
        let plan = runner.plan_orders(&cycle, &[]).await.unwrap();
        exec.execute(&plan, t).await.unwrap();
        let orders = ex.fetch_open_orders().await.unwrap();
        let closes: Vec<_> = orders.iter().filter(|o| o.reduce_only).collect();
        assert_eq!(closes.len(), 1, "{orders:?}");
        assert_eq!((closes[0].side, closes[0].qty), (Side::Buy, size));
        assert!((closes[0].price - entry * 0.96).abs() <= 0.1);
    }

    #[test]
    fn state_round_trips_through_json() {
        let mut st = PaperState::new(1000.0, 5);
        st.fill(
            &order(Side::Sell, PositionSide::Short, 1.5, 10.0, 0),
            10.0,
            true,
            &spec(),
            7,
        );
        st.open_orders
            .push(order(Side::Buy, PositionSide::Short, 1.0, 9.0, 8));
        let text = serde_json::to_string(&st).unwrap();
        let back: PaperState =
            serde_json::from_value(crate::jsonexact::parse_exact(&text).unwrap()).unwrap();
        assert_eq!(back, st);
    }
}
