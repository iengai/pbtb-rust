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
//! - no funding, no liquidation, no partial fills.
//!
//! The closed 1m candles come from the runner's [`MinuteTap`] when it holds
//! every minute a sweep needs (line 9 publishes its REST and kline-stream
//! bars there), else from Bybit's REST kline endpoint.
//!
//! The account is saved through a [`PaperStore`] after every change, so a
//! restarted task resumes it. Its JSON is the runner's own: a Python paper
//! account (`paper_state.json`) is not read, and the runner keeps its own
//! object beside it.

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
        let c_mult = if spec.contract_size > 0.0 {
            spec.contract_size
        } else {
            1.0
        };
        let increases = matches!(
            (order.pside, order.side),
            (PositionSide::Long, Side::Buy) | (PositionSide::Short, Side::Sell)
        );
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
                .filter(|o| ts >= o.created_ms / ONE_MIN_MS * ONE_MIN_MS + ONE_MIN_MS)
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
    store: Arc<dyn PaperStore>,
    state: tokio::sync::Mutex<PaperState>,
    markets: Mutex<HashMap<String, MarketSpec>>,
    prices: Mutex<HashMap<String, f64>>,
    buffer: f64,
    wall: Arc<dyn Fn() -> u64 + Send + Sync>,
    last_sweep_ms: Mutex<u64>,
    tap: MinuteTap,
}

impl PaperExchange {
    /// Resume the stored account, or start one at `balance`.
    pub async fn open(
        public: Arc<dyn ExchangeClient>,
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
            store,
            state: tokio::sync::Mutex::new(state),
            markets: Mutex::new(HashMap::new()),
            prices: Mutex::new(HashMap::new()),
            buffer: buffer.max(0.0),
            wall,
            last_sweep_ms: Mutex::new(0),
            tap: MinuteTap::default(),
        })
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

    /// Fill resting orders from the 1m candles closed since the last sweep.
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
        if st.open_orders.is_empty() {
            return Ok(());
        }
        let last_closed = (now / ONE_MIN_MS * ONE_MIN_MS).saturating_sub(ONE_MIN_MS);
        let mut symbols: Vec<String> = st.open_orders.iter().map(|o| o.symbol.clone()).collect();
        symbols.sort();
        symbols.dedup();
        let mut changed = false;
        for symbol in symbols {
            let Some(spec) = self.spec(&symbol) else {
                continue;
            };
            let first_eligible = st
                .open_orders
                .iter()
                .filter(|o| o.symbol == symbol)
                .map(|o| o.created_ms / ONE_MIN_MS * ONE_MIN_MS + ONE_MIN_MS)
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
            changed |= st.sweep_symbol(&symbol, &candles, last_closed, self.buffer, &spec);
        }
        if changed {
            self.save(&st).await;
        }
        Ok(())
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
        let ex = PaperExchange::open(public.clone(), store.clone(), 500.0, 0.0, wall.clone())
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
        let again = PaperExchange::open(public, store, 500.0, 0.0, wall)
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
        let ex = PaperExchange::open(public, store, 500.0, 0.0, Arc::new(|| 0))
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
        let ex = PaperExchange::open(public, Arc::new(MemoryStore::default()), 500.0, 0.0, wall)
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
            PaperExchange::open(public, store, 10_000.0, 0.0, wall.clone())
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
