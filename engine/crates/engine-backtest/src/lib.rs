//! Hour-by-hour backtester over engine-core's `decide`.
//!
//! Each hour `t`: decide on bars closed by `t`; market orders fill at the
//! open of bar `t`; resting orders are matched against bar `t`'s range; the
//! bar then feeds the indicators. Within one bar the matcher assumes the
//! adverse path first (adds and stops before take-profits), and a symbol that
//! filled an adverse order in a bar does not also take profit in it.
//!
//! With an [`IntrabarSource`], held symbols' resting orders are matched on
//! the hour's 1m candles instead, all symbols minute by minute together.
//! Forced exits (stops, risk closes, trailing, max hold) are checked at every
//! minute's close, and a fill re-plans its symbol's resting orders there the
//! way a live runner does, so a take-profit follows the new average at once;
//! they are placed at the fill's price, or at the close after a refused add
//! or a timed exit move (`docs/FIRST_PASSAGE.md` 3.6).
//! A scale-out part that fills is followed in the same candle by each later
//! part the candle reaches, resting (`rest_all`) or not
//! (`matching::further_parts`).
//! Decisions on entries stay hourly, except for `entry.every_minute`
//! symbols, which are walked every hour and may open at any minute's close
//! (a pullback or band reached inside the minute: there, `entry_trigger`),
//! and `entry.spike` triggers from [`BacktestData::triggers`], judged at the
//! start of their minute and opened in the minute of their `due_ts`.
//! Hours the source lacks fall back to the
//! 1h bar and are listed in [`Report::missing_minutes`].
//!
//! Funding settles at each rate's timestamp in [`BacktestData::funding`] on
//! the positions held then, at the latest close. The run is liquidated when
//! equity with every position at its bar's adverse extreme falls to the
//! maintenance margin of those positions (each instrument's risk-limit
//! tiers, or [`SimParams::maintenance_margin_rate`] without them). The test
//! comes after the bar's adverse fills and before its take-profits and
//! replay fills, so a take-profit never rescues a bar that liquidates. An
//! hour with symbols walked on 1m candles is checked at every minute, so a
//! position built and closed inside the hour counts too, and at the hour's
//! extremes only when a symbol held at the hour's start was matched on its
//! hour bar. Close equity after each
//! minute (an hour not walked: after the hour) gives the first-passage
//! times of [`Report`] (`docs/FIRST_PASSAGE.md`).
//! [`SimParams::max_leverage`] is the margin an opening order needs: without
//! it a martingale buys any size on the way down.
//!
//! With [`SimParams::replay`] set, another trader's recorded entries (and,
//! optionally, adds) are injected at their own time and price, and the
//! strategy's orders of those reasons are dropped, so the strategy's
//! remaining rules can be compared with what the trader did next.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::domain::account::{Account, Execution};
use engine_core::domain::features::FeatureStore;
use engine_core::domain::market::{
    Candle, HOUR_MS, Instrument, MINUTE_MS, MarginTier, Ms, OrderSide, Side, maintenance_margin,
};
use engine_core::domain::order::{Order, OrderKind, Plan, Reason};
use engine_core::domain::strategy::StrategyConfig;
use engine_core::ports::{Fill, IntrabarSource};
use engine_core::usecase::decide::{DecisionInput, decide, entry_trigger, spike_entries};
use engine_core::usecase::matching::{BarFill, Liquidity, further_parts, match_bar};
use serde::{Deserialize, Serialize};

pub mod first_passage;
mod triggers;

pub use first_passage::jitter;
pub use triggers::{SpikePlan, TriggerRow};

/// Hourly bars per symbol, sorted by `ts`, including history before `start_ms`
/// for indicator warm-up.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BacktestData {
    pub instruments: Vec<Instrument>,
    pub bars: BTreeMap<String, Vec<Candle>>,
    /// Funding settlements per symbol as `(ts, rate)`, sorted by `ts`; a
    /// symbol without any pays none.
    #[serde(default)]
    pub funding: BTreeMap<String, Vec<(Ms, f64)>>,
    /// `entry.spike`'s jumps from a trigger file, sorted by (`ts`,
    /// `symbol`); a spike config without them never enters.
    #[serde(default)]
    pub triggers: Vec<TriggerRow>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimParams {
    pub start_ms: Ms,
    pub end_ms: Ms,
    pub starting_balance: f64,
    #[serde(default = "default_maker_fee")]
    pub maker_fee: f64,
    #[serde(default = "default_taker_fee")]
    pub taker_fee: f64,
    /// Adverse price impact on market and stop fills, as a fraction.
    #[serde(default)]
    pub slippage: f64,
    /// Opening orders below this notional are skipped. Bybit does not apply its
    /// 5 USDT minimum to our broker-tagged orders, so the default is none;
    /// each instrument's `min_qty` still applies.
    #[serde(default)]
    pub min_notional: f64,
    /// Maintenance margin as a fraction of notional for instruments without
    /// risk-limit tiers.
    #[serde(default = "default_maintenance_margin_rate")]
    pub maintenance_margin_rate: f64,
    /// Opening fills that would take the account's total notional past this
    /// many times its equity, both at the fill's price, are rejected as the
    /// exchange rejects an order the margin does not cover. None: no limit.
    #[serde(default)]
    pub max_leverage: Option<f64>,
    /// A held symbol with no bar for this long is closed at its last price.
    #[serde(default = "default_stale_hours")]
    pub stale_close_hours: f64,
    #[serde(default)]
    pub replay: Option<Replay>,
    /// Indicators warm up on the bars of this window before `start_ms`
    /// only, so a run does not depend on older bars. None: every bar before
    /// the start.
    #[serde(default)]
    pub warmup_ms: Option<Ms>,
    /// First-leg price jitter seed ([`jitter`]); 0 leaves prices as they are.
    #[serde(default)]
    pub jitter_seed: u64,
}

/// Recorded fills that stand in for the strategy's own entries (and adds).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Replay {
    pub fills: Vec<ReplayFill>,
    #[serde(default)]
    pub blocks: ReplayBlocks,
}

/// Which of the strategy's own orders replay drops. In the report, a fill of
/// a blocked reason is always an injected one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayBlocks {
    /// The strategy keeps its adds and exits.
    #[default]
    Entries,
    /// The strategy keeps only its exits.
    EntriesAndAdds,
}

/// One recorded opening fill, applied as a taker fill at `price` with no
/// slippage and no `min_qty` check.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayFill {
    pub ts: Ms,
    pub symbol: String,
    pub side: Side,
    pub price: f64,
    pub qty: f64,
    /// `entry` or `add`.
    pub reason: Reason,
}

fn default_maker_fee() -> f64 {
    0.0002
}

fn default_taker_fee() -> f64 {
    0.00055
}

fn default_maintenance_margin_rate() -> f64 {
    0.01
}

/// The symbols that stopped trading (`docs/FIRST_PASSAGE.md` 3.10), with
/// the open time of their last 1h bar: that bar ends more than
/// `stale_close_hours` before the end of the latest bar of any symbol. One
/// ending closer to it is not counted, as its store may only lag.
pub fn ended_symbols(data: &BacktestData, stale_close_hours: f64) -> Vec<(&str, Ms)> {
    let limit = (stale_close_hours * HOUR_MS as f64) as Ms;
    let Some(data_end) = data
        .bars
        .values()
        .filter_map(|b| b.last())
        .map(|b| b.ts)
        .max()
    else {
        return Vec::new();
    };
    data.bars
        .iter()
        .filter_map(|(s, b)| Some((s.as_str(), b.last()?.ts)))
        .filter(|&(_, ts)| data_end - ts > limit)
        .collect()
}

