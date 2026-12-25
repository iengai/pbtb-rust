//! Line-9 planning loop: exchange state -> orchestrator input -> ideal orders
//! (passivbot v9 `calc_ideal_orders_orchestrator` and
//! `_calculate_prepared_ideal_orders`), and the order plan of a cycle
//! (`plan_orders`: reconciliation and `execute_order_plan` up to the
//! connector writes, one write per cycle or the HSL protective wave).
//! [`executor`] sends a plan; the binary logs the plan, and with `--live`
//! sends it.
//!
//! Cross-cycle state kept here: the markets, 1m/1h candle buffers, fills and
//! closed pnl since the fill-history start (`fill_history_start`), the EMA
//! cache, the symbols the process has tracked, the hysteresis balance, the
//! trailing bundles and anchors, the pages of an unfinished anchor backfill,
//! the entry-cooldown position-delta guard,
//! the realized-loss memory origin, the coin HSL replays, the acknowledged
//! entries being followed (`entry_confirm`) and the shared OHLCV rate-limit
//! backoff.
//!
//! Known differences from passivbot v9.0.0, each a degraded path the
//! runner does not take:
//! - EMA fallbacks (cached forager values, open-tail projection, gap
//!   budget): a symbol whose candles do not reach the last finalized minute
//!   has missing inputs instead, except for close spans, which are carried
//!   from an earlier cycle within the fallback age (D38).
//! - The trailing anchor's running fill sizes start flat at the first fill
//!   of the runner's fill history, not of passivbot's persisted fill cache,
//!   and a same-millisecond cohort is taken in execution-id order. The degraded
//!   anchor ignores the exchange's position open time, which the runner's
//!   position rows do not carry (the update time is never earlier).
//! - `forager_ranking_ready` turns true from the second cycle (one full
//!   candle sweep), not when the background forager refresh latches it.
//! - Fee normalisation of the fill ledger: `fee_paid = -fee` as reported.
//! - A trailing anchor older than the 1m buffer cap
//!   (`live.max_memory_candles_per_symbol`) folds only the capped rows;
//!   passivbot prefixes the older range with coarser candles.
//! - Fills are fetched within the cycle, so there is no fill-confirmation
//!   pending state (passivbot plans `tp_only` on every symbol and exposes no
//!   realized memory while a fill it saw on the order stream is unconfirmed),
//!   and no `position_fill_sync` write gate.
//! - No authorized EMA-unavailable entry cancellations
//!   (`_orchestrator_ema_entry_cancellation_order_keys`): on a `manual` side
//!   every resting order stays.
//! - Orders are sorted by market distance at the planning quotes, not at a
//!   quote fetched for the sort.
//! - OHLCV pages are fetched one after another, not concurrently.
//! - A page that exhausts its retries starts no REST-failure cooldown
//!   (`_defer_rest_failure`).
//! - A failed HSL source read whose held rows end over an hour before now
//!   makes the symbol's open pairs unavailable instead of forward-filling.

use super::bot_params::{ConfigV9, PSIDES};
use super::closes::SharedCloses;
use super::emas::Candle;
use super::entry_confirm::EntryConfirmations;
use super::hsl::{self, CaptureInput, HslState, LedgerFill, Quote, Wave};
use super::ohlcv_retry;
use super::realized::{self, FactSide, RealizedFill, RealizedMemory};
use super::snapshot::{
    candle_needs, AccountState, ExchangeSpec, InputBuilder, SideState, SymbolState, ONE_HOUR_MS,
    ONE_MIN_MS,
};
use super::trailing::{
    self, bundle_value, fill_increases_position, merge_anchor, DeltaGuard, TrailingAnchors,
};
use super::universe::{AccountView, MarketInfo, Modes, Universe};
use crate::churn::{ChurnGate, ChurnParams};
use crate::exchange_config::ExchangeConfigurator;
use crate::execute::Executor;
use crate::execute::WaveReport;
use crate::market_filter::{MarketFilter, MarketSnapshot, SnapshotProvider};
use crate::paper::MinuteTap;
use crate::reconcile::{
    self, cancel_first_barrier, cap_cancels, pb_order_type_from_custom_id, CloseUnavailable,
    OrderRec, PbMode, Plan, PlannedOrder, RecentExecution, ReconcileParams,
};
use anyhow::{anyhow, bail, Context, Result};
use passivbot_rust::orchestrator::{
    ForagerSelectionDiagnostic, OrchestratorInput, OrchestratorOutput,
};
use passivbot_rust::types::TrailingPriceBundle;
use pb_exchange_bybit::bybit::ws::KlineFeed;
use pb_exchange_bybit::{
    ClosedPnl, ExchangeClient, ExchangeError, Fill, MarketSpec, OpenOrder, Position, PositionSide,
    Side, Ticker,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use tokio::time::Instant;

/// `init_markets` cadence: once an hour.
pub const MARKETS_RELOAD_INTERVAL_MS: u64 = 60 * 60 * 1000;
/// Overlap of the incremental fill refetch.
pub const FILLS_REFETCH_OVERLAP_MS: u64 = 60 * 60 * 1000;
/// Rows kept beyond the longest EMA window.
const CANDLE_MARGIN_ROWS: u64 = 120;
/// How far before the last finalized minute the held rows of a failed HSL
/// source read may end and still be projected (forward-filled) for an open
/// position. The runner's own bound (passivbot forward-fills any lag): the
/// candle phase normally keeps the tail current, and a longer gap is a cold
/// window filled oldest-first.
const HSL_STALE_TAIL_MS: u64 = 60 * ONE_MIN_MS;
/// Newest shared closes compared with the exchange's before a start uses the
/// file; they and a short downtime fit one 1000-row page.
const SHARED_OVERLAP_MS: u64 = 60 * ONE_MIN_MS;
/// A shared file this far behind is brought up to date with one REST page, so
/// that the next start's overlap and gap fit one page too.
const SHARED_TOP_UP_MS: u64 = 12 * 60 * ONE_MIN_MS;
/// A top-up delays the next cycle by this long at most; a failed one waits
/// before the next try.
const SHARED_TOP_UP_BUDGET: std::time::Duration = std::time::Duration::from_secs(3);
const SHARED_TOP_UP_RETRY_MS: u64 = 10 * ONE_MIN_MS;
/// Ticker fetches per cycle when a response lacks a symbol with exposure.
const QUOTE_ATTEMPTS: u32 = 2;
/// An unchanged forager selection is logged again after this long, as
/// passivbot's score-detail line (`_forager_selection_debug_interval_ms`).
const FORAGER_LOG_EVERY_MS: u64 = 5 * ONE_MIN_MS;

fn pside_name(p: PositionSide) -> &'static str {
    match p {
        PositionSide::Long => "long",
        PositionSide::Short => "short",
    }
}

fn side_name(s: Side) -> &'static str {
    match s {
        Side::Buy => "buy",
        Side::Sell => "sell",
    }
}