fn default_stale_hours() -> f64 {
    24.0
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub strategy: String,
    pub final_equity: f64,
    pub multiple: f64,
    /// Largest peak-to-trough fall of hourly closing equity.
    pub max_drawdown: f64,
    /// Largest fall from the running peak with every position at its bar's
    /// adverse extreme; bars and peak are the minutes' in an hour walked on
    /// 1m candles.
    pub worst_intrabar_drawdown: f64,
    /// Opening fills rejected by [`SimParams::max_leverage`].
    #[serde(default)]
    pub margin_rejects: u64,
    /// Bars whose adverse fills were all openings the margin refused, and
    /// whose take-profits were matched instead.
    #[serde(default)]
    pub take_profits_after_refused_adds: u64,
    pub liquidated_at: Option<Ms>,
    pub positions_opened: u64,
    pub positions_closed: u64,
    pub winning_closes: u64,
    pub losing_closes: u64,
    /// Positions closed because their symbol stopped printing bars.
    pub stale_closes: u64,
    pub fees: f64,
    /// Funding paid, net of funding received.
    pub funding: f64,
    /// Symbol-hours whose resting orders were matched on 1m candles (all 60 minutes held).
    pub minute_hours: u64,
    /// Symbol-hours that needed 1m candles the source lacks (matched on the 1h bar).
    pub missing_minutes: Vec<(String, Ms)>,
    /// Replay fills applied.
    pub replay_applied: u64,
    /// Replay fills dropped because they do not fit the strategy's position:
    /// an add after the strategy closed it, an entry while one is still open,
    /// or a fill against its side.
    pub replay_skipped: u64,
    pub fills: Vec<Fill>,
    /// Hourly closing equity.
    pub equity: Vec<(Ms, f64)>,
    /// Realized balance at the same times as `equity`.
    #[serde(default)]
    pub balance: Vec<(Ms, f64)>,
    /// Lowest equity inside the hour `equity` closes, with every position at
    /// its bar's adverse extreme.
    #[serde(default)]
    pub low: Vec<(Ms, f64)>,
    /// Open time of the first minute whose close equity reached 1.5, 2 and 3
    /// times `starting_balance`, and fell below a quarter of it. An hour not
    /// walked minute by minute closes at its last minute.
    #[serde(default)]
    pub t_150: Option<Ms>,
    #[serde(default)]
    pub t_200: Option<Ms>,
    #[serde(default)]
    pub t_300: Option<Ms>,
    #[serde(default)]
    pub t_ruin: Option<Ms>,
    /// Lowest of those close equities before `t_200` (all of them if it never
    /// came).
    #[serde(default)]
    pub min_eq_pre200: Option<f64>,
    /// The position with the largest unrealised loss at the liquidating
    /// extreme.
    #[serde(default)]
    pub killer: Option<Killer>,
    /// Fills of reason `add`.
    #[serde(default)]
    pub adds: u64,
    /// Positions closed by a stop-loss fill.
    #[serde(default)]
    pub stops: u64,
    /// Positions closed by a time-limit exit.
    #[serde(default)]
    pub time_exits: u64,
    /// Opening orders the instrument's `min_qty` refused when they would have
    /// filled, once per symbol and number of legs held (a flat symbol's
    /// entries once until it next opens or closes a position).
    #[serde(default)]
    pub skipped_min_qty: u64,
    /// (symbol, hour) pairs with a position held when the hour's resting
    /// orders are matched; of those, `hourly_hours` were matched on the 1h
    /// bar for want of 1m candles (the symbol's first and last bar hours
    /// excepted), and `gap_hours` had no bar although later bars exist or
    /// the symbol is not in `ended_symbols`.
    #[serde(default)]
    pub held_hours: u64,
    #[serde(default)]
    pub hourly_hours: u64,
    #[serde(default)]
    pub gap_hours: u64,
    /// Positions that went more than 8 hours without a funding settlement
    /// for their symbol, each counted once.
    #[serde(default)]
    pub no_funding_positions: u64,
    /// Triggers whose symbol had no 1h bar in the hour of their due time.
    #[serde(default)]
    pub dropped_triggers: u64,
    /// `max_runup` checks made without the 1m candles of the trigger's
    /// hour, which leave that hour out of the low.
    #[serde(default)]
    pub runup_checks_without_minutes: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Killer {
    pub symbol: String,
    /// When the position's first leg filled.
    pub entry_ms: Ms,
    /// Positive.
    pub loss: f64,
}

/// A held position with no funding settlement for longer than this is
/// counted in [`Report::no_funding_positions`].
const FUNDING_GAP_MS: Ms = 8 * HOUR_MS;

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum BacktestError {
    #[error("start_ms must be before end_ms")]
    EmptyRange,
    #[error("starting_balance must be > 0")]
    NoBalance,
    #[error("bars for {0} are not sorted by ts")]
    Unsorted(String),
    #[error("funding for {0} is not sorted by ts")]
    UnsortedFunding(String),
    #[error("1m data: {0}")]
    Minutes(String),
    #[error("replay fill {0}: {1}")]
    Replay(usize, &'static str),
    #[error("a first-passage run needs max_leverage")]
    NoLeverage,
    #[error("trigger {0}: {1}")]
    Trigger(usize, &'static str),
}

/// A symbol matched on its hour bar, with the take-profits that wait for
/// the hour's liquidation test.
struct HourBar {
    symbol: String,
    orders: Vec<Order>,
    favourable: Vec<BarFill>,
    placed_at: Option<f64>,
}

/// What [`Sim::match_resting`] hands back to the hour step.
struct Resting {
    walked: Vec<String>,
    hourly: Vec<HourBar>,
    /// A symbol held at the hour's start was matched on its hour bar, so the
    /// hour's close and extremes decide for it.
    hour_bar_held: bool,
}

/// Whether `fills` are take-profits. The matcher fills either the adverse
/// path or the favourable one in a candle, never both.
fn takes_profit(orders: &[Order], fills: &[BarFill]) -> bool {
    fills
        .first()
        .is_some_and(|f| orders[f.order].reason == Reason::TakeProfit)
}

/// A held symbol's resting orders and the hour's 1m candles.
struct Walk {
    symbol: String,
    orders: Vec<Order>,
    /// The price `orders` were placed at, until they meet their first candle.
    placed_at: Option<f64>,
    minutes: Vec<Candle>,
    /// Opening orders below the instrument's `min_qty`, kept only to count
    /// the ones a candle reaches.
    too_small: Vec<Order>,
}

struct Sim<'a> {
    cfg: &'a StrategyConfig,
    p: &'a SimParams,
    acct: Account,
    report: Report,
    /// Realized PnL of the position currently open per symbol.
    open_pnl: BTreeMap<String, f64>,
    min_qty: BTreeMap<String, f64>,
    margin_tiers: BTreeMap<String, Vec<MarginTier>>,
    /// Latest price per symbol: the hour's, then each minute's close.
    marks: BTreeMap<String, f64>,
    /// Running peak of equity.
    peak: f64,
    /// Lowest equity the minute walk saw this hour.
    minute_low: f64,
    /// Replay fills not yet applied, by `ts`.
    replay: Vec<ReplayFill>,
    blocks: Option<ReplayBlocks>,
    /// Symbols walked every hour so their entries are decided at each 1m
    /// close (`entry.every_minute`).
    minute_entries: Vec<String>,
    bars: &'a BTreeMap<String, Vec<Candle>>,
    /// Symbols in `ended_symbols`: after their last bar a held hour is not a
    /// gap.
    ended: BTreeSet<&'a str>,
    /// Latest funding settlement seen while the symbol was held; cleared
    /// when a position opens.
    last_funding: BTreeMap<String, Ms>,
    /// Symbols whose open position is already in `no_funding_positions`.
    funding_gap_counted: Vec<String>,
    /// (symbol, legs held) already in `skipped_min_qty`; a symbol's entries
    /// are cleared when it opens or closes a position.
    min_qty_counted: Vec<(String, u32)>,
    triggers: &'a [TriggerRow],
    /// The first trigger not yet judged.
    trigger_next: usize,
    /// Triggers that passed, waiting for their due time.
    pending: Vec<TriggerRow>,
    /// Price of each symbol's last fill in the current bar, before slippage
    /// and jitter: where the orders that follow it are placed (3.6).
    last_px: BTreeMap<String, f64>,
    /// Symbols with an add the margin refused in the current bar: their
    /// orders are placed at the bar's close.
    refused_now: BTreeSet<String>,
    /// Placement prices of held symbols' orders that have not met a bar yet
    /// (usually a fill's), carried over an hour's start.
    carry: BTreeMap<String, f64>,
}

/// The plan at `now` with the given latest prices; every walked symbol takes
/// its reduce-only market orders from it, a symbol that filled also takes its
/// resting orders, and with `entry.every_minute` a flat walked symbol takes
/// its entry.
type Replan<'a> = dyn Fn(&Account, &BTreeMap<String, f64>, Ms) -> Plan + 'a;

/// Matches resting orders on the 1h bars.
pub fn run(
    cfg: &StrategyConfig,
    data: &BacktestData,
    p: &SimParams,
) -> Result<Report, BacktestError> {
    run_with(cfg, data, p, None)
}

/// [`run`], matching held symbols' resting orders on `intrabar`'s 1m candles.
pub fn run_with(
    cfg: &StrategyConfig,
    data: &BacktestData,
    p: &SimParams,
    intrabar: Option<&dyn IntrabarSource>,
) -> Result<Report, BacktestError> {
    if p.start_ms >= p.end_ms {
        return Err(BacktestError::EmptyRange);
    }
    if p.starting_balance <= 0.0 {
        return Err(BacktestError::NoBalance);
    }
    for (s, bars) in &data.bars {
        if bars.windows(2).any(|w| w[0].ts >= w[1].ts) {
            return Err(BacktestError::Unsorted(s.clone()));
        }
    }
    for (s, rates) in &data.funding {
        if rates.windows(2).any(|w| w[0].0 >= w[1].0) {
            return Err(BacktestError::UnsortedFunding(s.clone()));
        }
    }
    let mut replay = p.replay.as_ref().map_or_else(Vec::new, |r| r.fills.clone());
    for (i, f) in replay.iter().enumerate() {
        if f.ts < p.start_ms || f.ts >= p.end_ms {
            return Err(BacktestError::Replay(i, "ts outside start_ms..end_ms"));
        }
        if !(f.price > 0.0 && f.qty > 0.0) {
            return Err(BacktestError::Replay(i, "price and qty must be > 0"));
        }
        let blocks = p.replay.as_ref().map(|r| r.blocks);
        match (f.reason, blocks) {
            (Reason::Entry, _) | (Reason::Add, Some(ReplayBlocks::EntriesAndAdds)) => {}
            (Reason::Add, _) => {
                return Err(BacktestError::Replay(
                    i,
                    "adds need blocks entries_and_adds",
                ));
            }
            _ => return Err(BacktestError::Replay(i, "reason must be entry or add")),
        }
        let hour = f.ts.div_euclid(HOUR_MS) * HOUR_MS;
        let has_bar = data
            .bars
            .get(&f.symbol)
            .is_some_and(|b| b.binary_search_by_key(&hour, |c| c.ts).is_ok());
        if !has_bar {
            return Err(BacktestError::Replay(
                i,
                "symbol has no bar at the fill's hour",
            ));
        }
    }
    replay.sort_by_key(|f| f.ts);
    if !data.triggers.is_empty() && cfg.entry.spike.is_none() {
        return Err(BacktestError::Trigger(0, "triggers need entry.spike"));
    }
    for (i, w) in data.triggers.windows(2).enumerate() {
        if (w[0].ts, &w[0].symbol) > (w[1].ts, &w[1].symbol) {
            return Err(BacktestError::Trigger(i + 1, "not sorted by (ts, symbol)"));
        }
    }
    for (i, r) in data.triggers.iter().enumerate() {
        if r.due_ts < r.ts || !(r.price > 0.0 && r.due_price > 0.0) {
            return Err(BacktestError::Trigger(
                i,
                "due_ts before ts, or a price not > 0",
            ));
        }
    }
    let mut features = FeatureStore::new(&cfg.features);
    let mut cursor: BTreeMap<&str, usize> = BTreeMap::new();
    let mut prices: BTreeMap<String, f64> = BTreeMap::new();
    let mut last_bar_ts: BTreeMap<&str, Ms> = BTreeMap::new();
    let final_bar_ts: BTreeMap<&str, Ms> = ended_symbols(data, p.stale_close_hours)
        .into_iter()
        .collect();
    let start = p.start_ms.div_euclid(HOUR_MS) * HOUR_MS;

    // Warm-up: the bars that close by `start`, inside the warm-up window.
    let warm_from = p.warmup_ms.map_or(Ms::MIN, |w| start - w);
    for (s, bars) in &data.bars {
        let n = bars.partition_point(|b| b.ts + HOUR_MS <= start);
        let from = bars[..n].partition_point(|b| b.ts < warm_from);
        for b in &bars[from..n] {
            features.on_bar(s, b);
        }
        if n > from {
            prices.insert(s.clone(), bars[n - 1].close);
            last_bar_ts.insert(s, bars[n - 1].ts);
        }
        cursor.insert(s, n);
    }
    // Settlements up to `start` are before the run; later ones are paid as
    // the hours pass.
    let mut funding_cursor: BTreeMap<&str, usize> = data
        .funding
        .iter()
        .map(|(s, r)| (s.as_str(), r.partition_point(|&(ts, _)| ts <= start)))
        .collect();

    let mut sim = Sim {
        cfg,
        p,
        acct: Account::new(p.starting_balance),
        report: Report {
            strategy: cfg.name.clone(),
            ..Report::default()
        },
        open_pnl: BTreeMap::new(),
        min_qty: data
            .instruments
            .iter()
            .map(|i| (i.symbol.clone(), i.min_qty))
            .collect(),
        margin_tiers: data
            .instruments
            .iter()
            .map(|i| (i.symbol.clone(), i.margin_tiers.clone()))
            .collect(),
        marks: BTreeMap::new(),
        peak: p.starting_balance,
        minute_low: f64::INFINITY,
        replay,
        blocks: p.replay.as_ref().map(|r| r.blocks),
        minute_entries: cfg.minute_entry_symbols().to_vec(),
        bars: &data.bars,
        ended: final_bar_ts.keys().copied().collect(),
        last_funding: BTreeMap::new(),
        funding_gap_counted: Vec::new(),
        min_qty_counted: Vec::new(),
        triggers: &data.triggers,
        trigger_next: data.triggers.partition_point(|r| r.ts < p.start_ms),
        pending: Vec::new(),
        last_px: BTreeMap::new(),
        refused_now: BTreeSet::new(),
        carry: BTreeMap::new(),
    };
    let mut t = start;
    while t < p.end_ms {
        let bar_at = |s: &str| -> Option<Candle> {
            let i = *cursor.get(s)?;
            data.bars.get(s)?.get(i).filter(|b| b.ts == t).copied()
        };

        sim.marks.clone_from(&prices);
        sim.minute_low = f64::INFINITY;
        sim.settle_funding(t, &data.funding, &mut funding_cursor, &prices);
        sim.count_funding_gaps(t);
        sim.close_stale(t, &prices, &last_bar_ts, &final_bar_ts);
        // A symbol without the bar that closed at `t` (delisted or gapped)
        // cannot be entered this hour; held ones stay so they keep exits.
        let live: BTreeMap<String, f64> = prices
            .iter()
            .filter(|(s, _)| {
                last_bar_ts.get(s.as_str()) == Some(&(t - HOUR_MS))
                    || sim.acct.positions.contains_key(s.as_str())
            })
            .map(|(s, &px)| (s.clone(), px))
            .collect();
        let mut plan = decide(
            cfg,
            &DecisionInput {
                now: t,
                instruments: &data.instruments,
                prices: &live,
                features: &features,
                account: &sim.acct,
            },
        );
        // As in paper, only the minute step opens these.
        plan.market
            .retain(|o| o.reduce_only || !cfg.enters_by_the_minute(&o.symbol));
        let open_of = |s: &str| bar_at(s).map(|b| b.open).or_else(|| prices.get(s).copied());
        let has_bar = |s: &str| bar_at(s).is_some();
        sim.execute_market(&plan, t, &open_of, &has_bar);
        // A live runner re-plans as soon as market orders fill, so positions
        // opened this hour get their take-profit and next add for this bar.
        // Forced closes from the re-plan execute at the open; new entries wait
        // for the next hour.
        let plan = if plan.market.is_empty() {
            plan
        } else {
            let opens: BTreeMap<String, f64> = live
                .keys()
                .filter_map(|s| open_of(s).map(|o| (s.clone(), o)))
                .collect();
            let mut replan = decide(
                cfg,
                &DecisionInput {
                    now: t,
                    instruments: &data.instruments,
                    prices: &opens,
                    features: &features,
                    account: &sim.acct,
                },
            );
            replan.market.retain(|o| o.reduce_only);
            sim.execute_market(&replan, t, &open_of, &has_bar);
            replan
        };
        let replan = |acct: &Account, prices: &BTreeMap<String, f64>, now: Ms| {
            decide(
                cfg,
                &DecisionInput {
                    now,
                    instruments: &data.instruments,
                    prices,
                    features: &features,
                    account: acct,
                },
            )
        };
        let spike = |acct: &Account, prices: &BTreeMap<String, f64>, now: Ms, due: &[String]| {
            spike_entries(
                cfg,
                &DecisionInput {
                    now,
                    instruments: &data.instruments,
                    prices,
                    features: &features,
                    account: acct,
                },
                due,
            )
        };
        let Resting {
            walked,
            hourly,
            hour_bar_held,
        } = sim.match_resting(&plan, t, &live, &bar_at, intrabar, &replan, &spike)?;
        if sim.report.liquidated_at.is_some() {
            sim.record_hour(t, 0.0, 0.0, 0.0);
            break;
        }

        // Worst case inside the bar, then the bar's take-profits, then the
        // bar closes. The minute walk has already been through the bars of
        // an hour it covered.
        let by_the_minute = !walked.is_empty() && !hour_bar_held;
        let mut low = sim.minute_low;
        if !by_the_minute {
            for (s, pos) in &mut sim.acct.positions {
                // The minute walk already observed every minute after a
                // fill; the whole bar would include earlier ones.
                if let Some(b) = bar_at(s).filter(|_| !walked.contains(s)) {
                    pos.observe(b.high, b.low, b.close);
                }
            }
            sim.peak = sim.peak.max(sim.acct.equity(|s| prices.get(s).copied()));
            let (worst, liquidated) = sim.at_extremes(&|s| bar_at(s), &prices);
            low = low.min(worst);
            sim.record_drawdown(worst);
            if liquidated {
                sim.report.liquidated_at = Some(t);
                sim.report.killer = sim.killer(&|s| bar_at(s), &prices);
                sim.record_hour(t, 0.0, 0.0, 0.0);
                break;
            }
        }
        // Replay fills of a symbol matched on the hour bar come after its
        // take-profits; a position they open has no resting orders until
        // the next hour.
        for h in hourly {
            sim.apply_fills(&h.orders, &h.symbol, &h.favourable, t);
            if let Some(b) = bar_at(&h.symbol) {
                sim.fill_further_parts(&h.orders, &h.favourable, &h.symbol, &b, &prices, &replan);
            }
            sim.apply_replay(t + HOUR_MS, Some(&h.symbol));
        }
        // Every fill has a bar at its hour, so the paths above take them
        // all; this keeps any left from carrying into a later hour.
        sim.apply_replay(t + HOUR_MS, None);
        // Entries due in an hour without a minute walk; a position they
        // open has no resting orders until the next hour.
        sim.execute_due(t + HOUR_MS, &prices, &spike, &|_| true);
        // Orders that follow a fill outside the walk are placed at that fill
        // at the next hour's start.
        for (s, px) in std::mem::take(&mut sim.last_px) {
            if !walked.contains(&s)
                && sim.acct.positions.contains_key(&s)
                && !sim.refused_now.contains(&s)
                && !cfg.exits_move_at(&s, t + HOUR_MS)
            {
                sim.carry.insert(s, px);
            }
        }
        sim.refused_now.clear();

        for (s, bars) in &data.bars {
            let Some(i) = cursor.get_mut(s.as_str()) else {
                continue;
            };
            if let Some(b) = bars.get(*i).filter(|b| b.ts == t) {
                features.on_bar(s, b);
                prices.insert(s.clone(), b.close);
                last_bar_ts.insert(s, b.ts);
                *i += 1;
            }
        }
        let eq = sim.acct.equity(|s| prices.get(s).copied());
        sim.peak = sim.peak.max(eq);
        if !by_the_minute {
            sim.record_close(t + HOUR_MS - MINUTE_MS, eq);
        }
        sim.record_hour(t, eq, sim.acct.balance, low.min(eq));
        t += HOUR_MS;
    }

    let mut r = sim.report;
    // Whole-hour fills are applied after the minute walk; a stable
    // sort restores time order.
    r.fills.sort_by_key(|f| f.ts);
    r.final_equity = r.equity.last().map_or(p.starting_balance, |e| e.1);
    r.multiple = r.final_equity / p.starting_balance;
    let mut hi = p.starting_balance;
    for &(_, e) in &r.equity {
        hi = hi.max(e);
        if hi > 0.0 {
            r.max_drawdown = r.max_drawdown.max(1.0 - e / hi);
        }
    }
    Ok(r)
}

impl Sim<'_> {
    fn record_hour(&mut self, t: Ms, equity: f64, balance: f64, low: f64) {
        self.report.equity.push((t + HOUR_MS, equity));
        self.report.balance.push((t + HOUR_MS, balance));
        self.report.low.push((t + HOUR_MS, low));
    }

    fn record_drawdown(&mut self, low: f64) {
        let dd = if self.peak > 0.0 {
            1.0 - low / self.peak
        } else {
            1.0
        };
        self.report.worst_intrabar_drawdown = self.report.worst_intrabar_drawdown.max(dd);
    }

    /// Close equity of the minute opening at `minute`: the multiples, ruin
    /// and the low before doubling.
    fn record_close(&mut self, minute: Ms, eq: f64) {
        let capital = self.p.starting_balance;
        let r = &mut self.report;
        if r.t_200.is_none() && eq < 2.0 * capital {
            r.min_eq_pre200 = Some(r.min_eq_pre200.map_or(eq, |m| m.min(eq)));
        }
        for (t, multiple) in [
            (&mut r.t_150, 1.5),
            (&mut r.t_200, 2.0),
            (&mut r.t_300, 3.0),
        ] {
            if t.is_none() && eq >= multiple * capital {
                *t = Some(minute);
            }
        }
        if r.t_ruin.is_none() && eq < 0.25 * capital {
            r.t_ruin = Some(minute);
        }
    }

    /// The position losing most with every position at its adverse extreme,
    /// priced as in [`Sim::at_extremes`].
    fn killer(
        &self,
        bar_of: &dyn Fn(&str) -> Option<Candle>,
        prices: &BTreeMap<String, f64>,
    ) -> Option<Killer> {
        self.acct
            .positions
            .iter()
            .map(|(s, pos)| {
                let px = match (bar_of(s), pos.side) {
                    (Some(b), Side::Long) => b.low,
                    (Some(b), Side::Short) => b.high,
                    (None, _) => prices.get(s).copied().unwrap_or(pos.avg_price),
                };
                Killer {
                    symbol: s.clone(),
                    entry_ms: pos.opened_ms,
                    loss: -pos.unrealized(px),
                }
            })
            .max_by(|a, b| a.loss.total_cmp(&b.loss))
    }

    fn count_funding_gaps(&mut self, t: Ms) {
        for (s, pos) in &self.acct.positions {
            let last = self
                .last_funding
                .get(s)
                .copied()
                .unwrap_or(pos.opened_ms)
                .max(pos.opened_ms);
            if t - last > FUNDING_GAP_MS && !self.funding_gap_counted.contains(s) {
                self.funding_gap_counted.push(s.clone());
                self.report.no_funding_positions += 1;
            }
        }
    }

    /// Equity with every position at the adverse extreme of its bar (a symbol
    /// without one: at its price), and whether that liquidates the account.
    fn at_extremes(
        &self,
        bar_of: &dyn Fn(&str) -> Option<Candle>,
        prices: &BTreeMap<String, f64>,
    ) -> (f64, bool) {
        let mut worst = self.acct.balance;
        let mut maintenance = 0.0;
        for (s, pos) in &self.acct.positions {
            let px = match (bar_of(s), pos.side) {
                (Some(b), Side::Long) => b.low,
                (Some(b), Side::Short) => b.high,
                (None, _) => prices.get(s).copied().unwrap_or(pos.avg_price),
            };
            worst += pos.unrealized(px);
            maintenance += maintenance_margin(
                self.margin_tiers.get(s).map_or(&[][..], Vec::as_slice),
                pos.notional(px),
                self.p.maintenance_margin_rate,
            );
        }
        (worst, worst <= maintenance)
    }

    /// Whether the account's margin covers opening `qty` more at `price`.
    fn margin_covers(&mut self, symbol: &str, qty: f64, price: f64) -> bool {
        let Some(limit) = self.p.max_leverage else {
            return true;
        };
        let mark = |s: &str| {
            if s == symbol {
                Some(price)
            } else {
                self.marks.get(s).copied()
            }
        };
        let covered =
            self.acct.total_notional(mark) + qty * price <= self.acct.equity(mark) * limit;
        if !covered {
            self.report.margin_rejects += 1;
        }
        covered
    }

    /// Pays every settlement due by `t` on the positions held at `t`, priced
    /// at the latest close.
    fn settle_funding<'d>(
        &mut self,
        t: Ms,
        funding: &'d BTreeMap<String, Vec<(Ms, f64)>>,
        cursor: &mut BTreeMap<&'d str, usize>,
        prices: &BTreeMap<String, f64>,
    ) {
        for (s, rates) in funding {
            let i = cursor.entry(s.as_str()).or_default();
            while let Some(&(ts, rate)) = rates.get(*i).filter(|r| r.0 <= t) {
                *i += 1;
                if self.acct.positions.contains_key(s) {
                    self.last_funding.insert(s.clone(), ts);
                }
                let Some(&px) = prices.get(s) else { continue };
                if let Some(paid) = self.acct.apply_funding(s, px, rate) {
                    self.report.funding += paid;
                    *self.open_pnl.entry(s.clone()).or_default() -= paid;
                }
            }
        }
    }

    fn fill(&mut self, o: &Order, qty: f64, price: f64, fee_rate: f64, ts: Ms) {
        let fee = qty * price * fee_rate;
        let effect = self.acct.apply_fill(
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
        self.report.fees += fee;
        let pnl = self.open_pnl.entry(o.symbol.clone()).or_default();
        *pnl += effect.realized - fee;
        if effect.opened || effect.closed {
            self.min_qty_counted.retain(|(s, _)| *s != o.symbol);
        }
        if effect.opened {
            self.report.positions_opened += 1;
            self.last_funding.remove(&o.symbol);
        }
        if o.reason == Reason::Add && !o.reduce_only {
            self.report.adds += 1;
        }
        if effect.closed {
            match o.reason {
                Reason::StopLoss => self.report.stops += 1,
                Reason::TimeExit => self.report.time_exits += 1,
                _ => {}
            }
            self.funding_gap_counted.retain(|s| *s != o.symbol);
            let total = self.open_pnl.remove(&o.symbol).unwrap_or(0.0);
            self.report.positions_closed += 1;
            if total >= 0.0 {
                self.report.winning_closes += 1;
            } else {
                self.report.losing_closes += 1;
            }
        }
        self.report.fills.push(Fill {
            ts,
            symbol: o.symbol.clone(),
            side: o.side,
            order_side: o.order_side,
            qty,
            price,
            fee,
            reason: o.reason,
        });
    }

    /// `price` with [`SimParams::jitter_seed`]'s jitter when `o` opens a
    /// position; `key_ms` is the open time of the 1m bar whose price fills it.
    fn first_leg(&self, o: &Order, key_ms: Ms, price: f64) -> f64 {
        if o.reduce_only || self.acct.positions.contains_key(&o.symbol) {
            return price;
        }
        price * (1.0 + jitter(self.p.jitter_seed, &o.symbol, key_ms))
    }

    fn slipped(&self, order_side: OrderSide, price: f64) -> f64 {
        match order_side {
            OrderSide::Buy => price * (1.0 + self.p.slippage),
            OrderSide::Sell => price * (1.0 - self.p.slippage),
        }
    }

    /// Counts the refusals by `min_qty` in [`Report::skipped_min_qty`].
    fn opening_too_small(&mut self, o: &Order, price: f64) -> bool {
        if o.reduce_only {
            return false;
        }
        if self.below_min_qty(o) {
            self.count_min_qty(&o.symbol);
            return true;
        }
        o.qty * price < self.p.min_notional
    }

    /// One refusal per symbol and number of legs held, however often the
    /// order is placed again.
    fn count_min_qty(&mut self, symbol: &str) {
        let legs = self.acct.positions.get(symbol).map_or(0, |p| p.legs);
        let key = (symbol.to_string(), legs);
        if !self.min_qty_counted.contains(&key) {
            self.min_qty_counted.push(key);
            self.report.skipped_min_qty += 1;
        }
    }

    fn below_min_qty(&self, o: &Order) -> bool {
        !o.reduce_only && o.qty < self.min_qty.get(&o.symbol).copied().unwrap_or(0.0)
    }

    fn execute_market(
        &mut self,
        plan: &Plan,
        t: Ms,
        open_of: &dyn Fn(&str) -> Option<f64>,
        has_bar: &dyn Fn(&str) -> bool,
    ) {
        for o in &plan.market {
            if !self.allowed(o) {
                continue;
            }
            let Some(open) = open_of(&o.symbol) else {
                continue;
            };
            if !o.reduce_only && !has_bar(&o.symbol) {
                continue;
            }
            if self.opening_too_small(o, open) {
                continue;
            }
            let qty = self.order_qty(o);
            if qty <= 0.0 {
                continue;
            }
            let px = self.first_leg(o, t, self.slipped(o.order_side, open));
            if !o.reduce_only && !self.margin_covers(&o.symbol, qty, px) {
                continue;
            }
            self.fill(o, qty, px, self.p.taker_fee, t);
            // Its symbol's orders are placed at this hour's price.
            self.carry.remove(&o.symbol);
        }
    }

    /// Reduce-only orders never exceed the position they reduce.
    fn order_qty(&self, o: &Order) -> f64 {
        if o.reduce_only {
            self.acct
                .positions
                .get(&o.symbol)
                .map_or(0.0, |p| p.qty.min(o.qty))
        } else {
            o.qty
        }
    }

    /// Matches the hour's resting orders: held symbols with 1m candles
    /// minute by minute, the others on their hour bar, whose adverse fills
    /// follow the walk. The hour-bar symbols come back with their
    /// take-profits not yet applied, for after the hour's liquidation test.
    #[allow(clippy::too_many_arguments)]
    fn match_resting(
        &mut self,
        plan: &Plan,
        t: Ms,
        live: &BTreeMap<String, f64>,
        bar_at: &dyn Fn(&str) -> Option<Candle>,
        intrabar: Option<&dyn IntrabarSource>,
        replan: &Replan,
        spike: &SpikePlan,
    ) -> Result<Resting, BacktestError> {
        let carry = std::mem::take(&mut self.carry);
        let placed = |s: &str| carry.get(s).or(live.get(s)).copied();
        let mut by_symbol: BTreeMap<&str, Vec<Order>> = BTreeMap::new();
        for o in &plan.resting {
            by_symbol
                .entry(o.symbol.as_str())
                .or_default()
                .push(o.clone());
        }
        let mut walk: Vec<Walk> = Vec::new();
        let mut hourly: Vec<HourBar> = Vec::new();
        let mut adverse: Vec<Vec<BarFill>> = Vec::new();
        let mut hour_bar_held = false;
        // Every held symbol is walked, with or without resting orders, so
        // its extremes and closes reach the re-plans as they do in paper.
        // Resting orders of a symbol not held never fill.
        // Symbols a replay fill or a trigger may open this hour are walked too.
        let mut held: Vec<String> = self.acct.positions.keys().cloned().collect();
        held.extend(self.replay_symbols(t + HOUR_MS));
        held.extend(self.minute_entries.iter().cloned());
        held.extend(self.trigger_symbols(t, t + HOUR_MS));
        held.sort();
        held.dedup();
        for symbol in held.iter().map(String::as_str) {
            let holds = self.acct.positions.contains_key(symbol);
            if holds {
                self.report.held_hours += 1;
            }
            let Some(bar) = bar_at(symbol) else {
                let later = self
                    .bars
                    .get(symbol)
                    .and_then(|b| b.last())
                    .is_some_and(|b| b.ts > t);
                if holds && (later || !self.ended.contains(symbol)) {
                    self.report.gap_hours += 1;
                }
                // Without a bar its orders keep a fill's placement.
                if let Some(&px) = carry.get(symbol) {
                    self.carry.insert(symbol.to_string(), px);
                }
                continue;
            };
            let (orders, too_small) = self.tradable(by_symbol.remove(symbol).unwrap_or_default());
            let minutes = match intrabar {
                Some(src) => src
                    .minutes(symbol, t)
                    .map_err(|e| BacktestError::Minutes(format!("{symbol}@{t}: {e}")))?
                    .filter(|m| !m.is_empty()),
                None => None,
            };
            match minutes {
                Some(minutes) => {
                    self.report.minute_hours += 1;
                    walk.push(Walk {
                        symbol: symbol.to_string(),
                        orders,
                        // Placed at the live prices, as in paper, or at
                        // a fill whose orders have not met a bar yet.
                        placed_at: placed(symbol),
                        minutes,
                        too_small,
                    });
                }
                None => {
                    if intrabar.is_some() {
                        self.report.missing_minutes.push((symbol.to_string(), t));
                    }
                    let edge = self.bars.get(symbol).is_some_and(|b| {
                        b.first().map(|c| c.ts) == Some(t) || b.last().map(|c| c.ts) == Some(t)
                    });
                    if holds && !edge {
                        self.report.hourly_hours += 1;
                    }
                    let placed_at = placed(symbol);
                    let mut too_small = too_small;
                    self.count_too_small(&mut too_small, symbol, &bar, placed_at);
                    let fills = self.bar_fills(&orders, symbol, &bar, placed_at);
                    hour_bar_held |= holds;
                    adverse.push(if takes_profit(&orders, &fills) {
                        Vec::new()
                    } else {
                        fills.clone()
                    });
                    hourly.push(HourBar {
                        symbol: symbol.to_string(),
                        placed_at,
                        favourable: if takes_profit(&orders, &fills) {
                            fills
                        } else {
                            Vec::new()
                        },
                        orders,
                    });
                }
            }
        }
        let walked: Vec<String> = walk.iter().map(|w| w.symbol.clone()).collect();
        // Whole-hour fills come after the walk, so no minute's re-plan sees
        // them. Nothing in the walk touches an hour-bar symbol's position,
        // so its fills, matched on the position at the hour's start, hold.
        if walk.is_empty() {
            self.judge_triggers(t + HOUR_MS, &|_| None);
        } else {
            self.match_minutes(t, live, walk, replan, spike, hour_bar_held);
            if self.report.liquidated_at.is_some() {
                return Ok(Resting {
                    walked,
                    hourly,
                    hour_bar_held,
                });
            }
        }
        for (h, fills) in hourly.iter_mut().zip(&adverse) {
            let refused = self.apply_fills(&h.orders, &h.symbol, fills, t);
            let Some(bar) = bar_at(&h.symbol) else {
                continue;
            };
            let placed_at = h.placed_at;
            if let Some((rest, again)) =
                self.take_profits_without(&h.orders, &refused, fills, &h.symbol, &bar, placed_at)
            {
                h.orders = rest;
                h.favourable = again;
            }
        }
        Ok(Resting {
            walked,
            hourly,
            hour_bar_held,
        })
    }

    /// Drops orders replay stands in for, and splits off the adds the
    /// exchange would reject for their size.
    fn tradable(&self, mut orders: Vec<Order>) -> (Vec<Order>, Vec<Order>) {
        orders.retain(|o| self.allowed(o));
        orders.into_iter().partition(|o| !self.below_min_qty(o))
    }

    /// Counts in [`Report::skipped_min_qty`] the orders of `too_small` that
    /// `bar` reaches, and drops them: each is refused once.
    fn count_too_small(
        &mut self,
        too_small: &mut Vec<Order>,
        symbol: &str,
        bar: &Candle,
        placed_at: Option<f64>,
    ) {
        if too_small.is_empty() {
            return;
        }
        let reached = match_bar(
            too_small,
            self.acct.positions.get(symbol),
            bar,
            placed_at,
            0.0,
        );
        if !reached.is_empty() {
            self.count_min_qty(symbol);
        }
        let mut k = 0;
        too_small.retain(|_| {
            k += 1;
            !reached.iter().any(|f| f.order == k - 1)
        });
    }

    fn allowed(&self, o: &Order) -> bool {
        match (self.blocks, o.reason) {
            (None, _) => true,
            (Some(_), Reason::Entry) => false,
            (Some(ReplayBlocks::EntriesAndAdds), Reason::Add) => false,
            _ => true,
        }
    }

    /// Symbols with replay fills before `until`.
    fn replay_symbols(&self, until: Ms) -> Vec<String> {
        let mut out: Vec<String> = self
            .replay
            .iter()
            .take_while(|f| f.ts < until)
            .map(|f| f.symbol.clone())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Applies the replay fills before `until` (only `symbol`'s, if given);
    /// returns whether any was applied.
    fn apply_replay(&mut self, until: Ms, symbol: Option<&str>) -> bool {
        let mut applied = false;
        let mut i = 0;
        while i < self.replay.len() && self.replay[i].ts < until {
            if symbol.is_none_or(|s| s == self.replay[i].symbol) {
                let f = self.replay.remove(i);
                let held = self.acct.positions.get(&f.symbol).map(|p| p.side);
                let fits = match f.reason {
                    Reason::Entry => held.is_none(),
                    _ => held == Some(f.side),
                };
                if !fits {
                    self.report.replay_skipped += 1;
                } else {
                    let o = Order {
                        symbol: f.symbol,
                        side: f.side,
                        order_side: f.side.opening(),
                        qty: f.qty,
                        kind: OrderKind::Market,
                        reduce_only: false,
                        reason: f.reason,
                    };
                    self.fill(&o, f.qty, f.price, self.p.taker_fee, f.ts);
                    self.last_px.insert(o.symbol.clone(), f.price);
                    self.report.replay_applied += 1;
                    applied = true;
                }
            } else {
                i += 1;
            }
        }
        applied
    }

    /// The fills of `orders` in one candle, given the position held at its
    /// open.
    fn bar_fills(
        &self,
        orders: &[Order],
        symbol: &str,
        bar: &Candle,
        placed_at: Option<f64>,
    ) -> Vec<BarFill> {
        match_bar(
            orders,
            self.acct.positions.get(symbol),
            bar,
            placed_at,
            self.p.min_notional,
        )
    }

    /// After the take-profit `fills` of `orders` in `bar` are booked: each
    /// next scale-out part, planned at once on the reduced position and
    /// placed at the previous part's fill price, fills in the same bar if the
    /// bar reaches it or that price is already past its level (matching's
    /// [`further_parts`]).
    fn fill_further_parts(
        &mut self,
        orders: &[Order],
        fills: &[BarFill],
        symbol: &str,
        bar: &Candle,
        prices: &BTreeMap<String, f64>,
        replan: &Replan,
    ) {
        if self.cfg.exit.scale_out.is_none() {
            return;
        }
        let Some(side) = self.acct.positions.get(symbol).map(|p| p.side) else {
            return;
        };
        let mut at = prices.clone();
        further_parts(
            self,
            orders,
            fills,
            side,
            bar,
            |sim, filled| {
                let held = sim.acct.positions.get(symbol)?.qty;
                at.insert(symbol.to_string(), filled);
                let o = replan(&sim.acct, &at, bar.ts)
                    .resting
                    .into_iter()
                    .find(|o| o.symbol == symbol && o.reason == Reason::TakeProfit)?;
                Some((o, held))
            },
            |sim, o, f| {
                let (px, rate) = match f.liquidity {
                    Liquidity::Taker => (sim.slipped(o.order_side, f.price), sim.p.taker_fee),
                    Liquidity::Maker => (f.price, sim.p.maker_fee),
                };
                sim.fill(o, f.qty, px, rate, bar.ts);
                sim.last_px.insert(symbol.to_string(), f.price);
            },
        );
    }

    /// Books `fills` of `orders` at `ts`, refusing openings the margin does
    /// not cover; returns the indices of the refused orders.
    fn apply_fills(
        &mut self,
        orders: &[Order],
        symbol: &str,
        fills: &[BarFill],
        ts: Ms,
    ) -> Vec<usize> {
        let mut refused = Vec::new();
        for f in fills {
            let o = &orders[f.order];
            let (px, rate) = match f.liquidity {
                Liquidity::Taker => (self.slipped(o.order_side, f.price), self.p.taker_fee),
                Liquidity::Maker => (f.price, self.p.maker_fee),
            };
            // The matcher sizes a reduction by the adds before it, which the
            // margin may have refused.
            let qty = if o.reduce_only {
                let held = self.acct.positions.get(symbol).map_or(0.0, |p| p.qty);
                f.qty.min(held)
            } else if self.margin_covers(symbol, f.qty, px) {
                f.qty
            } else {
                refused.push(f.order);
                self.refused_now.insert(symbol.to_string());
                0.0
            };
            if qty > 0.0 {
                self.fill(o, qty, px, rate, ts);
                self.last_px.insert(symbol.to_string(), f.price);
            }
        }
        refused
    }

    /// After a bar whose adverse fills were all refused openings: an
    /// opening the margin refuses is not a fill, so the bar is matched again
    /// without the refused orders. Returns those orders and their fills when
    /// that reaches a take-profit (3.5, 3.7).
    fn take_profits_without(
        &mut self,
        orders: &[Order],
        refused: &[usize],
        fills: &[BarFill],
        symbol: &str,
        bar: &Candle,
        placed_at: Option<f64>,
    ) -> Option<(Vec<Order>, Vec<BarFill>)> {
        if refused.is_empty() || refused.len() < fills.len() {
            return None;
        }
        let rest: Vec<Order> = orders
            .iter()
            .enumerate()
            .filter(|(i, _)| !refused.contains(i))
            .map(|(_, o)| o.clone())
            .collect();
        let again = self.bar_fills(&rest, symbol, bar, placed_at);
        if !takes_profit(&rest, &again) {
            return None;
        }
        self.report.take_profits_after_refused_adds += 1;
        Some((rest, again))
    }

    /// Walks the hour minute by minute across every symbol at once, as
    /// paper trading does, so no decision sees a later minute of another
    /// symbol (hour-bar symbols keep their position from the hour's start
    /// until it ends). Each minute: the triggers of the minute are judged;
    /// every symbol's adverse-path fills (adds, stops);
    /// the liquidation test at the minute's extremes, which ends the walk
    /// when it liquidates; the take-profits of symbols without an adverse
    /// fill; replay fills inside the minute; due trigger entries of walked
    /// symbols; the minute's close equity; then
    /// one plan at the close: every walked symbol's reduce-only market
    /// orders (stops, risk closes, trailing exits) execute there, and
    /// symbols that filled, or whose timed exits may move there, take its
    /// resting orders.
    fn match_minutes(
        &mut self,
        t: Ms,
        live: &BTreeMap<String, f64>,
        mut walk: Vec<Walk>,
        replan: &Replan,
        spike: &SpikePlan,
        hour_close_follows: bool,
    ) {
        let mut prices = live.clone();
        let history = self.cfg.intraday_history();
        let mut ts = t;
        while ts < t + HOUR_MS {
            let close_ts = ts + MINUTE_MS;
            {
                let minutes_of = |s: &str| {
                    walk.iter()
                        .find(|w| w.symbol == s)
                        .map(|w| w.minutes.clone())
                };
                self.judge_triggers(close_ts, &minutes_of);
            }
            let mut filled = Vec::new();
            let mut moved = Vec::new();
            for w in &walk {
                self.last_px.remove(&w.symbol);
                self.refused_now.remove(&w.symbol);
            }
            let mut favourable: Vec<(usize, Vec<BarFill>)> = Vec::new();
            let held_at_open: Vec<bool> = walk
                .iter()
                .map(|w| self.acct.positions.contains_key(&w.symbol))
                .collect();
            for (k, w) in walk.iter_mut().enumerate() {
                let Some(m) = w.minutes.iter().find(|m| m.ts == ts).copied() else {
                    continue;
                };
                let placed_at = w.placed_at.take();
                if !held_at_open[k] {
                    continue;
                }
                self.count_too_small(&mut w.too_small, &w.symbol, &m, placed_at);
                let fills = self.bar_fills(&w.orders, &w.symbol, &m, placed_at);
                if takes_profit(&w.orders, &fills) {
                    favourable.push((k, fills));
                } else if !fills.is_empty() {
                    let refused = self.apply_fills(&w.orders, &w.symbol, &fills, m.ts);
                    if let Some((rest, again)) = self
                        .take_profits_without(&w.orders, &refused, &fills, &w.symbol, &m, placed_at)
                    {
                        w.orders = rest;
                        favourable.push((k, again));
                    }
                    filled.push(k);
                }
            }
            let minute_of = |s: &str| {
                let w = walk.iter().find(|w| w.symbol == s)?;
                w.minutes.iter().find(|m| m.ts == ts).copied()
            };
            let (low, liquidated) = self.at_extremes(&minute_of, &prices);
            self.minute_low = self.minute_low.min(low);
            self.record_drawdown(low);
            if liquidated {
                self.report.liquidated_at = Some(ts);
                self.report.killer = self.killer(&minute_of, &prices);
                return;
            }
            for (k, w) in walk.iter_mut().enumerate() {
                if let Some(m) = w.minutes.iter().find(|m| m.ts == ts) {
                    if let Some(i) = favourable.iter().position(|f| f.0 == k) {
                        let (_, fills) = favourable.swap_remove(i);
                        self.apply_fills(&w.orders, &w.symbol, &fills, m.ts);
                        self.fill_further_parts(&w.orders, &fills, &w.symbol, m, &prices, replan);
                        filled.push(k);
                    }
                    if let Some(pos) = self.acct.positions.get_mut(&w.symbol) {
                        pos.observe(m.high, m.low, m.close);
                    } else if !held_at_open[k] {
                        // A position that closed in this minute starts its
                        // range at the closing fill, not at the whole candle.
                        self.acct.observe_flat(&w.symbol, m.high, m.low);
                    }
                    prices.insert(w.symbol.clone(), m.close);
                    self.marks.insert(w.symbol.clone(), m.close);
                    if let Some(h) = &history {
                        self.acct
                            .observe_bar(&w.symbol, close_ts, m.high, m.close, h);
                    }
                    if self.acct.positions.contains_key(&w.symbol)
                        && self.cfg.exits_move_at(&w.symbol, close_ts)
                    {
                        filled.push(k);
                        moved.push(k);
                    }
                }
                // A replay fill inside this minute lands after the minute's
                // liquidation test, since the candle may hold prices from
                // before it, and before the re-plan at the close.
                if self.apply_replay(close_ts, Some(&w.symbol)) {
                    filled.push(k);
                }
            }
            // Trigger entries due in this minute, after its liquidation test;
            // their exits are placed at the due price and rest from the next
            // minute.
            // A symbol not walked opens after the hour instead, so that
            // the walk never values a position it has no candles for.
            let walked = |s: &str| walk.iter().any(|w| w.symbol == s);
            for s in self.execute_due(close_ts, &prices, spike, &walked) {
                if let Some(k) = walk.iter().position(|w| w.symbol == s) {
                    filled.push(k);
                }
            }
            let eq = self.acct.equity(|s| prices.get(s).copied());
            self.peak = self.peak.max(eq);
            // The hour's close records the last minute when a symbol on its
            // hour bar enters it.
            if !(hour_close_follows && close_ts == t + HOUR_MS) {
                self.record_close(ts, eq);
            }
            // Exits and risk checks are evaluated at every minute's close,
            // like a live runner polling; only symbols that filled, or
            // whose timed exits may move at this close, get new resting orders.
            let plan = replan(&self.acct, &prices, close_ts);
            for (k, w) in walk.iter_mut().enumerate() {
                if !self.acct.positions.contains_key(&w.symbol) {
                    continue;
                }
                let px = prices.get(&w.symbol).copied().unwrap_or(0.0);
                for o in plan
                    .market
                    .iter()
                    .filter(|o| o.symbol == w.symbol && o.reduce_only)
                {
                    let qty = self.order_qty(o);
                    if qty > 0.0 {
                        let fill_px = self.slipped(o.order_side, px);
                        self.fill(o, qty, fill_px, self.p.taker_fee, close_ts);
                    }
                }
                if filled.contains(&k) {
                    // At the last fill's price; at the close after a refused
                    // add or a timed move (3.6).
                    let at_fill =
                        self.last_px.get(&w.symbol).copied().filter(|_| {
                            !moved.contains(&k) && !self.refused_now.contains(&w.symbol)
                        });
                    w.placed_at = Some(at_fill.unwrap_or(px));
                    (w.orders, w.too_small) = self.tradable(
                        plan.resting
                            .iter()
                            .filter(|o| o.symbol == w.symbol)
                            .cloned()
                            .collect(),
                    );
                }
            }
            if !self.minute_entries.is_empty() {
                self.enter_at_close(&mut walk, ts, &prices, replan);
            }
            ts = close_ts;
        }
        for w in walk
            .iter()
            .filter(|w| self.acct.positions.contains_key(&w.symbol))
        {
            if let Some(px) = w.placed_at {
                self.carry.insert(w.symbol.clone(), px);
            }
        }
        for w in &walk {
            self.last_px.remove(&w.symbol);
            self.refused_now.remove(&w.symbol);
        }
    }

    /// `entry.every_minute`: at the close of minute `ts`, the plan's entries
    /// for walked symbols that are flat and had a candle this minute execute
    /// at that close (a pullback or band reached inside the minute: there),
    /// and each position opened takes its resting orders at
    /// once, so a take-profit and the reopening share a minute.
    fn enter_at_close(
        &mut self,
        walk: &mut [Walk],
        ts: Ms,
        prices: &BTreeMap<String, f64>,
        replan: &Replan,
    ) {
        let close_ts = ts + MINUTE_MS;
        let flat_with_bar = |acct: &Account, w: &Walk| {
            !acct.positions.contains_key(&w.symbol) && w.minutes.iter().any(|m| m.ts == ts)
        };
        let eligible: Vec<String> = walk
            .iter()
            .filter(|w| flat_with_bar(&self.acct, w))
            .map(|w| w.symbol.clone())
            .collect();
        if eligible.is_empty() {
            return;
        }
        // A pullback or band reached inside the minute enters there.
        let mut prices = prices.clone();
        for w in walk.iter().filter(|w| eligible.contains(&w.symbol)) {
            let Some(m) = w.minutes.iter().find(|m| m.ts == ts) else {
                continue;
            };
            if let Some(px) = entry_trigger(self.cfg, &self.acct, &w.symbol, m) {
                prices.insert(w.symbol.clone(), px);
            }
        }
        let prices = &prices;
        let plan = replan(&self.acct, prices, close_ts);
        let mut opened = Vec::new();
        for o in plan
            .market
            .iter()
            .filter(|o| o.reason == Reason::Entry && !o.reduce_only && eligible.contains(&o.symbol))
        {
            let Some(&px) = prices.get(&o.symbol) else {
                continue;
            };
            if !self.allowed(o) || self.opening_too_small(o, px) {
                continue;
            }
            // An entry already reached at its level fills there as maker.
            let (fill_px, fee_rate) = match o.kind {
                OrderKind::Limit { price } => (price, self.p.maker_fee),
                _ => (self.slipped(o.order_side, px), self.p.taker_fee),
            };
            let fill_px = self.first_leg(o, ts, fill_px);
            if !self.margin_covers(&o.symbol, o.qty, fill_px) {
                continue;
            }
            self.fill(o, o.qty, fill_px, fee_rate, close_ts);
            opened.push(o.symbol.clone());
        }
        if opened.is_empty() {
            return;
        }
        let plan = replan(&self.acct, prices, close_ts);
        for w in walk.iter_mut().filter(|w| opened.contains(&w.symbol)) {
            w.placed_at = prices.get(&w.symbol).copied();
            (w.orders, w.too_small) = self.tradable(
                plan.resting
                    .iter()
                    .filter(|o| o.symbol == w.symbol)
                    .cloned()
                    .collect(),
            );
        }
    }

    fn close_stale(
        &mut self,
        t: Ms,
        prices: &BTreeMap<String, f64>,
        last_bar_ts: &BTreeMap<&str, Ms>,
        final_bar_ts: &BTreeMap<&str, Ms>,
    ) {
        let limit = (self.p.stale_close_hours * HOUR_MS as f64) as Ms;
        let stale: Vec<String> = self
            .acct
            .positions
            .keys()
            .filter(|s| {
                last_bar_ts.get(s.as_str()).is_none_or(|&ts| {
                    // After its final bar a symbol is closed at the next hour,
                    // as the exchange closes positions at a delisting.
                    let ended = final_bar_ts.get(s.as_str()) == Some(&ts);
                    t - (ts + HOUR_MS) >= if ended { 0 } else { limit }
                })
            })
            .cloned()
            .collect();
        for s in stale {
            let Some(pos) = self.acct.positions.get(&s).cloned() else {
                continue;
            };
            let px = prices.get(&s).copied().unwrap_or(pos.avg_price);
            let o = Order {
                symbol: s.clone(),
                side: pos.side,
                order_side: pos.side.closing(),
                qty: pos.qty,
                kind: OrderKind::Market,
                reduce_only: true,
                reason: Reason::StaleClose,
            };
            let px = self.slipped(o.order_side, px);
            self.fill(&o, pos.qty, px, self.p.taker_fee, t);
            self.report.stale_closes += 1;
        }
    }
}