/// Result of one planning cycle.
pub struct Cycle {
    /// The planner's symbols; `symbol_idx` indexes it.
    pub symbols: Vec<String>,
    pub input: Value,
    pub output: OrchestratorOutput,
    pub orders: Vec<PlannedOrder>,
    pub open_orders: Vec<OpenOrder>,
    pub positions: Vec<Position>,
    /// The quotes the input was built from, as market snapshots.
    pub quotes: HashMap<String, MarketSnapshot>,
    /// `PB_modes` after the cycle (`_apply_orchestrator_symbol_states`).
    pub pb_modes: BTreeMap<(String, PositionSide), PbMode>,
    /// Sides whose close branch the engine could not evaluate.
    pub close_unavailable: CloseUnavailable,
    /// HSL mode-override reasons of this cycle by (pside, symbol).
    pub hsl_overrides: BTreeMap<(&'static str, String), String>,
    /// The (symbol, side) pairs the HSL wave puts in `panic` or `halted`.
    pub hsl_panic: BTreeSet<(String, PositionSide)>,
}

#[derive(Debug, Default)]
struct Buffers {
    m1: Vec<Candle>,
    h1: Vec<Candle>,
    /// First 1m row a held trailing side needs; the buffer keeps rows back
    /// to it (within `live.max_memory_candles_per_symbol`).
    trailing_floor: Option<u64>,
    /// Consecutive pages of an anchor backfill that has not reached `m1` yet.
    /// They join `m1` only once they do, so `m1` never has a gap from a
    /// backfill cut short.
    backfill: Vec<Candle>,
}

pub struct LiveRunner9 {
    cfg: ConfigV9,
    client: Arc<dyn ExchangeClient>,
    wall: Arc<dyn Fn() -> u64 + Send + Sync>,
    /// The exchange's own hedge-mode capability.
    exchange_hedge_mode: bool,
    hedge_mode_on_reload: bool,
    pending_budget_errors: usize,
    markets: BTreeMap<String, MarketSpec>,
    markets_loaded_ms: u64,
    universe: Universe,
    candles: HashMap<String, Buffers>,
    fills: Vec<Fill>,
    closed_pnl: Vec<ClosedPnl>,
    fills_synced_ms: Option<u64>,
    /// Oldest fill time the ledger must cover.
    fills_floor_ms: u64,
    builder: InputBuilder,
    tracked: BTreeSet<String>,
    previous_balance: Option<f64>,
    trailing: BTreeMap<(String, &'static str), TrailingPriceBundle>,
    trailing_held: BTreeSet<(String, &'static str)>,
    anchors: TrailingAnchors,
    delta_guard: DeltaGuard,
    realized: RealizedMemory,
    hsl: HslState,
    /// HSL candle sources: 1m rows over the HSL history window of every
    /// symbol held or filled in it.
    hsl_m1: BTreeMap<String, Vec<hsl::MinuteClose>>,
    /// Symbols whose last HSL source read failed, and whether the rows held
    /// for each still end within `HSL_STALE_TAIL_MS` of the last finalized
    /// minute.
    hsl_failed: BTreeMap<String, bool>,
    /// The HSL closes the line-9 bots of this host share (D55).
    shared_closes: SharedCloses,
    /// Per symbol, the newest minute this process knows to be in its shared
    /// file, and the time from which a top-up may run.
    shared_tails: BTreeMap<String, (u64, u64)>,
    /// Where the next candle refresh starts among the symbols without
    /// exposure.
    candle_cursor: usize,
    /// Closed 1m and 1h bars from the public kline stream (D46).
    candle_feed: Option<KlineFeed>,
    /// A paper account's sweep, sharing the closed 1m bars read here.
    paper_tap: Option<MinuteTap>,
    /// Per side (long, short): what the last `[forager] selection` line
    /// showed and when it went out.
    forager_log: [Option<(SelectionKey, u64)>; 2],
    /// Shared rate-limit backoff of every OHLCV page fetch.
    ohlcv_gate: ohlcv_retry::Gate,
    /// Per-symbol start of the 1h window (`pin_h1_start`).
    h1_start: BTreeMap<String, u64>,
    churn: ChurnGate,
    entry_confirmations: EntryConfirmations,
    market_filter: MarketFilter,
    snapshots: SnapshotProvider,
    /// Monotonic seconds for the churn gate.
    mono: Arc<dyn Fn() -> f64 + Send + Sync>,
    pub cycles: u64,
}

impl LiveRunner9 {
    pub fn new(
        cfg: ConfigV9,
        client: Arc<dyn ExchangeClient>,
        wall: Arc<dyn Fn() -> u64 + Send + Sync>,
        exchange_hedge_mode: bool,
    ) -> Result<Self> {
        // Coin scope is the only HSL scope with a recorded parity check.
        hsl::check_supported(&cfg, &[hsl::Mode::Coin])?;
        // The loss gate changes close-first, capacity priority, close
        // matching and the cancel barrier; none of that is ported.
        if crate::v9::realized::loss_realization_policy(&cfg)?.1 {
            bail!("bot.portfolio.risk.loss_realization.loss_gate.enabled is not supported by this runner");
        }
        let f = |key: &str, default: f64| {
            cfg.live_value(key)
                .ok()
                .and_then(Value::as_f64)
                .unwrap_or(default)
        };
        let churn = ChurnGate::new(ChurnParams {
            activation_count: cfg
                .live_value("order_replacement_churn_gate_activation_count")
                .ok()
                .and_then(Value::as_i64)
                .unwrap_or(10),
            window_seconds: f("order_replacement_churn_gate_window_minutes", 10.0) * 60.0,
            stability_seconds: f("order_replacement_churn_gate_stability_minutes", 2.0) * 60.0,
            market_dist_pct: f(
                "order_replacement_churn_gate_market_distance_fraction",
                0.005,
            ),
            tolerance: f("order_match_tolerance_fraction", 0.0002),
            max_sample_gap_seconds: ChurnParams::max_sample_gap(f("execution_delay_seconds", 2.0)),
        });
        let market_filter =
            MarketFilter::new(f("limit_order_create_max_market_distance_fraction", 0.8))?;
        let start = std::time::Instant::now();
        Ok(Self {
            cfg,
            client,
            wall,
            exchange_hedge_mode,
            hedge_mode_on_reload: false,
            pending_budget_errors: 0,
            markets: BTreeMap::new(),
            markets_loaded_ms: 0,
            universe: Universe::default(),
            candles: HashMap::new(),
            fills: Vec::new(),
            closed_pnl: Vec::new(),
            fills_synced_ms: None,
            fills_floor_ms: 0,
            builder: InputBuilder::new(),
            tracked: BTreeSet::new(),
            previous_balance: None,
            trailing: BTreeMap::new(),
            trailing_held: BTreeSet::new(),
            anchors: TrailingAnchors::default(),
            delta_guard: DeltaGuard::default(),
            realized: RealizedMemory::new(),
            hsl: HslState::default(),
            hsl_m1: BTreeMap::new(),
            hsl_failed: BTreeMap::new(),
            shared_closes: SharedCloses::default(),
            shared_tails: BTreeMap::new(),
            candle_feed: None,
            paper_tap: None,
            forager_log: [None, None],
            candle_cursor: 0,
            ohlcv_gate: ohlcv_retry::Gate::default(),
            h1_start: BTreeMap::new(),
            churn,
            entry_confirmations: EntryConfirmations::default(),
            market_filter,
            snapshots: SnapshotProvider::new(),
            mono: Arc::new(move || start.elapsed().as_secs_f64()),
            cycles: 0,
        })
    }

    /// Read and write the HSL closes in the host's shared files.
    pub fn share_closes(&mut self, dir: std::path::PathBuf) {
        self.shared_closes = SharedCloses::new(dir);
    }

    /// Hedge mode on the account before the first write
    /// (`update_exchange_config`); the hourly market reload sets it again
    /// from then on, as `init_markets` does.
    pub async fn configure_exchange(&mut self) -> Result<()> {
        self.set_hedge_mode_with_retries().await?;
        self.hedge_mode_on_reload = true;
        tracing::info!("[config] hedge mode set");
        Ok(())
    }

    /// Failures of the hourly maintenance (hedge mode, market reload) since
    /// the last call: each is charged to the error budget, as
    /// `restart_bot_on_too_many_errors` does in passivbot's maintenance loop.
    pub fn take_budget_errors(&mut self) -> usize {
        std::mem::take(&mut self.pending_budget_errors)
    }

    /// Python's three attempts on transport errors.
    async fn set_hedge_mode_with_retries(&self) -> Result<()> {
        for attempt in 1..=3u64 {
            match self.client.set_hedge_mode().await {
                Ok(()) => return Ok(()),
                Err(e @ (ExchangeError::Network(_) | ExchangeError::RateLimited { .. }))
                    if attempt < 3 =>
                {
                    tracing::warn!(attempt, error = %e, "[init_markets] update_exchange_config error; retrying in {}s", 5 * attempt);
                    tokio::time::sleep(std::time::Duration::from_secs(5 * attempt)).await;
                }
                Err(e) => return Err(e.into()),
            }
        }
        unreachable!("loop returns")
    }

    /// `live.execution.max_n_cancellations_per_batch`.
    pub fn max_cancels_per_batch(&self) -> usize {
        self.live_f64("max_n_cancellations_per_batch", 5.0).max(0.0) as usize
    }

    /// Replace the monotonic clock of the churn gate and of the trailing
    /// anchors' fill-confirmation wait (a replay harness).
    pub fn set_monotonic_clock(&mut self, mono: Arc<dyn Fn() -> f64 + Send + Sync>) {
        self.mono = mono;
    }

    /// Start a symbol's 1h EMA window at `start_ms` instead of the full fold
    /// window: a replay harness reproducing a Python candle cache that holds
    /// less 1h history than the fold reads.
    pub fn pin_h1_start(&mut self, symbol: &str, start_ms: u64) {
        self.h1_start.insert(symbol.to_string(), start_ms);
    }

    pub fn config(&self) -> &ConfigV9 {
        &self.cfg
    }

    /// Age at which HSL scope owners are rebuilt (default
    /// [`hsl::RECYCLE_AFTER_MS`]).
    pub fn set_hsl_recycle_after_ms(&mut self, ms: i64) {
        self.hsl.recycle_after_ms = ms;
    }

    /// The HSL replays' retained-state counters, for the heartbeat.
    pub fn hsl_cache_totals(&self) -> BTreeMap<String, usize> {
        self.hsl.replays.cache_totals()
    }

    pub fn markets(&self) -> &BTreeMap<String, MarketSpec> {
        &self.markets
    }

    fn live_f64(&self, key: &str, default: f64) -> f64 {
        self.cfg
            .live_value(key)
            .ok()
            .and_then(Value::as_f64)
            .unwrap_or(default)
    }

    /// `filter_markets` + `coin_to_symbol`: the active linear USDT market of
    /// a coin.
    fn coin_symbol(markets: &BTreeMap<String, MarketSpec>, coin: &str) -> Option<String> {
        let s = format!("{coin}/USDT:USDT");
        markets.get(&s).filter(|m| m.active).map(|_| s)
    }

    pub async fn reload_markets(&mut self, now: u64) -> Result<()> {
        let markets = self.client.load_markets().await?;
        self.markets = markets.into_iter().map(|m| (m.symbol.clone(), m)).collect();
        self.markets_loaded_ms = now;
        let markets = &self.markets;
        self.cfg
            .resolve_coin_overrides(|c| Self::coin_symbol(markets, c))?;
        self.universe = Universe::resolve(&self.cfg, |c| Self::coin_symbol(markets, c))?;
        if !self.universe.unmapped.is_empty() {
            tracing::warn!(coins = ?self.universe.unmapped, "[universe] listed coins without an active market");
        }
        tracing::info!(
            markets = self.markets.len(),
            approved_long = self.universe.approved_minus_ignored[0].len(),
            approved_short = self.universe.approved_minus_ignored[1].len(),
            "markets loaded"
        );
        Ok(())
    }

    /// The oldest fill the planner reads, `_pnl_history_acquisition_lookback`: the earliest start the realized
    /// memory and HSL need, else the risk bootstrap horizon (the window a
    /// fresh passivbot fill cache is built from, which the trailing anchors'
    /// running sizes count from).
    fn fill_history_start(&mut self, now: u64) -> Result<u64> {
        let mut starts = Vec::new();
        if realized::uses_realized_pnl(&self.cfg)? {
            let origin = self.realized.start_ms(&self.cfg, now as i64)?;
            starts.push(origin.max(0) as u64);
        }
        if hsl::enabled(&self.cfg)? {
            let h = hsl::history_start_ms(&self.cfg, now as i64)?;
            starts.push(h.max(0) as u64);
        }
        if starts.is_empty() {
            let (minutes, _) = realized::bootstrap_horizon_minutes(&self.cfg)?;
            starts.push(now.saturating_sub((minutes * 60_000.0 + 0.5).floor() as u64));
        }
        Ok(starts.into_iter().min().unwrap_or(now))
    }

    /// Startup: markets, universe, fill history.
    pub async fn warmup(&mut self) -> Result<()> {
        let now = (self.wall)();
        if let Err(e) = self.client.sync_time().await {
            tracing::warn!(error = %e, "[time] exchange clock sync failed");
        }
        self.reload_markets(now).await?;
        self.fills_floor_ms = self.fill_history_start(now)?;
        self.refresh_fills(now).await?;
        tracing::info!(
            fills = self.fills.len(),
            closed_pnl = self.closed_pnl.len(),
            since_ms = self.fills_floor_ms,
            "fill history loaded"
        );
        Ok(())
    }

    async fn refresh_fills(&mut self, now: u64) -> Result<()> {
        let since = self
            .fills_synced_ms
            .map(|t| t.saturating_sub(FILLS_REFETCH_OVERLAP_MS))
            .unwrap_or(self.fills_floor_ms)
            .max(self.fills_floor_ms);
        let new = self.client.fetch_fills(None, Some(since), None).await?;
        for f in new {
            if !self.fills.iter().any(|x| x.id == f.id) {
                self.fills.push(f);
            }
        }
        self.fills
            .sort_by(|a, b| (a.timestamp_ms, &a.id).cmp(&(b.timestamp_ms, &b.id)));
        let new = self.client.fetch_closed_pnl(Some(since), None).await?;
        for p in new {
            if !self
                .closed_pnl
                .iter()
                .any(|x| x.order_id == p.order_id && x.timestamp_ms == p.timestamp_ms)
            {
                self.closed_pnl.push(p);
            }
        }
        self.fills_synced_ms = Some(now);
        Ok(())
    }

    /// Use `feed` as the candle source between REST refreshes; REST still
    /// covers startup, gaps and reconnects (D46).
    pub fn set_candle_feed(&mut self, feed: KlineFeed) {
        self.candle_feed = Some(feed);
    }

    /// Publish the closed 1m bars read here into a paper account's `tap`.
    pub fn set_paper_tap(&mut self, tap: MinuteTap) {
        self.paper_tap = Some(tap);
    }

    /// Rows each candle buffer of `symbol` keeps at `end_m1`: (1m, 1h).
    fn candle_keep(&self, symbol: &str, end_m1: u64) -> Result<(usize, usize)> {
        let (m1_need, h1_span) = candle_needs(&self.cfg, symbol)?;
        let m1_rows = m1_need as u64 + CANDLE_MARGIN_ROWS;
        let h1_rows = (2.0 * h1_span).ceil() as u64;
        let m1 = match self.candles.get(symbol).and_then(|b| b.trailing_floor) {
            Some(floor) => (end_m1.saturating_sub(floor) / ONE_MIN_MS + 1)
                .min(self.m1_cap())
                .max(m1_rows),
            None => m1_rows,
        };
        Ok((m1 as usize, (h1_rows + CANDLE_MARGIN_ROWS) as usize))
    }

    /// Append the stream's closed bars to the candle buffers. A bar extends
    /// a buffer only when it is the next one after the buffer's last row:
    /// history before the first row and any gap stay with the REST refresh,
    /// which fetches from the buffer's last row on.
    fn apply_stream_candles(&mut self, now: u64) -> Result<()> {
        let Some(feed) = &self.candle_feed else {
            return Ok(());
        };
        let mut bars = feed.take();
        if bars.is_empty() {
            return Ok(());
        }
        bars.sort_by(|a, b| {
            (&a.symbol, a.period_ms)
                .cmp(&(&b.symbol, b.period_ms))
                .then(a.candle[0].total_cmp(&b.candle[0]))
        });
        let end_m1 = now / ONE_MIN_MS * ONE_MIN_MS - ONE_MIN_MS;
        let end_h1 = now / ONE_HOUR_MS * ONE_HOUR_MS - ONE_HOUR_MS;
        let mut applied = 0usize;
        for group in bars.chunk_by(|a, b| a.symbol == b.symbol && a.period_ms == b.period_ms) {
            let (symbol, period) = (&group[0].symbol, group[0].period_ms);
            if !self.candles.contains_key(symbol) {
                continue;
            }
            let (keep_m1, keep_h1) = self.candle_keep(symbol, end_m1)?;
            let (end, keep) = match period {
                ONE_MIN_MS => (end_m1, keep_m1),
                ONE_HOUR_MS => (end_h1, keep_h1),
                _ => continue,
            };
            let buf = self.candles.get_mut(symbol).expect("buffer");
            let rows = if period == ONE_MIN_MS {
                &mut buf.m1
            } else {
                &mut buf.h1
            };
            let fresh: Vec<[f64; 6]> = group.iter().map(|b| b.candle).collect();
            applied += extend_contiguous(rows, &fresh, period, end, keep);
            if let (Some(tap), ONE_MIN_MS) = (&self.paper_tap, period) {
                tap.publish(symbol, &closed(&fresh, end));
            }
        }
        tracing::debug!(received = bars.len(), applied, "[candle] kline stream bars");
        Ok(())
    }

    /// Fetch the finalized 1m and 1h candles a symbol is missing.
    async fn refresh_candles(&mut self, symbol: &str, now: u64, deadline: Instant) -> Result<()> {
        let (m1_need, h1_span) = candle_needs(&self.cfg, symbol)?;
        let m1_rows = m1_need as u64 + CANDLE_MARGIN_ROWS;
        // A bias-corrected 1h value folds the last `ceil(2 * span)` rows.
        let h1_rows = (2.0 * h1_span).ceil() as u64;
        let end_m1 = now / ONE_MIN_MS * ONE_MIN_MS - ONE_MIN_MS;
        let end_h1 = now / ONE_HOUR_MS * ONE_HOUR_MS - ONE_HOUR_MS;
        let buf = self.candles.entry(symbol.to_string()).or_default();
        let m1_since = match buf.m1.last() {
            Some(c) if c.ts >= end_m1 => None,
            Some(c) => Some(c.ts + ONE_MIN_MS),
            None => Some(end_m1.saturating_sub((m1_rows - 1) * ONE_MIN_MS)),
        };
        let h1_since = if h1_rows == 0 {
            None
        } else {
            match buf.h1.last() {
                Some(c) if c.ts >= end_h1 => None,
                Some(c) => Some(c.ts + ONE_HOUR_MS),
                None => Some(end_h1.saturating_sub((h1_rows - 1) * ONE_HOUR_MS)),
            }
        };
        if let Some(since) = m1_since {
            let rows = self
                .fetch_range(symbol, "1m", since, end_m1, ONE_MIN_MS, deadline)
                .await?;
            if let Some(tap) = &self.paper_tap {
                tap.publish(symbol, &closed(&rows, end_m1));
            }
            let (keep, _) = self.candle_keep(symbol, end_m1)?;
            let buf = self.candles.get_mut(symbol).expect("buffer");
            merge(&mut buf.m1, rows, end_m1, keep);
        }
        if let Some(since) = h1_since {
            let rows = self
                .fetch_range(symbol, "1h", since, end_h1, ONE_HOUR_MS, deadline)
                .await?;
            let (_, keep) = self.candle_keep(symbol, end_m1)?;
            let buf = self.candles.get_mut(symbol).expect("buffer");
            merge(&mut buf.h1, rows, end_h1, keep);
        }
        Ok(())
    }

    /// Rows from `since` through `end`, paging past the client's per-call cap.
    async fn fetch_range(
        &self,
        symbol: &str,
        timeframe: &str,
        since: u64,
        end: u64,
        period: u64,
        deadline: Instant,
    ) -> Result<Vec<[f64; 6]>> {
        let mut out = Vec::new();
        self.fetch_range_into(&mut out, symbol, timeframe, since, end, period, deadline)
            .await?;
        Ok(out)
    }

    /// `fetch_range` into `out`, which keeps the pages that arrived before
    /// an error.
    #[allow(clippy::too_many_arguments)]
    async fn fetch_range_into(
        &self,
        out: &mut Vec<[f64; 6]>,
        symbol: &str,
        timeframe: &str,
        mut since: u64,
        end: u64,
        period: u64,
        deadline: Instant,
    ) -> Result<()> {
        for _ in 0..100 {
            let page = self
                .ohlcv_gate
                .fetch(ohlcv_retry::BYBIT, deadline, symbol, || {
                    self.client
                        .fetch_ohlcv(symbol, timeframe, Some(since), 1000)
                })
                .await?;
            let Some(last) = page.last().map(|c| c[0] as u64) else {
                break;
            };
            out.extend(page);
            if last >= end || last < since {
                break;
            }
            since = last + period;
        }
        Ok(())
    }

    /// Most 1m rows a symbol's buffer keeps
    /// (`live.max_memory_candles_per_symbol`).
    fn m1_cap(&self) -> u64 {
        self.cfg
            .live_value("max_memory_candles_per_symbol")
            .ok()
            .and_then(Value::as_u64)
            .filter(|&c| c > 0)
            .unwrap_or(200_000)
    }

    /// Backfill 1m candles back to a trailing anchor older than the buffer,
    /// or as far as the buffer cap reaches. Only rows before the buffer's
    /// first row are taken: the buffer already holds finalized rows from
    /// there on, and a page reaching the present would carry the still-open
    /// minute. An attempt cut short keeps its pages and the next cycle goes on
    /// after them: weeks of 1m rows do not fit one phase budget once Bybit
    /// starts refusing pages.
    async fn backfill_m1(&mut self, symbol: &str, anchor_ms: u64, deadline: Instant) -> Result<()> {
        let cap = self.m1_cap();
        let first = (anchor_ms / ONE_MIN_MS + 1) * ONE_MIN_MS;
        let Some(buf) = self.candles.get_mut(symbol) else {
            return Ok(());
        };
        buf.trailing_floor = Some(buf.trailing_floor.map_or(first, |f| f.min(first)));
        let (Some(until), Some(newest)) = (buf.m1.first(), buf.m1.last()) else {
            return Ok(());
        };
        let (until, newest) = (until.ts, newest.ts);
        let start = first.max(newest.saturating_sub((cap - 1) * ONE_MIN_MS));
        let mut rows = std::mem::take(&mut buf.backfill);
        if until <= start {
            return Ok(());
        }
        let (gate, client) = (&self.ohlcv_gate, &self.client);
        let walked = walk_backfill(&mut rows, start, until, cap / 1000 + 2, |since| {
            gate.fetch(ohlcv_retry::BYBIT, deadline, symbol, move || {
                client.fetch_ohlcv_page(symbol, "1m", since, 1000)
            })
        })
        .await;
        let buf = self.candles.get_mut(symbol).expect("buffer");
        if let Err(e) = walked {
            let rows_held = rows.len();
            buf.backfill = rows;
            return Err(anyhow!("{e} (keeping {rows_held} rows)"));
        }
        tracing::info!(
            symbol,
            rows = rows.len(),
            "[trailing] anchor backfill complete"
        );
        prepend(&mut buf.m1, rows, start, until);
        Ok(())
    }

    /// The newest fill of every position side with its running size
    /// (contracts times `c_mult`).
    fn fill_anchors(&self) -> BTreeMap<(String, &'static str), trailing::FillAnchor> {
        trailing::latest_fill_anchors(self.fills.iter().map(|f| {
            let pside = pside_name(f.pside);
            let c_mult = self.markets.get(&f.symbol).map_or(1.0, |m| m.contract_size);
            let adds = fill_increases_position(pside, side_name(f.side), 0.0);
            (
                f.symbol.as_str(),
                pside,
                adds,
                f.qty * c_mult,
                f.timestamp_ms,
            )
        }))
    }

    /// `_get_last_increase_fill_timestamps` for one pair.
    fn last_increase_fill(&self, symbol: &str, pside: PositionSide, start_ms: u64) -> Option<i64> {
        self.fills
            .iter()
            .rev()
            .filter(|f| f.timestamp_ms >= start_ms && f.symbol == symbol && f.pside == pside)
            .find(|f| fill_increases_position(pside_name(pside), side_name(f.side), 0.0))
            .map(|f| f.timestamp_ms as i64)
    }

    /// The fill ledger with each order's closed pnl attached to its last fill
    /// and the fee as a signed impact.
    fn ledger(&self) -> Vec<(Fill, f64, f64)> {
        let mut pnl_by_order: HashMap<&str, f64> = HashMap::new();
        for p in &self.closed_pnl {
            *pnl_by_order.entry(p.order_id.as_str()).or_default() += p.pnl;
        }
        let mut last_fill: HashMap<&str, &str> = HashMap::new();
        for f in &self.fills {
            last_fill.insert(f.order_id.as_str(), f.id.as_str());
        }
        self.fills
            .iter()
            .map(|f| {
                let pnl = if last_fill.get(f.order_id.as_str()) == Some(&f.id.as_str()) {
                    pnl_by_order
                        .get(f.order_id.as_str())
                        .copied()
                        .unwrap_or(0.0)
                } else {
                    0.0
                };
                (f.clone(), pnl, -f.fee)
            })
            .collect()
    }

    /// One planning cycle.
    pub async fn plan(&mut self) -> Result<Cycle> {
        let now = (self.wall)();
        if now.saturating_sub(self.markets_loaded_ms) > MARKETS_RELOAD_INTERVAL_MS {
            // Before the signed hedge-mode call: an hour of drift is enough
            // to push the timestamp out of the receive window.
            if let Err(e) = self.client.sync_time().await {
                tracing::warn!(error = %e, "[hourly] exchange time sync failed");
            }
            let hedge = if self.hedge_mode_on_reload {
                self.set_hedge_mode_with_retries().await
            } else {
                Ok(())
            };
            if let Err(e) = match hedge {
                Ok(()) => self.reload_markets(now).await,
                Err(e) => Err(e.context("hedge mode")),
            } {
                tracing::warn!(error = %format!("{e:#}"), "[hourly] maintenance cycle failed | action=check_error_budget_then_retry");
                self.pending_budget_errors += 1;
                // Retried an hour later, as `init_markets` stamps its start.
                self.markets_loaded_ms = now;
            }
        }
        // A paper account sweeps its fills on the first account read: the
        // stream's newest closed bars reach its tap first.
        if self.paper_tap.is_some() {
            self.apply_stream_candles(now)?;
        }
        let account_ms = (self.wall)();
        let balance = self.client.fetch_balance().await.context("fetch_balance")?;
        let positions: Vec<Position> = self
            .client
            .fetch_positions()
            .await
            .context("fetch_positions")?
            .into_iter()
            .filter(|p| p.size != 0.0)
            .collect();
        let open_orders = self
            .client
            .fetch_open_orders()
            .await
            .context("fetch_open_orders")?;
        self.refresh_fills(now).await.context("refresh_fills")?;
        self.entry_confirmations
            .observe(&open_orders, &self.fills, &positions, account_ms);
        let raw = balance.total_usdt;
        if !raw.is_finite() {
            bail!("exchange balance is not finite");
        }
        let fraction = self.live_f64("balance_hysteresis_snap_fraction", 0.02);
        let snapped = trailing::snapped_balance(raw, self.previous_balance, fraction);
        self.previous_balance = Some(snapped);

        // `_required_first_timestamp_symbols`: listing times are acquired
        // only for the approved symbols of an enabled side with a minimum
        // coin age.
        let mut aged: BTreeSet<String> = BTreeSet::new();
        for (i, pside) in PSIDES.iter().enumerate() {
            if super::snapshot::is_pside_enabled(&self.cfg, pside)?
                && self.cfg.minimum_coin_age_days(pside)? > 0.0
            {
                aged.extend(self.universe.approved_minus_ignored[i].iter().cloned());
            }
        }

        // Universe and modes.
        let mut view = AccountView {
            now_ms: now,
            tracked: self.tracked.clone(),
            ..Default::default()
        };
        for p in &positions {
            view.held[usize::from(p.pside == PositionSide::Short)].insert(p.symbol.clone());
            view.tracked.insert(p.symbol.clone());
        }
        for o in &open_orders {
            view.tracked.insert(o.symbol.clone());
        }
        for (s, m) in &self.markets {
            view.markets.insert(
                s.clone(),
                MarketInfo {
                    active: m.active,
                    ineligible: (!m.active).then(|| "not active".to_string()),
                    inception_ms: m.launch_ms.filter(|_| aged.contains(s)).map(|t| t as i64),
                },
            );
        }
        let planner = Modes {
            cfg: &self.cfg,
            universe: &self.universe,
            account: &view,
        };
        let symbols = planner.live_symbols()?;
        let prepared = planner.mode_overrides(&symbols)?;
        let mut modes = prepared.clone();
        self.tracked = view.tracked.clone();
        self.tracked.extend(symbols.iter().cloned());

        // Candles; a symbol with exposure must have them.
        if let Some(feed) = &self.candle_feed {
            feed.set_symbols(&symbols);
        }
        self.apply_stream_candles(now)?;
        let has_exposure = |s: &str| {
            positions.iter().any(|p| p.symbol == s) || open_orders.iter().any(|o| o.symbol == s)
        };
        // Symbols with exposure go first: the phase shares one deadline. The
        // rest start where the last cycle's trailing run of failures began,
        // so a deadline spent on rate limits does not always miss the same
        // ones.
        let (exposed, mut rest): (Vec<&String>, Vec<&String>) =
            symbols.iter().partition(|s| has_exposure(s));
        let start = self.candle_cursor % rest.len().max(1);
        rest.rotate_left(start);
        let mut refreshed = Vec::with_capacity(rest.len());
        let candle_deadline = ohlcv_retry::phase_deadline();
        for (i, s) in exposed.iter().chain(&rest).enumerate() {
            let result = self.refresh_candles(s, now, candle_deadline).await;
            if i >= exposed.len() {
                refreshed.push(result.is_ok());
            }
            if let Err(e) = result {
                if has_exposure(s) && self.candles.get(*s).is_none_or(|b| b.m1.is_empty()) {
                    return Err(e.context(format!(
                        "{s}: candles unavailable for a symbol with exposure"
                    )));
                }
                tracing::warn!(symbol = %s, error = %e, "[candle] refresh failed; planning on cached candles");
            }
        }
        self.candle_cursor = next_candle_cursor(start, &refreshed);

        // Quotes. A bulk response can omit symbols; when it omits one with
        // exposure, tickers are fetched once more and merged over it, as
        // passivbot's missing-symbol retry, before the cycle gives up.
        let quoted = |t: &BTreeMap<String, Ticker>, s: &String| {
            t.get(s).is_some_and(|t| t.last.is_finite() && t.last > 0.0)
        };
        let mut tickers: BTreeMap<String, Ticker> = BTreeMap::new();
        for attempt in 1..=QUOTE_ATTEMPTS {
            tickers.extend(
                self.client
                    .fetch_tickers()
                    .await
                    .context("fetch_tickers")?
                    .into_iter()
                    .map(|t| (t.symbol.clone(), t)),
            );
            let missing: Vec<&String> = symbols
                .iter()
                .filter(|s| has_exposure(s) && !quoted(&tickers, s))
                .collect();
            if missing.is_empty() || attempt == QUOTE_ATTEMPTS {
                break;
            }
            tracing::warn!(
                ?missing,
                returned = tickers.len(),
                attempt,
                "[quote] tickers lack symbols with exposure; fetching again"
            );
        }
        let quoted_ms = (self.wall)();
        let fetched: Vec<Ticker> = tickers.values().cloned().collect();
        self.snapshots.ingest(&fetched, quoted_ms, None);
        let symbols: Vec<String> = symbols
            .into_iter()
            .filter(|s| {
                let ok = quoted(&tickers, s) && self.markets.contains_key(s);
                if !ok && has_exposure(s) {
                    tracing::error!(symbol = %s, returned = tickers.len(), "managed symbol absent from the quote cohort");
                }
                ok
            })
            .collect();
        if let Some(s) = positions
            .iter()
            .map(|p| &p.symbol)
            .chain(open_orders.iter().map(|o| &o.symbol))
            .find(|s| !symbols.contains(s))
        {
            bail!("managed symbol {s} absent from the planning cohort");
        }

        // Trailing bundles.
        let max_tail = self.live_f64("max_active_candle_tail_gap_minutes", 10.0);
        let mut held_now = BTreeSet::new();
        let mut unavailable: BTreeSet<(String, &'static str)> = BTreeSet::new();
        for buf in self.candles.values_mut() {
            buf.trailing_floor = None;
        }
        let fill_anchors = self.fill_anchors();
        let mono = (self.mono)();
        let mut trailing_sides = Vec::new();
        // One backfill per symbol, from the older anchor of its two sides.
        let mut backfill_from: BTreeMap<&str, u64> = BTreeMap::new();
        for p in &positions {
            let pside = pside_name(p.pside);
            if !trailing::is_trailing(&self.cfg, &p.symbol, pside)? {
                continue;
            }
            let key = (p.symbol.clone(), pside);
            held_now.insert(key.clone());
            if self
                .anchors
                .observe(&key, (p.size, p.entry_price), now, mono)
            {
                self.trailing
                    .insert(key.clone(), TrailingPriceBundle::default());
            }
            let (qty_step, c_mult) = self
                .markets
                .get(&p.symbol)
                .map_or((0.0, 1.0), |m| (m.qty_step, m.contract_size));
            let Some(anchor) = self.anchors.resolve(
                &key,
                fill_anchors.get(&key),
                |f| trailing::fill_matches_size(f, p.size, qty_step, c_mult),
                p.updated_ms,
                mono,
            ) else {
                unavailable.insert(key);
                continue;
            };
            backfill_from
                .entry(&p.symbol)
                .and_modify(|a| *a = anchor.min(*a))
                .or_insert(anchor);
            trailing_sides.push((p, pside, anchor));
        }
        let backfill_deadline = ohlcv_retry::phase_deadline();
        for (symbol, anchor) in backfill_from {
            if let Err(e) = self.backfill_m1(symbol, anchor, backfill_deadline).await {
                tracing::warn!(symbol, error = %e, "[trailing] anchor backfill failed");
            }
        }
        for (p, pside, anchor) in trailing_sides {
            let m1 = self
                .candles
                .get(&p.symbol)
                .map(|b| b.m1.as_slice())
                .unwrap_or(&[]);
            let last = tickers.get(&p.symbol).map(|t| t.last);
            match trailing::trailing_bundle(m1, anchor, now, last, max_tail) {
                Ok(b) => {
                    self.trailing.insert((p.symbol.clone(), pside), b);
                }
                Err(_) => {
                    unavailable.insert((p.symbol.clone(), pside));
                }
            }
        }
        for key in self.trailing_held.difference(&held_now) {
            self.trailing
                .insert(key.clone(), TrailingPriceBundle::default());
            self.anchors.forget(key);
        }
        self.trailing_held = held_now;
        for buf in self.candles.values_mut() {
            if buf.trailing_floor.is_none() {
                buf.backfill = Vec::new();
            }
        }

        // HSL wave -> mode overrides.
        if hsl::enabled(&self.cfg)? {
            self.refresh_hsl_sources(now, &positions)
                .await
                .context("HSL sources")?;
        }
        let ledger = self.ledger();
        let captured_ms = (self.wall)().max(quoted_ms).max(account_ms);
        let wave = self.hsl_wave(
            (account_ms, captured_ms),
            raw,
            &positions,
            &open_orders,
            &ledger,
            &tickers,
            quoted_ms,
        )?;
        let mut hsl_modes: [BTreeMap<String, String>; 2] = Default::default();
        for (i, side) in modes.iter().enumerate() {
            for (s, m) in side {
                if let Some(m) = m {
                    hsl_modes[i].insert(s.clone(), m.clone());
                }
            }
        }
        let hsl_reasons = wave.apply_mode_overrides(&symbols, &mut hsl_modes)?;
        let mut hsl_panic = BTreeSet::new();
        for symbol in &symbols {
            for (side, pside) in [("long", PositionSide::Long), ("short", PositionSide::Short)] {
                if matches!(wave.permission(symbol, side)?,
                    hsl::Permission::Action(a, _) if a == "panic" || a == "halted")
                {
                    hsl_panic.insert((symbol.clone(), pside));
                }
            }
        }
        for (i, side) in hsl_modes.into_iter().enumerate() {
            for (s, m) in side {
                modes[i].insert(s, Some(m));
            }
        }

        // Realized-loss memory.
        let memory = if realized::uses_realized_pnl(&self.cfg)? {
            let origin = self.realized.start_ms(&self.cfg, now as i64)?;
            let rows: Vec<RealizedFill> = ledger
                .iter()
                .filter(|(f, _, _)| f.timestamp_ms as i64 >= origin)
                .map(|(f, pnl, fee)| RealizedFill {
                    symbol: f.symbol.clone(),
                    position_side: match f.pside {
                        PositionSide::Long => FactSide::Long,
                        PositionSide::Short => FactSide::Short,
                    },
                    id: f.id.clone(),
                    timestamp_ms: f.timestamp_ms as i64,
                    pnl: *pnl,
                    fee_paid: *fee,
                    side: Some(side_name(f.side).to_string()),
                    qty: Some(f.qty.abs()),
                    price: Some(f.price),
                })
                .collect();
            Some(
                self.realized
                    .evaluate(&self.cfg, now as i64, &rows)?
                    .drawdown,
            )
        } else {
            None
        };

        // Entry cooldowns: fill history coverage, then the anchors.
        let covered_since = self.fills_floor_ms;
        let planner = Modes {
            cfg: &self.cfg,
            universe: &self.universe,
            account: &view,
        };
        planner.restrict_uncovered_entry_cooldowns(&symbols, &mut modes, |minutes| {
            now.saturating_sub(minutes * ONE_MIN_MS) >= covered_since
        })?;
        let mut anchors: BTreeMap<(String, &'static str), Option<i64>> = BTreeMap::new();
        for s in &symbols {
            for pside in [PositionSide::Long, PositionSide::Short] {
                let name = pside_name(pside);
                let minutes = planner.cooldown_lookback_minutes(name, s)?;
                if minutes == 0 {
                    anchors.insert((s.clone(), name), None);
                    continue;
                }
                let fill =
                    self.last_increase_fill(s, pside, now.saturating_sub(minutes * ONE_MIN_MS));
                let size = positions
                    .iter()
                    .find(|p| p.symbol == *s && p.pside == pside)
                    .map_or(0.0, |p| p.size.abs());
                let step = self.markets.get(s).map_or(0.0, |m| m.qty_step);
                let delta = self.delta_guard.update(s, name, size, step, now as i64)?;
                anchors.insert((s.clone(), name), merge_anchor(fill, delta));
            }
        }

        // Orchestrator input.
        let forager_ready = self.cycles > 0;
        let mut states = Vec::with_capacity(symbols.len());
        let empty: Vec<Candle> = Vec::new();
        for s in &symbols {
            let m = &self.markets[s];
            let t = &tickers[s];
            let buf = self.candles.get(s);
            let side_state = |pside: PositionSide| -> SideState {
                let name = pside_name(pside);
                let pos = positions
                    .iter()
                    .find(|p| p.symbol == *s && p.pside == pside);
                let size = pos.map_or(0.0, |p| p.signed_size());
                let resting_entry = size == 0.0
                    && open_orders.iter().any(|o| {
                        o.symbol == *s
                            && o.pside == pside
                            && !o.reduce_only
                            && pb_order_type_from_custom_id(o.client_id.as_deref())
                                .contains("entry")
                    });
                let key = (s.clone(), name);
                SideState {
                    mode: None,
                    prepared_mode: None,
                    size,
                    price: pos.map_or(0.0, |p| p.entry_price),
                    trailing: bundle_value(&self.trailing.get(&key).cloned().unwrap_or_default()),
                    trailing_available: !unavailable.contains(&key),
                    last_increase_fill_timestamp_ms: anchors.get(&key).copied().flatten(),
                    resting_entry,
                }
            };
            let mut long = side_state(PositionSide::Long);
            let mut short = side_state(PositionSide::Short);
            for (k, side) in [&mut long, &mut short].into_iter().enumerate() {
                side.mode = modes[k].get(s).cloned().flatten();
                side.prepared_mode = prepared[k].get(s).cloned().flatten();
            }
            let valid = t.bid.is_finite() && t.bid > 0.0 && t.ask.is_finite() && t.ask > 0.0;
            states.push(SymbolState {
                symbol: s.clone(),
                inception_timestamp_ms: m.launch_ms.filter(|_| aged.contains(s)).map(|v| v as i64),
                bid: if valid { t.bid } else { t.last },
                ask: if valid { t.ask } else { t.last },
                last_price: t.last,
                exchange: ExchangeSpec {
                    qty_step: m.qty_step,
                    price_step: m.price_step,
                    min_qty: m.min_qty,
                    min_cost: m.min_cost,
                    c_mult: m.contract_size,
                    maker_fee_fraction: m.maker_fee,
                    taker_fee_fraction: m.taker_fee,
                },
                active: m.active,
                exchange_cooldown_blocked: false,
                ema_unavailable: false,
                allow_missing_strategy_inputs: false,
                m1: buf.map_or(empty.as_slice(), |b| b.m1.as_slice()),
                h1: buf.map_or(empty.as_slice(), |b| {
                    let from = self.h1_start.get(s).copied().unwrap_or(0);
                    &b.h1[b.h1.partition_point(|c| c.ts < from)..]
                }),
                ranking_max_age_ms: 0,
                long,
                short,
            });
        }
        let account = AccountState {
            timestamp_ms: now as i64,
            balance: snapped,
            balance_raw: raw,
            forager_ranking_ready: [forager_ready, forager_ready],
            realized_pnl_drawdown: memory,
            auto_unstuck_configured: realized::unstuck_uses_realized_pnl(&self.cfg)?,
            exchange_hedge_mode: self.exchange_hedge_mode,
            approved: self.universe.approved_minus_ignored.clone(),
            prepared_symbols: states.len(),
        };
        let mut input = self.builder.build(&self.cfg, &account, &states)?;
        let missing = self.builder.missing_required().clone();
        if !missing.is_empty() {
            let forager = (0..2).any(|i| {
                super::snapshot::is_forager_mode(
                    &self.cfg,
                    PSIDES[i],
                    &self.universe.approved_minus_ignored[i],
                )
                .unwrap_or(false)
            });
            for st in states.iter_mut() {
                let Some(m) = missing.get(&st.symbol) else {
                    continue;
                };
                let strategy =
                    !m.close.is_empty() || !m.m1_log_range.is_empty() || !m.h1_log_range.is_empty();
                if strategy && forager && !has_exposure(&st.symbol) {
                    st.ema_unavailable = true;
                } else {
                    st.allow_missing_strategy_inputs = true;
                }
                tracing::warn!(symbol = %st.symbol, missing = ?m, ema_unavailable = st.ema_unavailable, "[ema] strategy inputs unavailable");
            }
            input = self.builder.build(&self.cfg, &account, &states)?;
        }
        let output = run_engine(&input)?;
        self.log_forager_selections(&output.diagnostics.forager_selections, &symbols, now);
        let orders = output
            .orders
            .iter()
            .map(|o| {
                let symbol = symbols
                    .get(o.symbol_idx)
                    .ok_or_else(|| anyhow!("order for unknown symbol_idx {}", o.symbol_idx))?
                    .clone();
                let order_type = serde_json::to_value(o.order_type)?
                    .as_str()
                    .unwrap_or("unknown")
                    .to_string();
                Ok(PlannedOrder {
                    symbol,
                    side: if o.qty > 0.0 { Side::Buy } else { Side::Sell },
                    pside: pside_of(&o.pside)?,
                    qty: o.qty.abs(),
                    price: o.price,
                    reduce_only: order_type.contains("close"),
                    market: serde_json::to_value(o.execution_type)?.as_str() == Some("market"),
                    risk_critical: serde_json::to_value(o.execution_priority)?.as_str()
                        == Some("risk_critical"),
                    order_type,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let mut close_unavailable = CloseUnavailable::default();
        for row in &output.diagnostics.close_availability {
            if serde_json::to_value(row.status)?.as_str() != Some("close_unavailable") {
                continue;
            }
            let symbol = symbols
                .get(row.symbol_idx)
                .ok_or_else(|| anyhow!("close availability for unknown symbol_idx"))?
                .clone();
            let pside = pside_of(&row.pside)?;
            let size = positions
                .iter()
                .find(|p| p.symbol == symbol && p.pside == pside)
                .map(Position::signed_size);
            close_unavailable.sides.insert((symbol, pside), size);
        }
        let stop = PbMode::parse(
            self.cfg
                .live_value("disapproved_position_mode")
                .ok()
                .and_then(Value::as_str)
                .unwrap_or("graceful_stop"),
        );
        let mut pb_modes: BTreeMap<(String, PositionSide), PbMode> = BTreeMap::new();
        for st in &output.diagnostics.symbol_states {
            let Some(symbol) = symbols.get(st.symbol_idx) else {
                continue;
            };
            for (k, (pside, active)) in [
                (PositionSide::Long, st.long.active),
                (PositionSide::Short, st.short.active),
            ]
            .into_iter()
            .enumerate()
            {
                let mode = match modes[k].get(symbol).cloned().flatten() {
                    Some(m) => PbMode::parse(&m),
                    None if active => PbMode::Normal,
                    None => stop,
                };
                pb_modes.insert((symbol.clone(), pside), mode);
            }
        }
        if !output.diagnostics.symbol_states.is_empty() {
            let extra: BTreeSet<String> = positions
                .iter()
                .map(|p| p.symbol.clone())
                .chain(open_orders.iter().map(|o| o.symbol.clone()))
                .collect();
            for symbol in extra {
                for (k, pside) in [PositionSide::Long, PositionSide::Short]
                    .into_iter()
                    .enumerate()
                {
                    pb_modes.entry((symbol.clone(), pside)).or_insert_with(|| {
                        match modes[k].get(&symbol).cloned().flatten() {
                            Some(m) => PbMode::parse(&m),
                            None => stop,
                        }
                    });
                }
            }
        }
        let quotes: HashMap<String, MarketSnapshot> = tickers
            .values()
            .filter_map(|t| {
                MarketSnapshot::from_ticker(t, quoted_ms).map(|q| (t.symbol.clone(), q))
            })
            .collect();
        self.cycles += 1;
        Ok(Cycle {
            symbols,
            input,
            output,
            orders,
            open_orders,
            positions,
            quotes,
            pb_modes,
            close_unavailable,
            hsl_overrides: hsl_reasons,
            hsl_panic,
        })
    }

    /// passivbot v9's order plan for a cycle: executable orders, churn
    /// evidence, reconciliation against the open orders, close-first
    /// creations, the cancel-first barrier, the pre-create market filter,
    /// churn admission, the create and cancel capacity and one write
    /// (`calc_orders_to_cancel_and_create` and `execute_order_plan` up to
    /// submission). With an HSL panic pair in play the cycle is the
    /// protective wave instead: no close-first, market panic closes skip the
    /// barrier, only the panic pairs' cancels and the panic closes remain,
    /// entries are cancelled first, and there is no one-write rule.
    pub async fn plan_orders(&mut self, cycle: &Cycle, recent: &[RecentExecution]) -> Result<Plan> {
        let now = (self.wall)();
        let hedge_mode = self.exchange_hedge_mode && self.cfg.config_hedge_mode()?;
        let params = ReconcileParams {
            hedge_mode,
            match_tolerance: self.live_f64("order_match_tolerance_fraction", 0.0002),
            max_cancels_per_batch: self.live_f64("max_n_cancellations_per_batch", 5.0).max(0.0)
                as usize,
            max_creates_per_batch: self.live_f64("max_n_creations_per_batch", 3.0).max(0.0)
                as usize,
            exact_unstuck_closes: true,
            inline_barrier: false,
        };
        let pos_size = |symbol: &str, pside: PositionSide| -> f64 {
            cycle
                .positions
                .iter()
                .find(|p| p.symbol == symbol && p.pside == pside)
                .map_or(0.0, |p| p.size)
        };
        let last = |symbol: &str| -> f64 { cycle.quotes.get(symbol).map_or(0.0, |q| q.last) };
        let mut ideal = reconcile::to_executable(&cycle.orders, &pos_size, &last);
        let mono = (self.mono)();
        let risk_pairs: HashSet<(String, PositionSide)> = cycle
            .orders
            .iter()
            .filter(|o| o.risk_critical)
            .map(|o| (o.symbol.clone(), o.pside))
            .collect();
        self.churn
            .evaluate(&cycle.symbols, &mut ideal, &risk_pairs, mono);
        let open: Vec<OrderRec> = cycle
            .open_orders
            .iter()
            .map(|o| reconcile::normalize_open_order(o, hedge_mode))
            .collect();
        let modes = |symbol: &str, pside: PositionSide| -> PbMode {
            cycle
                .pb_modes
                .get(&(symbol.to_string(), pside))
                .copied()
                .unwrap_or(PbMode::Normal)
        };
        let mut plan = reconcile::reconcile_with(
            &ideal,
            &open,
            &modes,
            &last,
            recent,
            now,
            &params,
            &cycle.close_unavailable,
        );
        // Held here, a missing entry's side takes no create slot.
        self.entry_confirmations.defer(&mut plan, hedge_mode);
        let uncovered = uncovered_closes(&plan.creates, &open, &cycle.positions, hedge_mode);
        let is_uncovered = |o: &OrderRec| uncovered.iter().any(|u| same_order(u, o));
        let protective = protective_targets(&plan, &cycle.hsl_panic);
        let postponed = if let Some(targets) = &protective {
            protective_wave(&mut plan, targets);
            protective_barrier(&mut plan, hedge_mode);
            cap_protective_cancels(&mut plan, params.max_cancels_per_batch, hedge_mode);
            Vec::new()
        } else {
            let postponed = close_first(&mut plan, &is_uncovered, hedge_mode);
            cancel_first_barrier(&mut plan, hedge_mode);
            postponed
        };
        let client = self.client.clone();
        let fetch = || client.fetch_tickers();
        let wall = self.wall.clone();
        let outcome = self
            .market_filter
            .filter_fresh_creations(
                &fetch,
                &mut self.snapshots,
                &cycle.quotes,
                std::mem::take(&mut plan.creates),
                &*wall,
            )
            .await;
        plan.creates = outcome.kept;
        plan.skipped_market_snapshot = outcome.skipped_snapshot;
        plan.skipped_market_distance = outcome.skipped_distance;
        reconcile::admit_and_cap_v9(&mut plan, &params, (&mut self.churn, mono), &is_uncovered);
        release_postponed(&mut plan, postponed);
        if protective.is_none() {
            cap_cancels(&mut plan, params.max_cancels_per_batch);
            one_write(&mut plan);
        }
        Ok(plan)
    }

    /// Records what the executor sent for `cycle`'s plan.
    pub fn record_wave(&mut self, cycle: &Cycle, report: &WaveReport) {
        self.record_sent_creates(report.creates_sent);
        self.entry_confirmations
            .record(report, &self.fills, &cycle.positions);
    }

    /// Records `n` creates the connector sent as churn attempts
    /// (`_record_order_churn_allowance_attempts`). A dry run sends none.
    pub fn record_sent_creates(&mut self, n: usize) {
        let now = (self.mono)();
        self.churn.record_attempts(n, now);
    }

    /// `times`: (the clock read just before the account reads, the wave's
    /// capture clock). The capture clock is read after the quotes (passivbot
    /// takes `get_exchange_time()` in `capture`), so a quote is never newer
    /// than the wave that judges it.
    #[allow(clippy::too_many_arguments)]
    fn hsl_wave(
        &mut self,
        times: (u64, u64),
        balance: f64,
        positions: &[Position],
        open_orders: &[OpenOrder],
        ledger: &[(Fill, f64, f64)],
        tickers: &BTreeMap<String, Ticker>,
        quoted_ms: u64,
    ) -> Result<Wave> {
        if !hsl::enabled(&self.cfg)? {
            return Ok(Wave::default());
        }
        let (account_ms, now) = times;
        let c_mults: BTreeMap<String, f64> = self
            .markets
            .iter()
            .map(|(s, m)| (s.clone(), m.contract_size))
            .collect();
        let qty_steps: BTreeMap<String, f64> = self
            .markets
            .iter()
            .map(|(s, m)| (s.clone(), m.qty_step))
            .collect();
        let pos: BTreeMap<(String, &'static str), (f64, f64)> = positions
            .iter()
            .map(|p| {
                (
                    (p.symbol.clone(), pside_name(p.pside)),
                    (p.signed_size(), p.entry_price),
                )
            })
            .collect();
        let order_pairs: BTreeSet<(String, &'static str)> = open_orders
            .iter()
            .map(|o| (o.symbol.clone(), pside_name(o.pside)))
            .collect();
        let events: Vec<LedgerFill> = ledger
            .iter()
            .map(|(f, pnl, fee)| LedgerFill {
                symbol: f.symbol.clone(),
                position_side: pside_name(f.pside).to_string(),
                id: f.id.clone(),
                timestamp_ms: f.timestamp_ms as i64,
                side: side_name(f.side).to_string(),
                qty: if f.side == Side::Buy {
                    f.qty.abs()
                } else {
                    -f.qty.abs()
                },
                c_mult: c_mults.get(&f.symbol).copied().unwrap_or(1.0),
                price: f.price,
                pnl: *pnl,
                fee_paid: *fee,
                current_contract: true,
                pnl_state: hsl::PnlState::Authoritative,
                fee_exact: true,
                aggregate: false,
            })
            .collect();
        let quotes: BTreeMap<String, Quote> = tickers
            .iter()
            .map(|(s, t)| {
                (
                    s.clone(),
                    Quote {
                        last: t.last,
                        fetched_ms: quoted_ms as i64,
                        valid: t.bid > 0.0 && t.ask > 0.0 && t.bid <= t.ask,
                    },
                )
            })
            .collect();
        let sources: BTreeMap<String, hsl::CandleSources> = self
            .hsl_m1
            .iter()
            .map(|(s, rows)| {
                let source = match self.hsl_failed.get(s) {
                    None => hsl::CandleSources::minutes(rows),
                    Some(&current) => hsl::CandleSources::minutes_failed(rows, current),
                };
                (s.clone(), source)
            })
            .collect();
        let input = CaptureInput {
            now_ms: now as i64,
            max_current_age_ms: 10_000,
            balance,
            balance_observed_ms: account_ms as i64,
            balance_invalidated: false,
            positions: &pos,
            positions_observed_ms: account_ms as i64,
            positions_revision: self.cycles,
            positions_invalidated: false,
            open_order_pairs: &order_pairs,
            eligible: &self.universe.approved_minus_ignored,
            fills: &events,
            fill_interval: Some((self.fills_floor_ms as i64, account_ms as i64)),
            quotes: &quotes,
            sources: &sources,
            c_mults: &c_mults,
            qty_steps: &qty_steps,
            target: None,
        };
        let (requests, unavailable) = self.hsl.capture(&self.cfg, &input)?;
        let (decisions, more) = self.hsl.evaluate(&requests)?;
        Ok(Wave {
            decisions,
            unavailable: unavailable.into_iter().chain(more).collect(),
        })
    }

    /// Log each side's forager selection when `forager_log_reason` says so.
    fn log_forager_selections(
        &mut self,
        selections: &[ForagerSelectionDiagnostic],
        symbols: &[String],
        now: u64,
    ) {
        for sel in selections {
            let Ok(side) = pside_of(&sel.pside) else {
                continue;
            };
            let (k, pside) = match side {
                PositionSide::Long => (0, "long"),
                PositionSide::Short => (1, "short"),
            };
            let mut selected: Vec<String> = sel
                .selected_symbol_indices
                .iter()
                .map(|&i| coin_of(symbols, i))
                .collect();
            selected.sort();
            let quiet = sel.incumbent_symbol_indices.is_empty() && sel.hysteresis_events.is_empty();
            let key = SelectionKey {
                slots: if selected.is_empty() {
                    0
                } else {
                    sel.slots_to_fill
                },
                selected,
                replaced: sel
                    .hysteresis_events
                    .iter()
                    .filter(|e| !e.kept_incumbent)
                    .map(|e| {
                        (
                            coin_of(symbols, e.incumbent_symbol_idx),
                            coin_of(symbols, e.challenger_symbol_idx),
                        )
                    })
                    .collect(),
            };
            let ranked = !sel.top_scores.is_empty();
            let Some(reason) =
                forager_log_reason(self.forager_log[k].as_ref(), &key, ranked, quiet, now)
            else {
                continue;
            };
            tracing::info!("{}", forager_line(sel, symbols, pside, reason));
            self.forager_log[k] = Some((key, now));
        }
    }

    /// `schedule_sources`: the symbols held or filled since the HSL history
    /// start, each with its 1m rows from the minute before that start (the
    /// left edge's close) through the last finalized minute. Minutes the 1m
    /// candle buffer already holds (REST or the kline stream, D46) extend a
    /// source first, as passivbot's HSL reads go through its candle cache;
    /// only the rest is read from REST, with a deadline per symbol
    /// (`_read_sources`). A read that fails is logged and
    /// the symbol's source is the rows held so far, including the pages that
    /// arrived before the failure, as passivbot falls back to its candle
    /// cache (`hsl_candles.acquire`); a cold window (~130 requests) fills
    /// across cycles. The failed read's tail is taken from the 1m candle
    /// buffer when it reaches back to the held rows, as passivbot's cache
    /// holds the candle phase's rows. Held rows that still end more than
    /// `HSL_STALE_TAIL_MS` before the last finalized minute make the
    /// symbol's pairs unavailable: a cold window filled oldest-first would
    /// otherwise be forward-filled from a close days old. A source without
    /// rows starts from the host's shared closes once their newest hour
    /// matches the exchange's. With shared closes such a source is read from
    /// REST: the candle buffer can hold a bar taken before it settled. It only
    /// stands in when that read fails.
    async fn refresh_hsl_sources(&mut self, now: u64, positions: &[Position]) -> Result<()> {
        let start = hsl::history_start_ms(&self.cfg, now as i64)?.max(0) as u64;
        let floor = start.saturating_sub(ONE_MIN_MS) / ONE_MIN_MS * ONE_MIN_MS;
        let end = now / ONE_MIN_MS * ONE_MIN_MS - ONE_MIN_MS;
        let mut symbols: BTreeSet<String> = positions.iter().map(|p| p.symbol.clone()).collect();
        symbols.extend(
            self.fills
                .iter()
                .filter(|f| f.timestamp_ms >= start)
                .map(|f| f.symbol.clone()),
        );
        self.hsl_m1.retain(|s, _| symbols.contains(s));
        self.shared_tails.retain(|s, _| symbols.contains(s));
        self.hsl_failed.clear();
        let keep = ((end.saturating_sub(floor)) / ONE_MIN_MS + 1) as usize;
        for symbol in symbols {
            let mut shared = Vec::new();
            let mut cold = false;
            let since = match self.hsl_m1.get(&symbol).and_then(|r| r.last()) {
                Some(c) if c.ts >= end => continue,
                Some(c) => c.ts + ONE_MIN_MS,
                None => {
                    cold = self.shared_closes.is_on();
                    shared = self.shared_closes.read(&symbol, floor, end);
                    shared.last().map_or(floor, |c| {
                        (c.ts + ONE_MIN_MS)
                            .saturating_sub(SHARED_OVERLAP_MS)
                            .max(floor)
                    })
                }
            };
            let held = self.candles.get(&symbol).filter(|_| !cold);
            let mut fresh = minutes_from(held.map_or(&[][..], |b| &b.m1[..]), since, end);
            let missing = fresh.last().map_or(since, |c| c.ts + ONE_MIN_MS);
            let mut fetched = Ok(());
            let mut read = Vec::new();
            if missing <= end {
                let deadline = Instant::now() + ohlcv_retry::HSL_SOURCE_BUDGET;
                let mut rows = Vec::new();
                fetched = self
                    .fetch_range_into(&mut rows, &symbol, "1m", missing, end, ONE_MIN_MS, deadline)
                    .await;
                read = finalized(rows, end)
                    .iter()
                    .map(hsl::MinuteClose::from)
                    .collect();
                fresh.extend(&read);
            }
            if fetched.is_err() && !shared.is_empty() && confirms(&fresh, &shared, since).is_none()
            {
                // The candle buffer can confirm the file, not refuse it.
                let m1 = self.candles.get(&symbol).map_or(&[][..], |b| &b.m1[..]);
                let buffered = minutes_from(m1, since, end);
                if confirms(&buffered, &shared, since) == Some(true) {
                    fresh = buffered;
                }
            }
            let buf = self.hsl_m1.entry(symbol.clone()).or_default();
            if !shared.is_empty() {
                // A complete read without a minute the file has contradicts it.
                match confirms(&fresh, &shared, since).or(fetched.is_ok().then_some(false)) {
                    Some(true) => {
                        let last = shared.last().map_or(since, |c| c.ts);
                        self.shared_tails.insert(symbol.clone(), (last, 0));
                        tracing::info!(%symbol, rows = shared.len(), "[closes] history read from the shared file");
                        merge_rows(buf, shared, |c| c.ts, keep);
                    }
                    Some(false) => {
                        tracing::warn!(%symbol, first = %first_difference(&fresh, &shared, since), "[closes] shared file differs from the exchange; downloading");
                        self.shared_closes.discard(&symbol);
                        self.hsl_failed.insert(symbol, false);
                        continue;
                    }
                    // The overlap was not read; the next cycle tries again.
                    None => {
                        tracing::warn!(%symbol, error = ?fetched.err(), "[hsl] 1m source read failed");
                        self.hsl_failed.insert(symbol, false);
                        continue;
                    }
                }
            }
            self.write_shared(&symbol, read, end, cold);
            let buf = self.hsl_m1.entry(symbol.clone()).or_default();
            merge_rows(buf, fresh, |c| c.ts, keep);
            buf.retain(|c| c.ts >= floor);
            if let Err(e) = fetched {
                let tail = buf.last().map_or(floor, |c| c.ts + ONE_MIN_MS);
                let m1 = self.candles.get(&symbol).map_or(&[][..], |b| &b.m1[..]);
                if m1.first().is_some_and(|c| c.ts <= tail) {
                    let fresh = m1
                        .iter()
                        .filter(|c| (tail..=end).contains(&c.ts))
                        .map(hsl::MinuteClose::from)
                        .collect();
                    merge_rows(buf, fresh, |c| c.ts, keep);
                }
                let current = buf.last().is_some_and(|c| c.ts + HSL_STALE_TAIL_MS >= end);
                tracing::warn!(%symbol, error = %e, rows = buf.len(), current, "[hsl] 1m source read failed; using held rows");
                self.hsl_failed.insert(symbol, current);
            }
        }
        Ok(())
    }

    /// Store the settled rows of a REST read that begins the file (`begins`) or
    /// goes on at its newest minute.
    fn write_shared(
        &mut self,
        symbol: &str,
        mut read: Vec<hsl::MinuteClose>,
        end: u64,
        begins: bool,
    ) {
        read.retain(|c| c.ts < end);
        let tail = self.shared_tails.get(symbol).map(|t| t.0);
        let (Some(first), Some(last)) = (read.first(), read.last()) else {
            return;
        };
        if begins || tail.is_some_and(|t| first.ts == t + ONE_MIN_MS) {
            self.shared_closes.write(symbol, &read);
            let last = last.ts.max(tail.unwrap_or(0));
            self.shared_tails.insert(symbol.to_string(), (last, 0));
        }
    }

    /// Bring one shared file that is `SHARED_TOP_UP_MS` behind up to date, and
    /// log the closes held in memory that the exchange has since corrected.
    /// For the pause between cycles, so that it does not age the account data of
    /// a decision.
    pub async fn top_up_shared_closes(&mut self) {
        if !self.shared_closes.is_on() {
            return;
        }
        let now = (self.wall)();
        let end = now / ONE_MIN_MS * ONE_MIN_MS - ONE_MIN_MS;
        let Some((symbol, since)) = self
            .shared_tails
            .iter()
            .find(|(s, (tail, not_before))| {
                tail + SHARED_TOP_UP_MS <= end
                    && *not_before <= now
                    && !self.hsl_failed.contains_key(*s)
            })
            .map(|(s, (tail, _))| (s.clone(), tail + ONE_MIN_MS))
        else {
            return;
        };
        let mut rows = Vec::new();
        let deadline = Instant::now() + SHARED_TOP_UP_BUDGET;
        // The gate's deadline does not end a request already sent.
        let fetched = tokio::time::timeout_at(
            deadline,
            self.fetch_range_into(&mut rows, &symbol, "1m", since, end, ONE_MIN_MS, deadline),
        )
        .await
        .map_err(anyhow::Error::from)
        .flatten();
        let read: Vec<_> = finalized(rows, end - ONE_MIN_MS)
            .iter()
            .map(hsl::MinuteClose::from)
            .collect();
        let held = self.hsl_m1.get(&symbol).map_or(&[][..], |b| &b[..]);
        for (minute, was, is) in corrected(held, &read) {
            tracing::warn!(%symbol, minute, was, is, "[closes] a held close differs from the exchange's");
        }
        self.write_shared(&symbol, read, end, false);
        if let Some(tail) = self.shared_tails.get_mut(&symbol) {
            if tail.0 + SHARED_TOP_UP_MS <= end {
                tail.1 = now + SHARED_TOP_UP_RETRY_MS;
                tracing::warn!(%symbol, error = ?fetched.err(), "[closes] shared file not brought up to date");
            }
        }
    }
}

/// `held` closes that `read` has with another value: minute, held, read.
fn corrected(held: &[hsl::MinuteClose], read: &[hsl::MinuteClose]) -> Vec<(u64, f32, f32)> {
    read.iter()
        .filter_map(|c| {
            let i = held.binary_search_by_key(&c.ts, |h| h.ts).ok()?;
            (held[i].close != c.close).then_some((c.ts, held[i].close, c.close))
        })
        .collect()
}

/// The first minute from `since` on at which `shared` and `fresh` part.
fn first_difference(fresh: &[hsl::MinuteClose], shared: &[hsl::MinuteClose], since: u64) -> String {
    let tail = &shared[shared.partition_point(|c| c.ts < since)..];
    tail.iter()
        .find_map(|c| {
            let ours = fresh.iter().find(|f| f.ts == c.ts).map(|f| f.close);
            (ours != Some(c.close))
                .then(|| format!("minute {} file {} exchange {ours:?}", c.ts, c.close))
        })
        .unwrap_or_else(|| "a minute the file lacks".into())
}

/// Whether `fresh` has the closes that `shared` ends with, from `since` on;
/// `None` when it does not hold all of those minutes.
fn confirms(fresh: &[hsl::MinuteClose], shared: &[hsl::MinuteClose], since: u64) -> Option<bool> {
    let tail = &shared[shared.partition_point(|c| c.ts < since)..];
    let same_minutes =
        fresh.len() >= tail.len() && fresh.iter().zip(tail).all(|(a, b)| a.ts == b.ts);
    same_minutes.then(|| fresh.iter().zip(tail).all(|(a, b)| a.close == b.close))
}

/// The 1m candle rows that continue an HSL source one minute at a time from
/// `since` through `end`, as `hsl::MinuteClose`; the first gap ends them.
fn minutes_from(m1: &[Candle], since: u64, end: u64) -> Vec<hsl::MinuteClose> {
    let first = m1.partition_point(|c| c.ts < since);
    m1[first..]
        .iter()
        .take_while(|c| c.ts <= end)
        .zip((since..).step_by(ONE_MIN_MS as usize))
        .take_while(|(c, ts)| c.ts == *ts)
        .map(|(c, _)| hsl::MinuteClose::from(c))
        .collect()
}

/// What a `[forager] selection` line reports that makes a new line go out
/// when it changes: the selected coins, the open slots (0 when nothing is
/// selected, as passivbot's `info_key`) and the hysteresis replacements.
#[derive(Clone, Debug, Default, PartialEq)]
struct SelectionKey {
    selected: Vec<String>,
    slots: usize,
    replaced: Vec<(String, String)>,
}

/// The coin of a `BASE/QUOTE:SETTLE` symbol, or the `idx:<n>` of an index
/// outside `symbols`.
fn coin_of(symbols: &[String], idx: usize) -> String {
    symbols.get(idx).map_or_else(
        || format!("idx:{idx}"),
        |s| s.split('/').next().unwrap_or(s).to_string(),
    )
}

/// The engine's forager ranking as one line, as passivbot's score-detail
/// line: each top candidate's rank, score and components (volume, EMA
/// readiness, log range, RMS directionality), and the hysteresis events.
fn forager_line(
    sel: &ForagerSelectionDiagnostic,
    symbols: &[String],
    pside: &str,
    reason: &str,
) -> String {
    let coins = |idx: &[usize]| {
        if idx.is_empty() {
            "-".to_string()
        } else {
            idx.iter()
                .map(|&i| coin_of(symbols, i))
                .collect::<Vec<_>>()
                .join(",")
        }
    };
    let top: Vec<String> = sel
        .top_scores
        .iter()
        .map(|t| {
            let marks = match (t.selected, t.incumbent) {
                (true, true) => "(sel,inc)",
                (true, false) => "(sel)",
                (false, true) => "(inc)",
                (false, false) => "",
            };
            format!(
                "{}:{}={:.6}{marks}[vol={:.3},ema={:.3},vlt={:.3},rms={:.3}]",
                t.rank,
                coin_of(symbols, t.symbol_idx),
                t.score,
                t.volume_component,
                t.ema_readiness_component,
                t.log_range_component,
                t.rms_directionality_component,
            )
        })
        .collect();
    let events: Vec<String> = sel
        .hysteresis_events
        .iter()
        .map(|e| {
            format!(
                "{}:{}<->{} gap={:.6}",
                if e.kept_incumbent { "kept" } else { "replaced" },
                coin_of(symbols, e.incumbent_symbol_idx),
                coin_of(symbols, e.challenger_symbol_idx),
                e.score_gap,
            )
        })
        .collect();
    let excluded: Vec<String> = sel
        .excluded_candidates
        .iter()
        .map(|x| {
            let reason = serde_json::to_value(x.reason)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default();
            format!("{}:{reason}", coin_of(symbols, x.symbol_idx))
        })
        .collect();
    let or_dash = |v: Vec<String>| {
        if v.is_empty() {
            "-".to_string()
        } else {
            v.join(",")
        }
    };
    format!(
        "[forager] {pside} selection | slots={} selected={} incumbents={} eligible={}/{} hyst={:.6} reason={reason} top={} events={} excluded={}",
        sel.slots_to_fill,
        coins(&sel.selected_symbol_indices),
        coins(&sel.incumbent_symbol_indices),
        sel.eligible_count,
        sel.candidate_count,
        sel.score_hysteresis_margin,
        or_dash(top),
        or_dash(events),
        or_dash(excluded),
    )
}

/// Why a selection is logged this cycle, if it is: a new replacement, a
/// changed selection, or `FORAGER_LOG_EVERY_MS` since the last line while
/// there is a ranking to show. A `quiet` change (no incumbents, no
/// hysteresis events, something selected) has no margin holding it, so
/// near-tied candidates can swap every cycle: it is logged at most once a
/// minute, where passivbot logs it at DEBUG only.
fn forager_log_reason(
    last: Option<&(SelectionKey, u64)>,
    key: &SelectionKey,
    ranked: bool,
    quiet: bool,
    now: u64,
) -> Option<&'static str> {
    let Some((prev, at)) = last else {
        return Some("first");
    };
    let since = now.saturating_sub(*at);
    let changed = key.selected != prev.selected || key.slots != prev.slots;
    if !key.replaced.is_empty() && key.replaced != prev.replaced {
        Some("hysteresis_replacement")
    } else if changed && (!quiet || key.selected.is_empty() || since >= ONE_MIN_MS) {
        Some("selection_changed")
    } else if ranked && since >= FORAGER_LOG_EVERY_MS {
        Some("periodic")
    } else {
        None
    }
}

/// Where the next candle refresh starts: at the trailing run of failed
/// refreshes in this cycle's order from `start`, or at `start` when the last
/// one succeeded. A symbol that fails on its own earlier in the order does
/// not pin the rotation.
fn next_candle_cursor(start: usize, refreshed: &[bool]) -> usize {
    let ok = refreshed.iter().rposition(|&ok| ok).map_or(0, |i| i + 1);
    if ok == refreshed.len() {
        start
    } else {
        start + ok
    }
}

/// Append the `bars` (ascending) that continue `rows` one `period` at a
/// time through `end`, keeping the newest `keep`; bars at or before the last
/// row are skipped, and the first gap ends the append.
/// An empty buffer takes nothing. Returns how many were appended.
fn extend_contiguous(
    rows: &mut Vec<Candle>,
    bars: &[[f64; 6]],
    period: u64,
    end: u64,
    keep: usize,
) -> usize {
    let Some(mut last) = rows.last().map(|c| c.ts) else {
        return 0;
    };
    let mut next = Vec::new();
    for bar in bars {
        let ts = bar[0] as u64;
        if ts <= last {
            continue;
        }
        if ts != last + period || ts > end {
            break;
        }
        next.push(*bar);
        last = ts;
    }
    let n = next.len();
    merge(rows, next, end, keep);
    n
}

/// The rows at or before `end`, at full precision.
fn closed(rows: &[[f64; 6]], end: u64) -> Vec<[f64; 6]> {
    rows.iter()
        .filter(|c| c[0] as u64 <= end)
        .copied()
        .collect()
}

/// Keep finalized rows up to `end`, newest `keep`, one per timestamp.
fn merge(buf: &mut Vec<Candle>, rows: Vec<[f64; 6]>, end: u64, keep: usize) {
    merge_rows(buf, finalized(rows, end), |c| c.ts, keep);
}

/// The fetched rows at or before `end`, the newest finalized minute; a row
/// after it is still forming.
fn finalized(rows: Vec<[f64; 6]>, end: u64) -> Vec<Candle> {
    rows.into_iter()
        .map(Candle::new)
        .filter(|c| c.ts <= end)
        .collect()
}

/// Merge `fresh` into the sorted `buf`, keeping the newest `keep` rows. A
/// fresh row replaces a kept one at the same timestamp, and the later of two
/// fresh duplicates wins. Rows that all follow `buf` (the per-minute HSL
/// refresh) are appended in place: rebuilding a 90-day window every minute
/// churns ~10 MB per symbol.
fn merge_rows<T: Copy>(buf: &mut Vec<T>, mut fresh: Vec<T>, ts: fn(&T) -> u64, keep: usize) {
    fresh.sort_by_key(ts);
    fresh.reverse();
    fresh.dedup_by_key(|c| ts(c));
    fresh.reverse();
    let after = match (buf.last(), fresh.first()) {
        (Some(last), Some(first)) => ts(first) > ts(last),
        _ => true,
    };
    if after {
        buf.extend(fresh);
    } else {
        let mut by_ts: BTreeMap<u64, T> = buf.iter().map(|c| (ts(c), *c)).collect();
        by_ts.extend(fresh.into_iter().map(|c| (ts(&c), c)));
        *buf = by_ts.into_values().collect();
    }
    if buf.len() > keep {
        buf.drain(..buf.len() - keep);
    }
}

/// Fetch 1m pages from `start` until they reach `until`, appending to `rows`,
/// which holds the pages of an earlier attempt and keeps the new ones on an
/// error. `rows` that do not lead on from `start` are fetched again. Ending
/// short of `until` is an error too.
async fn walk_backfill<F, Fut>(
    rows: &mut Vec<Candle>,
    start: u64,
    until: u64,
    max_pages: u64,
    mut fetch: F,
) -> std::result::Result<(), ExchangeError>
where
    F: FnMut(u64) -> Fut,
    Fut: std::future::Future<Output = std::result::Result<Vec<[f64; 6]>, ExchangeError>>,
{
    let next = rows.last().map_or(0, |c| c.ts + ONE_MIN_MS);
    let mut since = if rows.first().is_some_and(|c| c.ts <= start) && next >= start {
        next
    } else {
        rows.clear();
        start
    };
    for _ in 0..max_pages {
        if since >= until {
            break;
        }
        let page = fetch(since).await?;
        let Some(last) = page.last().map(|c| c[0] as u64) else {
            break;
        };
        rows.extend(page.into_iter().map(Candle::new));
        if last < since {
            break;
        }
        since = last + ONE_MIN_MS;
    }
    if since < until {
        return Err(ExchangeError::Other(format!(
            "no 1m rows from {since} on, wanted up to {until}"
        )));
    }
    Ok(())
}

/// Put the fetched rows in `[first, until)` ahead of `buf`, whose first row
/// is at `until`.
fn prepend(buf: &mut Vec<Candle>, rows: Vec<Candle>, first: u64, until: u64) {
    let mut out: Vec<Candle> = rows
        .into_iter()
        .filter(|c| c.ts >= first && c.ts < until)
        .map(|c| (c.ts, c))
        .collect::<BTreeMap<u64, Candle>>()
        .into_values()
        .collect();
    out.append(buf);
    *buf = out;
}

fn pside_of<T: serde::Serialize>(p: &T) -> Result<PositionSide> {
    match serde_json::to_value(p)?.as_str() {
        Some("long") => Ok(PositionSide::Long),
        Some("short") => Ok(PositionSide::Short),
        other => bail!("unknown position side {other:?}"),
    }
}

fn close_side(pside: PositionSide) -> Side {
    if pside == PositionSide::Long {
        Side::Sell
    } else {
        Side::Buy
    }
}

/// `_cancel_first_scope`.
fn scope(o: &OrderRec, hedge_mode: bool) -> (String, Option<PositionSide>) {
    (o.symbol.clone(), hedge_mode.then_some(o.pside))
}

fn same_order(a: &OrderRec, b: &OrderRec) -> bool {
    a.symbol == b.symbol
        && a.side == b.side
        && a.pside == b.pside
        && a.qty == b.qty
        && a.price == b.price
        && a.reduce_only == b.reduce_only
        && a.pb_order_type == b.pb_order_type
}

/// `_uncovered_close_candidates` over the planned creates: ordinary limit
/// reduce-only closes of a held side whose scope has no resting close-side
/// order (`_confirmed_uncovered_close_groups`; the runner reads every
/// account surface fresh each cycle, so the snapshot is always confirmed).
pub fn uncovered_closes(
    creates: &[OrderRec],
    open: &[OrderRec],
    positions: &[Position],
    hedge_mode: bool,
) -> Vec<OrderRec> {
    let ordinary = |o: &OrderRec| {
        o.reduce_only && o.side == close_side(o.pside) && o.limit && !o.risk_critical
    };
    if !creates.iter().any(ordinary) {
        return Vec::new();
    }
    let covered: HashSet<(String, Option<PositionSide>)> = open
        .iter()
        .filter(|o| o.side == close_side(o.pside))
        .map(|o| scope(o, hedge_mode))
        .collect();
    creates
        .iter()
        .filter(|o| {
            ordinary(o)
                && !covered.contains(&scope(o, hedge_mode))
                && positions
                    .iter()
                    .any(|p| p.symbol == o.symbol && p.pside == o.pside && p.size != 0.0)
        })
        .cloned()
        .collect()
}

/// `_close_first_creations`: with both cancels and creates planned and none
/// of them risk-critical or a panic, uncovered closes outside every cancel
/// scope go out alone this cycle; the cancels are returned, postponed until
/// it is known whether any of those closes is sent ([`release_postponed`]).
fn close_first(
    plan: &mut Plan,
    uncovered: &dyn Fn(&OrderRec) -> bool,
    hedge_mode: bool,
) -> Vec<OrderRec> {
    if plan.cancels.is_empty() || plan.creates.is_empty() {
        return Vec::new();
    }
    let critical = |o: &OrderRec| o.risk_critical || o.pb_order_type.contains("panic");
    if plan.cancels.iter().chain(&plan.creates).any(critical) {
        return Vec::new();
    }
    let scopes: HashSet<(String, Option<PositionSide>)> =
        plan.cancels.iter().map(|o| scope(o, hedge_mode)).collect();
    let first: Vec<bool> = plan
        .creates
        .iter()
        .map(|o| uncovered(o) && !scopes.contains(&scope(o, hedge_mode)))
        .collect();
    if !first.contains(&true) {
        return Vec::new();
    }
    let creates = std::mem::take(&mut plan.creates);
    for (o, go) in creates.into_iter().zip(first) {
        if go {
            plan.creates.push(o);
        } else {
            plan.deferred_orders.push((o, "close_first"));
        }
    }
    std::mem::take(&mut plan.cancels)
}

/// With no close-first create left after the market filter, churn admission
/// and the capacity, the postponed cancels go out this cycle instead
/// (`release_cancels`); otherwise they wait for the next.
fn release_postponed(plan: &mut Plan, postponed: Vec<OrderRec>) {
    if postponed.is_empty() {
        return;
    }
    if plan.creates.is_empty() {
        plan.cancels = postponed;
    } else {
        plan.deferred_orders
            .extend(postponed.iter().cloned().map(|o| (o, "close_first")));
        plan.postponed_cancels = postponed;
    }
}

/// The linear-perpetual subset of the ccxt bybit return codes that map to
/// `InsufficientFunds` (`ccxt/bybit.py` `exceptions.exact`); a code left out
/// reads as ambiguous, which only delays a postponed cancel by a cycle.
const INSUFFICIENT_FUNDS_CODES: &[&str] = &[
    "110004", "110006", "110007", "110012", "110014", "110044", "110045", "110051", "110052",
    "110053", "130021", "131001", "131085", "131212", "140004", "140006", "140007", "140012",
    "140014",
];

/// `definitive_create_rejection` for a Bybit create error: the order was
/// refused and can be known not to exist. Transport failures and
/// duplicate-id answers are ambiguous.
pub fn definitive_create_rejection(err: &ExchangeError) -> bool {
    let ExchangeError::Rejected { code, msg } = err else {
        return false;
    };
    let message = format!("rejected by exchange: {code} {msg}").to_lowercase();
    let ambiguous_codes = ["51016", "51011", "-4116", "110072", "170141"];
    if ambiguous_codes.contains(&code.as_str())
        || ambiguous_codes.iter().any(|c| message.contains(c))
        || ["duplicate", "already exists", "client order id"]
            .iter()
            .any(|p| message.contains(p))
    {
        return false;
    }
    INSUFFICIENT_FUNDS_CODES.contains(&code.as_str())
        || ["51025", "126011", "-2025"].contains(&code.as_str())
        || [
            "too many open orders",
            "open order limit",
            "open order cap",
            "order count exceeds the limit",
            "too many orders",
        ]
        .iter()
        .any(|p| message.contains(p))
}

/// The second half of `release_cancels`: when the cycle's close-first
/// creates were all held back before the exchange or all rejected outright
/// (`_AllCreatesDeferredOrRejected`), the postponed cancels go out in the
/// same cycle, one write as ever. `None` when there is nothing to release.
pub fn release_after_execute(plan: &Plan, report: &WaveReport, max_cancels: usize) -> Option<Plan> {
    if plan.postponed_cancels.is_empty() || report.creates_ok > 0 {
        return None;
    }
    let all_definitive = report.write_failures.len() == report.creates_sent
        && report
            .write_failures
            .iter()
            .all(|(_, e)| definitive_create_rejection(e));
    if !all_definitive {
        return None;
    }
    let mut release = Plan {
        cancels: plan.postponed_cancels.clone(),
        ..Plan::default()
    };
    cap_cancels(&mut release, max_cancels);
    one_write(&mut release);
    (!release.cancels.is_empty()).then_some(release)
}

/// The order executor for a line-9 config: `live.account.leverage` with its
/// `coin_overrides`, and post-only limits when `live.execution.time_in_force`
/// is `post_only`.
pub fn executor(cfg: &ConfigV9, client: Arc<dyn ExchangeClient>) -> Executor {
    let leverage = cfg
        .live_value("leverage")
        .ok()
        .and_then(Value::as_f64)
        .unwrap_or(10.0);
    let mut by_symbol = HashMap::new();
    if let Some(overrides) = cfg
        .config()
        .get("coin_overrides")
        .and_then(Value::as_object)
    {
        for (coin, o) in overrides {
            if let Some(l) = o.pointer("/live/account/leverage").and_then(Value::as_f64) {
                by_symbol.insert(format!("{coin}/USDT:USDT"), l);
            }
        }
    }
    let post_only =
        cfg.live_value("time_in_force").ok().and_then(Value::as_str) == Some("post_only");
    Executor::new(
        client,
        post_only,
        ExchangeConfigurator::new(leverage, by_symbol),
    )
}

fn is_panic_close(o: &OrderRec) -> bool {
    o.reduce_only && o.pb_order_type.starts_with("close_panic_")
}

/// The (symbol, side) pairs of the HSL RED supervisor's protective wave
/// (`HslRuntime.protect`): those the HSL wave puts in panic or halted. The
/// wave runs when a panic close or a cancel is planned on one of them.
fn protective_targets(
    plan: &Plan,
    hsl_panic: &BTreeSet<(String, PositionSide)>,
) -> Option<HashSet<(String, PositionSide)>> {
    let targets: HashSet<(String, PositionSide)> = hsl_panic.iter().cloned().collect();
    let on_target = |o: &OrderRec| targets.contains(&(o.symbol.clone(), o.pside));
    let applies = plan
        .creates
        .iter()
        .any(|o| is_panic_close(o) && on_target(o))
        || plan.cancels.iter().any(on_target);
    applies.then_some(targets)
}

/// The cancel-first barrier of a protective wave: a market panic close does
/// not wait for its scope's cancels (`_is_dedicated_protective_market_panic`).
fn protective_barrier(plan: &mut Plan, hedge_mode: bool) {
    let (bypass, rest): (Vec<OrderRec>, Vec<OrderRec>) = std::mem::take(&mut plan.creates)
        .into_iter()
        .partition(|o| is_panic_close(o) && !o.limit);
    plan.creates = rest;
    cancel_first_barrier(plan, hedge_mode);
    plan.creates.splice(0..0, bypass);
}

/// The protective wave: the panic closes and the cancels of the target
/// pairs go out as one batch, outside the one-write rule; every other order
/// waits for the next cycle. It runs before the barrier, so only the target
/// pairs' cancels can hold a panic close.
fn protective_wave(plan: &mut Plan, targets: &HashSet<(String, PositionSide)>) {
    for o in std::mem::take(&mut plan.cancels) {
        if targets.contains(&(o.symbol.clone(), o.pside)) {
            plan.cancels.push(o);
        } else {
            plan.deferred_orders.push((o, "hsl_protective"));
        }
    }
    for o in std::mem::take(&mut plan.creates) {
        if is_panic_close(&o) && targets.contains(&(o.symbol.clone(), o.pside)) {
            plan.creates.push(o);
        } else {
            plan.deferred_orders.push((o, "hsl_protective"));
        }
    }
}

/// The cancels of a protective wave: entries go before reduce-only orders
/// (`execute_cancellations_parent` with a protective batch), so over the
/// capacity no entry is left resting on a RED pair. A create in the
/// cancel-first scope of a held cancel waits with it, market panic closes
/// included (`waits_for_protective_cancel`; in coin mode an entry's HSL
/// decision scope is the same pair). It runs before the market filter and
/// the create capacity, so a held create takes no capacity slot.
fn cap_protective_cancels(plan: &mut Plan, max_cancels: usize, hedge_mode: bool) {
    let (mut entries, closes): (Vec<OrderRec>, Vec<OrderRec>) = std::mem::take(&mut plan.cancels)
        .into_iter()
        .partition(|o| !o.reduce_only);
    entries.extend(closes);
    let held = entries.split_off(max_cancels.min(entries.len()));
    plan.cancels = entries;
    if held.is_empty() {
        return;
    }
    let held_scopes: HashSet<(String, Option<PositionSide>)> =
        held.iter().map(|o| scope(o, hedge_mode)).collect();
    for o in std::mem::take(&mut plan.creates) {
        if held_scopes.contains(&scope(&o, hedge_mode)) {
            plan.deferred_by_barrier += 1;
            plan.deferred_orders.push((o, "barrier"));
        } else {
            plan.creates.push(o);
        }
    }
    plan.deferred_capacity += held.len();
    plan.deferred_orders
        .extend(held.into_iter().map(|o| (o, "cancel_capacity")));
}

/// passivbot v9 admits one connector write per account cohort: every write
/// requests a confirming account read, and until it lands the account is
/// unavailable to the next write of the wave (`hsl_live.connector_write`,
/// `_current_account_unavailable`). The cycle submits the first cancel, or
/// with none the first create, and the rest wait for the next cycle.
fn one_write(plan: &mut Plan) {
    if !plan.cancels.is_empty() {
        for o in plan.cancels.split_off(1) {
            plan.deferred_orders.push((o, "write_confirm"));
        }
        for o in std::mem::take(&mut plan.creates) {
            plan.deferred_orders.push((o, "write_confirm"));
        }
    } else if plan.creates.len() > 1 {
        for o in plan.creates.split_off(1) {
            plan.deferred_orders.push((o, "write_confirm"));
        }
    }
}

/// `compute_ideal_orders_json`: the input's JSON text, validated, through the
/// engine (D8 text round trip).
pub fn run_engine(input: &Value) -> Result<OrchestratorOutput> {
    let text = crate::pyjson::dumps(input)?;
    let parsed: OrchestratorInput =
        serde_json::from_str(&text).context("failed to parse OrchestratorInput JSON")?;
    passivbot_rust::orchestrator_input::validate(&parsed)
        .map_err(|e| anyhow!("orchestrator input refused: {e}"))?;
    passivbot_rust::orchestrator::compute_ideal_orders(&parsed)
        .map_err(|e| anyhow!("orchestrator compute_ideal_orders failed: {e:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsl_minutes_continue_from_the_candle_buffer() {
        let bar = |m: u64| Candle::new([(m * ONE_MIN_MS) as f64, 1.0, 2.0, 0.5, m as f64, 3.0]);
        let m1: Vec<Candle> = [8, 9, 10, 11, 13, 14].into_iter().map(bar).collect();
        let mins = |v: Vec<hsl::MinuteClose>| -> Vec<u64> {
            v.iter().map(|c| c.ts / ONE_MIN_MS).collect()
        };
        // From 9 up to the gap at 12; REST reads the rest.
        assert_eq!(
            mins(minutes_from(&m1, 9 * ONE_MIN_MS, 20 * ONE_MIN_MS)),
            vec![9, 10, 11]
        );
        // Nothing past the last finalized minute.
        assert_eq!(
            mins(minutes_from(&m1, 9 * ONE_MIN_MS, 10 * ONE_MIN_MS)),
            vec![9, 10]
        );
        // The buffer starts after `since`, or the minute is missing: nothing.
        assert!(minutes_from(&m1, 7 * ONE_MIN_MS, 20 * ONE_MIN_MS).is_empty());
        assert!(minutes_from(&m1, 12 * ONE_MIN_MS, 20 * ONE_MIN_MS).is_empty());
        assert_eq!(
            mins(minutes_from(&m1, 13 * ONE_MIN_MS, 20 * ONE_MIN_MS)),
            vec![13, 14]
        );
        assert!(minutes_from(&[], 9 * ONE_MIN_MS, 20 * ONE_MIN_MS).is_empty());
    }

    #[test]
    fn forager_selection_line_and_throttle() {
        let symbols: Vec<String> = ["DOGE/USDT:USDT", "XLM/USDT:USDT", "ADA/USDT:USDT"]
            .map(String::from)
            .to_vec();
        let sel: ForagerSelectionDiagnostic = serde_json::from_value(serde_json::json!({
            "pside": "long", "slots_to_fill": 1, "ranking_required": true,
            "candidate_count": 3, "eligible_count": 2,
            "excluded_candidates": [{"symbol_idx": 2, "feature": "volume", "reason": "missing_volume"}],
            "deferral_reason": null, "score_hysteresis_margin": 0.05,
            "selected_symbol_indices": [0], "incumbent_symbol_indices": [],
            "top_scores": [
                {"symbol_idx": 0, "rank": 1, "score": 0.722, "volume_component": 0.5,
                 "ema_readiness_component": 0.2, "log_range_component": 0.022,
                 "rms_directionality_component": 0.0, "selected": true, "incumbent": false},
                {"symbol_idx": 1, "rank": 2, "score": 0.656, "volume_component": 0.4,
                 "ema_readiness_component": 0.2, "log_range_component": 0.056,
                 "rms_directionality_component": 0.0, "selected": false, "incumbent": false}
            ],
            "hysteresis_events": [{"incumbent_symbol_idx": 1, "incumbent_score": 0.6,
                "challenger_symbol_idx": 0, "challenger_score": 0.7, "score_gap": 0.1,
                "kept_incumbent": false}]
        }))
        .unwrap();
        assert_eq!(
            forager_line(&sel, &symbols, "long", "first"),
            "[forager] long selection | slots=1 selected=DOGE incumbents=- eligible=2/3 \
             hyst=0.050000 reason=first \
             top=1:DOGE=0.722000(sel)[vol=0.500,ema=0.200,vlt=0.022,rms=0.000],\
             2:XLM=0.656000[vol=0.400,ema=0.200,vlt=0.056,rms=0.000] \
             events=replaced:XLM<->DOGE gap=0.100000 excluded=ADA:missing_volume"
        );
        assert_eq!(coin_of(&symbols, 9), "idx:9");

        let key = |sel: &[&str], replaced: &[(&str, &str)]| SelectionKey {
            selected: sel.iter().map(|s| s.to_string()).collect(),
            slots: 1,
            replaced: replaced
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
        };
        let t0 = 1_000 * ONE_MIN_MS;
        let last = (key(&["DOGE"], &[]), t0);
        assert_eq!(
            forager_log_reason(None, &last.0, true, false, t0),
            Some("first")
        );
        assert_eq!(
            forager_log_reason(Some(&last), &last.0, true, false, t0 + ONE_MIN_MS),
            None
        );
        assert_eq!(
            forager_log_reason(Some(&last), &key(&["XLM"], &[]), true, false, t0 + 1),
            Some("selection_changed")
        );
        assert_eq!(
            forager_log_reason(
                Some(&last),
                &key(&["DOGE"], &[("XLM", "DOGE")]),
                true,
                false,
                t0 + 1
            ),
            Some("hysteresis_replacement")
        );
        let later = t0 + FORAGER_LOG_EVERY_MS;
        assert_eq!(
            forager_log_reason(Some(&last), &last.0, true, false, later),
            Some("periodic")
        );
        assert_eq!(
            forager_log_reason(Some(&last), &last.0, false, false, later),
            None
        );
        // A quiet swap waits a minute; emptying the selection does not.
        let swapped = key(&["XLM"], &[]);
        assert_eq!(
            forager_log_reason(Some(&last), &swapped, true, true, t0 + 1),
            None
        );
        assert_eq!(
            forager_log_reason(Some(&last), &swapped, true, true, t0 + ONE_MIN_MS),
            Some("selection_changed")
        );
        let empty = SelectionKey {
            slots: 0,
            ..key(&[], &[])
        };
        assert_eq!(
            forager_log_reason(Some(&last), &empty, true, true, t0 + 1),
            Some("selection_changed")
        );
    }

    #[test]
    fn stream_bars_only_continue_the_buffer() {
        let bar = |m: u64| [(m * ONE_MIN_MS) as f64, 1.0, 2.0, 0.5, 1.5, 3.0];
        let mut rows: Vec<Candle> = (10..=12).map(|m| Candle::new(bar(m))).collect();
        // A repeat of a held minute is skipped, 13 and 14 continue, 16 after
        // the missing 15 stays with REST.
        let end = 20 * ONE_MIN_MS;
        assert_eq!(
            extend_contiguous(
                &mut rows,
                &[bar(12), bar(13), bar(14), bar(16)],
                ONE_MIN_MS,
                end,
                100
            ),
            2
        );
        assert_eq!(rows.last().map(|c| c.ts), Some(14 * ONE_MIN_MS));
        // Nothing past the last finalized minute; the keep trims the front.
        assert_eq!(
            extend_contiguous(&mut rows, &[bar(15)], ONE_MIN_MS, 14 * ONE_MIN_MS, 100),
            0
        );
        assert_eq!(
            extend_contiguous(&mut rows, &[bar(15)], ONE_MIN_MS, end, 3),
            1
        );
        let ts: Vec<u64> = rows.iter().map(|c| c.ts / ONE_MIN_MS).collect();
        assert_eq!(ts, vec![13, 14, 15]);
        // No REST basis yet: the stream starts nothing.
        let mut empty = Vec::new();
        assert_eq!(
            extend_contiguous(&mut empty, &[bar(15)], ONE_MIN_MS, end, 100),
            0
        );
        assert!(empty.is_empty());
    }

    #[test]
    fn candle_cursor_starts_at_the_trailing_failures() {
        // The deadline ran out at the third candidate.
        assert_eq!(next_candle_cursor(5, &[true, true, false, false]), 7);
        // A lone failure earlier in the order does not pin the rotation.
        assert_eq!(next_candle_cursor(5, &[false, true, true, false]), 8);
        // Every refresh succeeded, or every one failed: keep the start.
        assert_eq!(next_candle_cursor(5, &[true, true, true]), 5);
        assert_eq!(next_candle_cursor(5, &[false, false]), 5);
        assert_eq!(next_candle_cursor(5, &[]), 5);
    }

    #[test]
    fn merge_replaces_overlaps_and_appends_newer_rows() {
        let row = |m: u64, c: f64| [(m * ONE_MIN_MS) as f64, c, c, c, c, 1.0];
        let closes = |buf: &[Candle]| -> Vec<(u64, f32)> {
            buf.iter().map(|c| (c.ts / ONE_MIN_MS, c.c)).collect()
        };
        let mut buf: Vec<Candle> = (1..=4).map(|m| Candle::new(row(m, 1.0))).collect();
        // Unordered, a duplicate (the later wins) and the open minute 7.
        merge(
            &mut buf,
            vec![row(6, 3.0), row(5, 2.0), row(6, 4.0), row(7, 9.0)],
            6 * ONE_MIN_MS,
            5,
        );
        assert_eq!(
            closes(&buf),
            vec![(2, 1.0), (3, 1.0), (4, 1.0), (5, 2.0), (6, 4.0)]
        );
        // An overlap replaces the kept row.
        merge(&mut buf, vec![row(4, 8.0), row(7, 5.0)], 7 * ONE_MIN_MS, 5);
        assert_eq!(
            closes(&buf),
            vec![(3, 1.0), (4, 8.0), (5, 2.0), (6, 4.0), (7, 5.0)]
        );
        merge(&mut buf, Vec::new(), 7 * ONE_MIN_MS, 5);
        assert_eq!(buf.len(), 5);
    }

    #[test]
    fn backfill_takes_only_rows_before_the_buffer() {
        let row = |m: u64, c: f64| [(m * ONE_MIN_MS) as f64, c, c, c, c, 1.0];
        let mut buf: Vec<Candle> = (5..=7).map(|m| Candle::new(row(m, 1.0))).collect();
        // The page runs past the buffer into the still-open minute 8.
        let page: Vec<Candle> = (2..=8).map(|m| Candle::new(row(m, 2.0))).collect();
        prepend(&mut buf, page, 3 * ONE_MIN_MS, 5 * ONE_MIN_MS);
        let ts: Vec<u64> = buf.iter().map(|c| c.ts / ONE_MIN_MS).collect();
        assert_eq!(ts, vec![3, 4, 5, 6, 7]);
        assert!(buf[2..].iter().all(|c| c.c == 1.0));
    }

    #[tokio::test]
    async fn an_interrupted_backfill_goes_on_after_its_pages() {
        let min = |m: u64| m * ONE_MIN_MS;
        let asked = std::cell::RefCell::new(Vec::new());
        // Two-row pages; `fail_at` refuses the page that starts there.
        let page = |since: u64, fail_at: u64| {
            asked.borrow_mut().push(since / ONE_MIN_MS);
            let out = if since == min(fail_at) {
                Err(ExchangeError::RateLimited {
                    retry_after_ms: 1000,
                })
            } else {
                Ok((0..2)
                    .map(|i| [(since + min(i)) as f64, 1.0, 1.0, 1.0, 1.0, 1.0])
                    .collect())
            };
            std::future::ready(out)
        };
        let minutes =
            |rows: &[Candle]| -> Vec<u64> { rows.iter().map(|c| c.ts / ONE_MIN_MS).collect() };
        let mut rows = Vec::new();
        let r = walk_backfill(&mut rows, min(10), min(18), 9, |s| page(s, 14)).await;
        assert!(r.is_err());
        assert_eq!(minutes(&rows), vec![10, 11, 12, 13]);
        // A start moved ahead within the held rows still goes on after them.
        walk_backfill(&mut rows, min(11), min(18), 9, |s| page(s, 0))
            .await
            .unwrap();
        assert_eq!(minutes(&rows), (10..18).collect::<Vec<_>>());
        assert_eq!(*asked.borrow(), vec![10, 12, 14, 14, 16]);

        // Pages that end short of the buffer are held, not passed as complete.
        let mut short = Vec::new();
        let r = walk_backfill(&mut short, min(10), min(14), 9, |s| {
            let rows = if s == min(10) {
                vec![[s as f64, 1.0, 1.0, 1.0, 1.0, 1.0]]
            } else {
                Vec::new()
            };
            std::future::ready(Ok(rows))
        })
        .await;
        assert!(r.is_err());
        assert_eq!(minutes(&short), vec![10]);

        // An older anchor, or one past the held rows, starts over.
        for start in [8, 30] {
            let mut rows: Vec<Candle> = (10..14)
                .map(|m| Candle::new([min(m) as f64, 1.0, 1.0, 1.0, 1.0, 1.0]))
                .collect();
            walk_backfill(&mut rows, min(start), min(start + 4), 9, |s| page(s, 0))
                .await
                .unwrap();
            assert_eq!(minutes(&rows), (start..start + 4).collect::<Vec<_>>());
        }
    }

    fn rec(pside: PositionSide, side: Side, t: &str, price: f64) -> OrderRec {
        OrderRec {
            symbol: "A/USDT:USDT".into(),
            side,
            pside,
            qty: 1.0,
            price,
            reduce_only: t.contains("close"),
            limit: true,
            pb_order_type: t.into(),
            risk_critical: false,
            churn_evidenced: false,
            market_distance: None,
            id: None,
            custom_id: None,
        }
    }

    fn held(pside: PositionSide) -> Position {
        Position {
            symbol: "A/USDT:USDT".into(),
            pside,
            size: 1.0,
            entry_price: 100.0,
            leverage: None,
            margin_mode: None,
            updated_ms: None,
        }
    }

    #[test]
    fn a_close_is_uncovered_without_a_resting_close_on_its_scope() {
        let close = rec(PositionSide::Long, Side::Sell, "close_grid_long", 101.0);
        let positions = [held(PositionSide::Long)];
        assert_eq!(
            uncovered_closes(std::slice::from_ref(&close), &[], &positions, true).len(),
            1
        );
        let resting = rec(PositionSide::Long, Side::Sell, "close_grid_long", 102.0);
        assert!(
            uncovered_closes(std::slice::from_ref(&close), &[resting], &positions, true).is_empty()
        );
        // A resting short close covers the long scope only in one-way mode.
        let short_close = rec(PositionSide::Short, Side::Buy, "close_grid_short", 99.0);
        assert_eq!(
            uncovered_closes(
                std::slice::from_ref(&close),
                std::slice::from_ref(&short_close),
                &positions,
                true
            )
            .len(),
            1
        );
        assert!(uncovered_closes(
            std::slice::from_ref(&close),
            &[short_close],
            &positions,
            false
        )
        .is_empty());
        // Not held: not uncovered.
        assert!(uncovered_closes(&[close], &[], &[], true).is_empty());
    }

    #[test]
    fn one_write_per_cycle_cancels_first() {
        let a = rec(
            PositionSide::Long,
            Side::Buy,
            "entry_grid_normal_long",
            99.0,
        );
        let b = rec(
            PositionSide::Long,
            Side::Buy,
            "entry_grid_normal_long",
            98.0,
        );
        let mut plan = Plan {
            cancels: vec![a.clone(), b.clone()],
            creates: vec![a.clone()],
            ..Default::default()
        };
        one_write(&mut plan);
        assert_eq!((plan.cancels.len(), plan.creates.len()), (1, 0));
        assert_eq!(plan.deferred_orders.len(), 2);
        let mut plan = Plan {
            creates: vec![a.clone(), b],
            ..Default::default()
        };
        one_write(&mut plan);
        assert_eq!(plan.creates, vec![a]);
    }

    #[test]
    fn definitive_rejections_are_the_ones_passivbot_trusts() {
        let rej = |code: &str, msg: &str| ExchangeError::Rejected {
            code: code.into(),
            msg: msg.into(),
        };
        assert!(definitive_create_rejection(&rej(
            "110007",
            "ab not enough for new order"
        )));
        assert!(definitive_create_rejection(&rej(
            "10001",
            "too many open orders"
        )));
        assert!(!definitive_create_rejection(&rej(
            "110072",
            "OrderLinkedID is duplicate"
        )));
        assert!(!definitive_create_rejection(&rej(
            "110007",
            "client order id exists"
        )));
        assert!(!definitive_create_rejection(&rej("10001", "params error")));
        assert!(!definitive_create_rejection(&ExchangeError::Network(
            "timeout".into()
        )));
    }

    #[test]
    fn protective_wave_sends_every_panic_close_and_only_panic_scope_cancels() {
        let on = |symbol: &str, o: OrderRec| OrderRec {
            symbol: symbol.into(),
            ..o
        };
        let panic = |symbol: &str, limit: bool| {
            on(
                symbol,
                OrderRec {
                    limit,
                    risk_critical: true,
                    ..rec(PositionSide::Long, Side::Sell, "close_panic_long", 1.0)
                },
            )
        };
        let entry = |symbol: &str| {
            on(
                symbol,
                rec(
                    PositionSide::Long,
                    Side::Buy,
                    "entry_initial_normal_long",
                    1.0,
                ),
            )
        };
        let tp = |symbol: &str| {
            on(
                symbol,
                rec(PositionSide::Long, Side::Sell, "close_grid_long", 2.0),
            )
        };
        let hsl_panic: BTreeSet<(String, PositionSide)> = ["A/USDT:USDT", "B/USDT:USDT"]
            .iter()
            .map(|s| (s.to_string(), PositionSide::Long))
            .collect();
        let run = |plan: &mut Plan| {
            let targets = protective_targets(plan, &hsl_panic)?;
            protective_wave(plan, &targets);
            protective_barrier(plan, true);
            cap_protective_cancels(plan, 2, true);
            Some(())
        };

        // One RED coin with resting orders: its cancels and the market panic
        // close go out together; a limit panic close waits for the cancels.
        let mut plan = Plan {
            cancels: vec![tp("A/USDT:USDT"), entry("A/USDT:USDT"), tp("C/USDT:USDT")],
            creates: vec![panic("A/USDT:USDT", false), entry("C/USDT:USDT")],
            ..Default::default()
        };
        assert!(run(&mut plan).is_some());
        assert_eq!(plan.cancels, vec![entry("A/USDT:USDT"), tp("A/USDT:USDT")]);
        assert_eq!(plan.creates, vec![panic("A/USDT:USDT", false)]);
        let why: Vec<_> = plan.deferred_orders.iter().map(|(_, w)| *w).collect();
        assert_eq!(why, vec!["hsl_protective", "hsl_protective"]);
        let mut plan = Plan {
            cancels: vec![tp("A/USDT:USDT")],
            creates: vec![panic("A/USDT:USDT", true)],
            ..Default::default()
        };
        assert!(run(&mut plan).is_some());
        assert_eq!(plan.cancels, vec![tp("A/USDT:USDT")]);
        assert!(plan.creates.is_empty());

        // Over the cancel capacity the RED pair's entries go first, and its
        // market panic close waits for the held cancel.
        let mut plan = Plan {
            cancels: vec![tp("A/USDT:USDT"), tp("A/USDT:USDT"), entry("A/USDT:USDT")],
            creates: vec![panic("A/USDT:USDT", false), panic("B/USDT:USDT", false)],
            ..Default::default()
        };
        assert!(run(&mut plan).is_some());
        assert_eq!(plan.cancels, vec![entry("A/USDT:USDT"), tp("A/USDT:USDT")]);
        assert_eq!(plan.creates, vec![panic("B/USDT:USDT", false)]);

        // Hedge mode: a held entry on (A, long) does not hold the market
        // panic close of (A, short).
        let mut hsl_both = hsl_panic.clone();
        hsl_both.insert(("A/USDT:USDT".to_string(), PositionSide::Short));
        let short_panic = on(
            "A/USDT:USDT",
            OrderRec {
                limit: false,
                risk_critical: true,
                ..rec(PositionSide::Short, Side::Buy, "close_panic_short", 1.0)
            },
        );
        let mut plan = Plan {
            cancels: vec![
                entry("A/USDT:USDT"),
                entry("A/USDT:USDT"),
                entry("A/USDT:USDT"),
            ],
            creates: vec![short_panic.clone()],
            ..Default::default()
        };
        let targets = protective_targets(&plan, &hsl_both).unwrap();
        protective_wave(&mut plan, &targets);
        protective_barrier(&mut plan, true);
        cap_protective_cancels(&mut plan, 2, true);
        assert_eq!(plan.creates, vec![short_panic]);

        // Two RED coins: both panic closes in one wave.
        let mut plan = Plan {
            creates: vec![panic("A/USDT:USDT", false), panic("B/USDT:USDT", false)],
            ..Default::default()
        };
        assert!(run(&mut plan).is_some());
        assert_eq!(plan.creates.len(), 2);

        // A create alone on a RED pair, or orders on the other side of it, do
        // not start the wave: the one-write rule applies instead.
        let short_entry = rec(
            PositionSide::Short,
            Side::Sell,
            "entry_initial_normal_short",
            1.0,
        );
        let plan = Plan {
            cancels: vec![tp("C/USDT:USDT"), short_entry.clone()],
            creates: vec![entry("A/USDT:USDT"), short_entry],
            ..Default::default()
        };
        assert!(protective_targets(&plan, &hsl_panic).is_none());

        // A panic forced by config (a panic close outside the HSL pairs)
        // plans through the ordinary path.
        let plan = Plan {
            creates: vec![panic("C/USDT:USDT", false)],
            ..Default::default()
        };
        assert!(protective_targets(&plan, &hsl_panic).is_none());

        // One-way mode: a cancel on the other side of a RED pair is deferred
        // by the wave and does not hold the pair's limit panic close.
        let other_side = on(
            "A/USDT:USDT",
            rec(
                PositionSide::Short,
                Side::Sell,
                "entry_initial_normal_short",
                3.0,
            ),
        );
        let mut plan = Plan {
            cancels: vec![other_side],
            creates: vec![panic("A/USDT:USDT", true)],
            ..Default::default()
        };
        let targets = protective_targets(&plan, &hsl_panic).unwrap();
        protective_wave(&mut plan, &targets);
        protective_barrier(&mut plan, false);
        assert!(plan.cancels.is_empty());
        assert_eq!(plan.creates, vec![panic("A/USDT:USDT", true)]);
    }

    #[test]
    fn postponed_cancels_go_out_when_no_close_first_create_landed() {
        let close = rec(PositionSide::Long, Side::Sell, "close_grid_long", 101.0);
        let stale = |p: f64| {
            rec(
                PositionSide::Short,
                Side::Sell,
                "entry_grid_normal_short",
                p,
            )
        };
        let plan = Plan {
            creates: vec![close.clone()],
            postponed_cancels: vec![stale(103.0), stale(104.0)],
            ..Default::default()
        };
        let rejected = |code: &str| WaveReport {
            creates_sent: 1,
            failures: 1,
            write_failures: vec![(
                close.symbol.clone(),
                ExchangeError::Rejected {
                    code: code.into(),
                    msg: String::new(),
                },
            )],
            ..Default::default()
        };
        // Held back before the exchange, or refused outright: one cancel.
        let held = WaveReport::default();
        let release = release_after_execute(&plan, &held, 5).expect("released");
        assert_eq!(release.cancels, vec![stale(103.0)]);
        assert!(release.creates.is_empty());
        assert!(release_after_execute(&plan, &rejected("110007"), 5).is_some());
        // Acknowledged, ambiguous, or capped to nothing: they wait.
        let acked = WaveReport {
            creates_sent: 1,
            creates_ok: 1,
            ..Default::default()
        };
        assert!(release_after_execute(&plan, &acked, 5).is_none());
        assert!(release_after_execute(&plan, &rejected("110072"), 5).is_none());
        let mismatch = WaveReport {
            creates_sent: 1,
            ..Default::default()
        };
        assert!(release_after_execute(&plan, &mismatch, 5).is_none());
        assert!(release_after_execute(&plan, &held, 0).is_none());
    }

    #[test]
    fn close_first_sends_uncovered_closes_alone() {
        let close = rec(PositionSide::Long, Side::Sell, "close_grid_long", 101.0);
        let entry = rec(
            PositionSide::Short,
            Side::Sell,
            "entry_grid_normal_short",
            102.0,
        );
        let stale = rec(
            PositionSide::Short,
            Side::Sell,
            "entry_grid_normal_short",
            103.0,
        );
        let mut plan = Plan {
            cancels: vec![stale.clone()],
            creates: vec![entry.clone(), close.clone()],
            ..Default::default()
        };
        let is_close = |o: &OrderRec| o.reduce_only;
        let postponed = close_first(&mut plan, &is_close, true);
        assert_eq!(plan.creates, vec![close.clone()]);
        assert!(plan.cancels.is_empty());
        assert_eq!(postponed, vec![stale.clone()]);
        assert_eq!(plan.deferred_orders.len(), 1);

        // The close survives the later filters: the cancel waits.
        let mut sent = plan.clone();
        release_postponed(&mut sent, postponed.clone());
        assert!(sent.cancels.is_empty());
        assert_eq!(sent.postponed_cancels, vec![stale.clone()]);
        assert_eq!(sent.deferred_orders.len(), 2);

        // Nothing was postponed: the planned cancels stay.
        let mut kept = plan.clone();
        kept.creates.clear();
        kept.cancels = vec![stale.clone()];
        release_postponed(&mut kept, Vec::new());
        assert_eq!(kept.cancels, vec![stale.clone()]);

        // The close is filtered out later: the cancel goes this cycle.
        plan.creates.clear();
        release_postponed(&mut plan, postponed);
        assert_eq!(plan.cancels, vec![stale.clone()]);

        // Same scope as a cancel (one-way mode): nothing changes.
        let mut plan = Plan {
            cancels: vec![stale],
            creates: vec![entry, close],
            ..Default::default()
        };
        assert!(close_first(&mut plan, &is_close, false).is_empty());
        assert_eq!(plan.creates.len(), 2);
        assert_eq!(plan.cancels.len(), 1);
    }

    /// Public 1m candles of one market, whose close is a function of the
    /// minute; counts the rows served and can fail every read.
    struct Klines {
        shift: f64,
        end_ms: std::sync::atomic::AtomicU64,
        /// The newest minute is served with a close that later changes.
        unsettled: std::sync::atomic::AtomicBool,
        served: std::sync::atomic::AtomicUsize,
        down: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl ExchangeClient for Klines {
        async fn load_markets(
            &self,
        ) -> Result<Vec<pb_exchange_bybit::MarketSpec>, pb_exchange_bybit::ExchangeError> {
            unreachable!()
        }
        async fn fetch_balance(
            &self,
        ) -> Result<pb_exchange_bybit::Balance, pb_exchange_bybit::ExchangeError> {
            unreachable!()
        }
        async fn fetch_positions(&self) -> Result<Vec<Position>, pb_exchange_bybit::ExchangeError> {
            unreachable!()
        }
        async fn fetch_open_orders(
            &self,
        ) -> Result<Vec<pb_exchange_bybit::OpenOrder>, pb_exchange_bybit::ExchangeError> {
            unreachable!()
        }
        async fn fetch_tickers(
            &self,
        ) -> Result<Vec<pb_exchange_bybit::Ticker>, pb_exchange_bybit::ExchangeError> {
            unreachable!()
        }
        async fn fetch_ohlcv(
            &self,
            _symbol: &str,
            _timeframe: &str,
            since_ms: Option<u64>,
            limit: usize,
        ) -> Result<Vec<pb_exchange_bybit::Candle>, pb_exchange_bybit::ExchangeError> {
            use std::sync::atomic::Ordering::Relaxed;
            if self.down.load(Relaxed) {
                return Err(pb_exchange_bybit::ExchangeError::Rejected {
                    code: "down".into(),
                    msg: String::new(),
                });
            }
            let first = since_ms.unwrap() / ONE_MIN_MS;
            // Five pages a call, as the Bybit client serves them.
            let last = (first + 5 * limit as u64).min(self.end_ms.load(Relaxed) / ONE_MIN_MS);
            self.served.fetch_add((last - first) as usize, Relaxed);
            Ok((first..last)
                .map(|m| {
                    let early = self.unsettled.load(Relaxed) && m + 1 == last;
                    let c = 100.0 + self.shift + (m % 977) as f64 / 7.0 + f64::from(early);
                    [(m * ONE_MIN_MS) as f64, c, c, c, c, 1.0]
                })
                .collect())
        }
        async fn fetch_fills(
            &self,
            _: Option<&str>,
            _: Option<u64>,
            _: Option<u64>,
        ) -> Result<Vec<Fill>, pb_exchange_bybit::ExchangeError> {
            unreachable!()
        }
        async fn fetch_closed_pnl(
            &self,
            _: Option<u64>,
            _: Option<u64>,
        ) -> Result<Vec<ClosedPnl>, pb_exchange_bybit::ExchangeError> {
            unreachable!()
        }
        async fn create_orders(
            &self,
            _: &[pb_exchange_bybit::NewOrder],
        ) -> Vec<pb_exchange_bybit::OrderResult<pb_exchange_bybit::OpenOrder>> {
            unreachable!()
        }
        async fn cancel_orders(
            &self,
            _: &[(String, String)],
        ) -> Vec<pb_exchange_bybit::OrderResult<pb_exchange_bybit::CancelAck>> {
            unreachable!()
        }
        async fn set_hedge_mode(&self) -> Result<(), pb_exchange_bybit::ExchangeError> {
            unreachable!()
        }
        async fn configure_symbol(
            &self,
            _: &str,
            _: f64,
            _: pb_exchange_bybit::MarginMode,
        ) -> Result<(), pb_exchange_bybit::ExchangeError> {
            unreachable!()
        }
    }

    #[tokio::test]
    async fn a_start_reads_the_hsl_history_from_the_shared_closes() {
        use std::sync::atomic::Ordering::Relaxed;
        let raw = include_str!("../../../../tests/fixtures/configs/fake_v9/tm_hslcoin.json");
        let cfg = ConfigV9::new(serde_json::from_str(raw).unwrap()).unwrap();
        let dir = std::env::temp_dir().join(format!("shared-closes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let now = 1_798_000_000_000;
        let later = now + 20 * ONE_MIN_MS;
        let start = |shift: f64| {
            let client = Arc::new(Klines {
                shift,
                end_ms: later.into(),
                unsettled: false.into(),
                served: 0.into(),
                down: false.into(),
            });
            let mut runner =
                LiveRunner9::new(cfg.clone(), client.clone(), Arc::new(|| 0), true).unwrap();
            runner.share_closes(dir.clone());
            (client, runner)
        };
        let symbol = "A/USDT:USDT";
        let positions = [Position {
            symbol: symbol.into(),
            ..held(PositionSide::Long)
        }];
        let (client, mut first) = start(0.0);
        first.refresh_hsl_sources(now, &positions).await.unwrap();
        let whole = first.hsl_m1[symbol].len();
        assert!(client.served.load(Relaxed) >= whole && whole > 2000);

        // A later start gets the same rows after reading the newest hour and
        // the 20 minutes since.
        first.refresh_hsl_sources(later, &positions).await.unwrap();
        let (client, mut second) = start(0.0);
        second.refresh_hsl_sources(later, &positions).await.unwrap();
        assert_eq!(second.hsl_m1, first.hsl_m1);
        assert!(second.hsl_failed.is_empty());
        // ... and the first start's newest minute, unsettled then.
        assert!(client.served.load(Relaxed) <= 81);

        // Unconfirmed rows are not used, and confirmed once the read works.
        let (client, mut third) = start(0.0);
        client.down.store(true, Relaxed);
        third.refresh_hsl_sources(later, &positions).await.unwrap();
        assert!(third.hsl_m1[symbol].is_empty());
        assert!(!third.hsl_failed[symbol]);

        // The candle buffer can confirm them instead, but not refuse them.
        let end = later / ONE_MIN_MS * ONE_MIN_MS - ONE_MIN_MS;
        for (off, confirmed) in [(1.0, false), (0.0, true)] {
            let m1 = (end / ONE_MIN_MS - 120..=end / ONE_MIN_MS)
                .map(|m| {
                    let c = 100.0 + off + (m % 977) as f64 / 7.0;
                    Candle::new([(m * ONE_MIN_MS) as f64, c, c, c, c, 1.0])
                })
                .collect();
            third.candles.entry(symbol.into()).or_default().m1 = m1;
            third.refresh_hsl_sources(later, &positions).await.unwrap();
            assert_eq!(third.hsl_failed[symbol], confirmed);
            assert_eq!(third.hsl_m1 == first.hsl_m1, confirmed);
        }
        third.hsl_m1.clear();
        third.candles.clear();
        client.down.store(false, Relaxed);
        third.refresh_hsl_sources(later, &positions).await.unwrap();
        assert_eq!(third.hsl_m1, first.hsl_m1);

        // Closes the exchange does not confirm are dropped and downloaded.
        let (client, mut fourth) = start(1.0);
        fourth.refresh_hsl_sources(later, &positions).await.unwrap();
        assert!(fourth.hsl_m1[symbol].is_empty());
        fourth.refresh_hsl_sources(later, &positions).await.unwrap();
        assert_eq!(fourth.hsl_m1[symbol].len(), first.hsl_m1[symbol].len());
        assert!(client.served.load(Relaxed) > whole);
        assert_ne!(fourth.hsl_m1, first.hsl_m1);
    }

    #[tokio::test]
    async fn the_shared_closes_hold_only_settled_minutes_and_stay_current() {
        use std::sync::atomic::Ordering::Relaxed;
        let raw = include_str!("../../../../tests/fixtures/configs/fake_v9/tm_hslcoin.json");
        let cfg = ConfigV9::new(serde_json::from_str(raw).unwrap()).unwrap();
        let dir = std::env::temp_dir().join(format!("settled-closes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let now = 1_798_000_000_000 / ONE_MIN_MS * ONE_MIN_MS;
        let symbol = "A/USDT:USDT";
        let positions = [Position {
            symbol: symbol.into(),
            ..held(PositionSide::Long)
        }];
        let client = Arc::new(Klines {
            shift: 0.0,
            end_ms: now.into(),
            unsettled: true.into(),
            served: 0.into(),
            down: false.into(),
        });
        let clock = Arc::new(std::sync::atomic::AtomicU64::new(now));
        let wall = clock.clone();
        let wall = Arc::new(move || wall.load(Relaxed));
        let mut runner = LiveRunner9::new(cfg, client.clone(), wall, true).unwrap();
        runner.share_closes(dir.clone());
        let store = SharedCloses::new(dir);
        let file = |to: u64| store.read(symbol, now - 100 * ONE_MIN_MS, to);
        let truth = |ts: u64| (100.0 + (ts / ONE_MIN_MS % 977) as f64 / 7.0) as f32;

        // The minute that just ended is held, not stored.
        runner.refresh_hsl_sources(now, &positions).await.unwrap();
        let newest = *runner.hsl_m1[symbol].last().unwrap();
        assert_eq!(newest.ts, now - ONE_MIN_MS);
        assert_ne!(newest.close, truth(newest.ts));
        assert_eq!(file(now).last().unwrap().ts, now - 2 * ONE_MIN_MS);

        // Running on, the file waits for the top-up.
        let soon = now + ONE_MIN_MS;
        client.end_ms.store(soon, Relaxed);
        runner.refresh_hsl_sources(soon, &positions).await.unwrap();
        clock.store(soon, Relaxed);
        runner.top_up_shared_closes().await;
        assert_eq!(file(soon).last().unwrap().ts, now - 2 * ONE_MIN_MS);

        let due = now + SHARED_TOP_UP_MS;
        client.end_ms.store(due, Relaxed);
        runner.refresh_hsl_sources(due, &positions).await.unwrap();
        clock.store(due, Relaxed);
        runner.top_up_shared_closes().await;
        assert!(file(due).iter().all(|c| c.close == truth(c.ts)));
        assert_eq!(file(due).last().unwrap().ts, due - 2 * ONE_MIN_MS);
        assert_eq!(
            corrected(&runner.hsl_m1[symbol], &file(due)).len(),
            2,
            "the two minutes held from an early read"
        );
        // A failed top-up is tried again only after a while.
        let again = due + SHARED_TOP_UP_MS;
        client.end_ms.store(again, Relaxed);
        clock.store(again, Relaxed);
        client.down.store(true, Relaxed);
        runner.top_up_shared_closes().await;
        client.down.store(false, Relaxed);
        runner.top_up_shared_closes().await;
        assert_eq!(file(again).last().unwrap().ts, due - 2 * ONE_MIN_MS);
        clock.store(again + SHARED_TOP_UP_RETRY_MS, Relaxed);
        runner.top_up_shared_closes().await;
        assert!(file(again).last().unwrap().ts >= again - 2 * ONE_MIN_MS);
    }
}
