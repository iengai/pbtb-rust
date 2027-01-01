//! Strategy configuration: the six building blocks and their parameters.
//!
//! A strategy is data. Adding a strategy means writing a config; adding a
//! building block means adding a variant here and its logic in `decide`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::domain::account::IntradayHistory;
use crate::domain::features::IndicatorSpec;
use crate::domain::market::{DAY_MS, HOUR_MS, MINUTE_MS, Ms, Side};
use crate::domain::signals::BarCondition;

/// The config schema version this build reads.
pub const CONFIG_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StrategyConfig {
    pub version: u32,
    pub name: String,
    pub side: Side,
    /// Indicators by name; score terms and entry conditions refer to them.
    pub features: BTreeMap<String, IndicatorSpec>,
    pub universe: UniverseSpec,
    pub score: ScoreSpec,
    pub entry: EntrySpec,
    pub ladder: LadderSpec,
    pub exit: ExitSpec,
    pub risk: RiskSpec,
    /// Per-symbol values that replace the strategy-wide ones.
    #[serde(default)]
    pub symbols: BTreeMap<String, SymbolOverride>,
    /// The bars read by the moving averages of `entry.band` and
    /// `exit.timed`, the signals of `entry` and `exit`,
    /// `exit.trailing.recent_high` and `entry.sell_off_pause`. Needs
    /// `entry.every_minute`.
    #[serde(default)]
    pub intraday: Option<Intraday>,
}

/// Bars built from 1m candles, aligned to the UTC day.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Intraday {
    /// Bar length; a divisor of 1440.
    pub bar_minutes: u32,
}

/// Values one symbol uses instead of the strategy-wide ones.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SymbolOverride {
    /// Replaces `ladder.initial`, the size of the first fill.
    pub initial: Option<Sizing>,
    /// Replaces the `distance` of every ladder leg.
    pub leg_distance: Option<f64>,
    /// Replaces the distance of each add in order; the last one repeats.
    /// Wins over `leg_distance`. Not with a `first_fill` leg, whose grid
    /// multiplies one distance.
    pub leg_distances: Option<Vec<f64>>,
    pub take_profit: Option<f64>,
    pub entry_pullback: Option<f64>,
    pub entry_band: Option<MaLevel>,
    /// Replaces the whole `entry.signals` list.
    pub entry_signals: Option<Vec<BarCondition>>,
    /// Replaces the whole `exit.timed` list.
    pub timed_exits: Option<Vec<TimedExit>>,
}

/// A price level at a fraction from the simple moving average of the last
/// `length` completed `intraday` closes. It moves only when a bar completes.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaLevel {
    pub length: usize,
    /// Fraction from the average, positive in the position's favour: a long
    /// entry band 2% under the average is -0.02, a long exit 0.1% over it
    /// 0.001; for a short the same signs mirror.
    pub offset: f64,
}

impl MaLevel {
    pub fn price(&self, side: Side, average: f64) -> f64 {
        side.favourable(average, self.offset)
    }

    fn is_valid(&self) -> bool {
        self.length > 0 && self.offset.is_finite() && self.offset.abs() < 1.0
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct UniverseSpec {
    /// Minimum age since listing, in days.
    pub min_age_days: f64,
    /// When set, only these symbols are eligible.
    pub include: Option<Vec<String>>,
    pub exclude: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScoreSpec {
    /// Empty ranks the symbols in the order `universe.include` lists them.
    pub terms: Vec<ScoreTerm>,
}

/// One term of the score: the cross-sectional percentile of a feature among
/// eligible symbols (0 = lowest, 1 = highest), times `weight`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScoreTerm {
    pub feature: String,
    pub weight: f64,
    /// Rank the lowest value best instead of the highest.
    #[serde(default)]
    pub lower_is_better: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntrySpec {
    /// Only the best `top_n` scored symbols are candidates.
    pub top_n: usize,
    /// Every condition must hold on a candidate for it to be entered.
    #[serde(default)]
    pub conditions: Vec<Condition>,
    /// A symbol is entered only once price has pulled back this fraction
    /// from its most favourable 1m extreme since its last position closed
    /// (since the first observation before any close): for a long, the
    /// highest high; for a short, the lowest low. Needs `every_minute`; the
    /// range is observed on 1m candles only, so a 1h-only run never enters.
    #[serde(default)]
    pub pullback: Option<f64>,
    /// UTC hours (0-23) at which new positions may open; empty = any hour.
    #[serde(default)]
    pub hours_utc: Vec<u8>,
    /// Cap on positions opened per UTC day.
    #[serde(default)]
    pub max_per_day: Option<u32>,
    /// Hours after a symbol's position closes before it may reopen.
    #[serde(default)]
    pub reentry_cooldown_hours: f64,
    /// Scans happen only in randomly drawn hours; absent = every allowed hour.
    #[serde(default)]
    pub sessions: Option<Sessions>,
    /// Market-wide conditions; new positions open only while all hold.
    /// Held positions keep their exits and adds.
    #[serde(default)]
    pub market_gates: Vec<MarketGate>,
    /// Entries are also decided at every 1m close, for the
    /// `universe.include` symbols only, so a position can reopen in the
    /// minute its take-profit fills. Requires `universe.include`.
    #[serde(default)]
    pub every_minute: bool,
    /// A flat symbol opens where price reaches this level, as a limit order
    /// resting there would fill: at the level as maker, or at the market as
    /// taker when the level moves past the price. Needs `every_minute`.
    #[serde(default)]
    pub band: Option<MaLevel>,
    /// New positions open only at UTC minutes divisible by this. A divisor
    /// of 60; needs `every_minute`. Not with `band` or a pullback, which
    /// open wherever inside a minute price reaches them.
    #[serde(default)]
    pub cadence_minutes: Option<u32>,
    /// A flat symbol opens at the close of an `intraday` bar on which every
    /// signal holds, at the market. Needs `intraday`; not with `band` or a
    /// pullback.
    #[serde(default)]
    pub signals: Vec<BarCondition>,
    /// One position opens at a time, on any symbol, and the next at least
    /// this many minutes after it.
    #[serde(default)]
    pub min_gap_minutes: Option<u32>,
    /// No position opens for a while after the whole universe fell at once.
    /// Needs `intraday` and `universe.include`.
    #[serde(default)]
    pub sell_off_pause: Option<SellOffPause>,
    /// Positions open only on a price jump seen in whole-market snapshots,
    /// never at a scan. Not with `every_minute`, `band`, `pullback`,
    /// `signals` or the scan's limits (`max_per_day`, `min_gap_minutes`,
    /// `reentry_cooldown_hours`, `conditions`, `hours_utc`, `sessions`,
    /// `sell_off_pause`, `universe.min_age_days`).
    #[serde(default)]
    pub spike: Option<SpikeEntry>,
}

/// Opens at the market where a symbol's last price stands at least `rise`
/// (a fraction) above its window's low over the last `window_seconds` (its
/// snapshots, plus completed one-minute bars under `minute_lows_above`),
/// `delay_seconds` after the `check_seconds` mark of the snapshot that saw it
/// (on a real account, after that snapshot), at that later snapshot's
/// price. Snapshots of every symbol are taken each `check_seconds`. A
/// symbol rising to the level counts again only after one snapshot below
/// it; the rules below are read at the trigger.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpikeEntry {
    pub rise: f64,
    pub window_seconds: u32,
    pub check_seconds: u32,
    #[serde(default)]
    pub delay_seconds: u32,
    /// The ticker's 24h change must be at least this (a fraction).
    #[serde(default)]
    pub min_change_24h: Option<f64>,
    /// Price must be at least this fraction below the all-time high: the
    /// higher of the symbol table's and the highest snapshot seen.
    #[serde(default)]
    pub min_below_ath: Option<f64>,
    /// The symbol table's circulating ratio (`circulating`) must be above
    /// this.
    #[serde(default)]
    pub min_circulating_ratio: Option<f64>,
    #[serde(default)]
    pub circulating: CirculatingRatio,
    /// The symbol table must mark the contract as open to copy trading in
    /// both directions.
    #[serde(default)]
    pub copy_trading_only: bool,
    /// The symbol table must mark the contract as a crypto asset.
    #[serde(default)]
    pub crypto_only: bool,
    /// No position opens on a symbol for this long after one closed on it
    /// by a fill that realized a loss before fees (a stop or a time exit).
    #[serde(default)]
    pub loss_cooldown_hours: Option<f64>,
    /// With a value, the window's low also takes the lows of the completed
    /// one-minute bars inside it, for symbols at least this fraction above
    /// their low (a price between two snapshots may have gone lower), as
    /// many per check as the request pace allows (symbols a jump could open
    /// first), and a start reads the last window of bars of every symbol
    /// held or passing the symbol table's rules first, so it watches at once.
    pub minute_lows_above: Option<f64>,
    #[serde(default)]
    pub max_runup: Option<MaxRunup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub squeeze_guard: Option<SqueezeGuard>,
    /// The coin's median daily turnover over 14 days (USDT, the market-data
    /// bucket's turnover table) must be at least this; an unknown one fails.
    /// Live and paper only: a trigger file does not carry it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_turnover_14d: Option<f64>,
    /// A jump is refused when the open interest at its 5-minute boundary
    /// stands at least this fraction above the one 240 minutes before; an
    /// unknown rise passes. Live and paper only: a trigger file carries no
    /// open interest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_oi_rise_240m: Option<f64>,
}

impl SpikeEntry {
    /// Whether a rule judges a jump's open-interest rises, so that a
    /// boundary the bot did not see is read from the exchange's history.
    pub fn judges_oi_rises(&self) -> bool {
        self.squeeze_guard.is_some() || self.max_oi_rise_240m.is_some()
    }
}

/// Refuses a jump on a perpetual that trades well under its index while its
/// open interest rises: the price at the trigger at least
/// `max_index_discount` (a fraction) under the index price `index` names
/// (last seen before the trigger's minute, or of the trigger's own
/// snapshot), and, with `min_oi_rise_30m`, the open
/// interest at the trigger's 5-minute boundary at least that fraction above
/// its value 30 minutes earlier. An open-interest boundary the bot did not
/// see is read from the exchange's history before the jump comes due; a
/// value still missing does not refuse. Live and paper only: the backtest
/// has no index or open interest history.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SqueezeGuard {
    pub max_index_discount: f64,
    #[serde(default, skip_serializing_if = "SqueezeIndex::is_before_minute")]
    pub index: SqueezeIndex,
    #[serde(default)]
    pub min_oi_rise_30m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<SqueezeRelease>,
}

/// Which index price `squeeze_guard` holds the trigger's price against.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SqueezeIndex {
    /// The one last seen before the trigger's minute.
    #[default]
    BeforeMinute,
    /// The one in the trigger's own ticker snapshot.
    Snapshot,
}

impl SqueezeIndex {
    fn is_before_minute(&self) -> bool {
        *self == Self::BeforeMinute
    }
}

/// Defers a flagged jump instead of refusing it: the symbol opens at the
/// first funding settlement after the trigger whose rate is at least
/// `min_funding`, if every entry rule but the guard passes then, and is
/// dropped after `max_wait_hours` without one. Paper only.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SqueezeRelease {
    pub min_funding: f64,
    pub max_wait_hours: f64,
}

/// Skips a jump whose price stands `limit` (a fraction) or more above the
/// symbol's lowest price over the `days` before the trigger's minute, or
/// over as much of them as the bot holds: a start reads that many days of
/// hour bars of every symbol held or passing the symbol table's rules, and
/// the snapshots and minute bars extend them. The oldest hour of the span
/// counts only once it lies wholly inside it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaxRunup {
    pub days: f64,
    pub limit: f64,
}

impl MaxRunup {
    pub fn span(&self) -> Ms {
        (self.days * 86_400_000.0) as Ms
    }
}

/// Which circulating ratio of the symbol table `min_circulating_ratio`
/// reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CirculatingRatio {
    /// Circulating over total supply.
    #[default]
    CircRatio,
    /// Circulating over the larger of total and maximum supply.
    CircFd,
}

/// Active while, at one of the last `within_bars` completed `intraday` bars,
/// every `universe.include` symbol's close was at least `drop` (a fraction)
/// under its close `bars` bars before; and while one of those closes is
/// missing.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SellOffPause {
    pub bars: usize,
    pub drop: f64,
    pub within_bars: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MarketGate {
    /// A feature of one reference symbol, such as BTCUSDT, within bounds.
    /// Closed while that symbol or its feature has no value.
    Symbol {
        symbol: String,
        feature: String,
        #[serde(default)]
        min: Option<f64>,
        #[serde(default)]
        max: Option<f64>,
    },
    /// The share of priced symbols whose feature is above `above` stays
    /// within bounds. Closed while no symbol has a value.
    Breadth {
        feature: String,
        above: f64,
        #[serde(default)]
        min_share: Option<f64>,
        #[serde(default)]
        max_share: Option<f64>,
    },
}

impl MarketGate {
    fn feature(&self) -> &str {
        match self {
            MarketGate::Symbol { feature, .. } | MarketGate::Breadth { feature, .. } => feature,
        }
    }
}

/// Scan sessions drawn per UTC hour: hour `h` is a session with probability
/// `min(1, per_day * w_h / sum(w))`, where `w` is `hour_weights` (all 1 when
/// empty) zeroed outside `entry.hours_utc`. The draw is a hash of `seed` and
/// the hour, so a backtest and a paper run with the same seed agree.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sessions {
    /// Expected sessions per day.
    pub per_day: f64,
    /// 24 relative weights, one per UTC hour.
    #[serde(default)]
    pub hour_weights: Vec<f64>,
    #[serde(default)]
    pub seed: u64,
}

impl Sessions {
    fn weight(&self, hour: usize, hours_utc: &[u8]) -> f64 {
        if !hours_utc.is_empty() && !hours_utc.iter().any(|&h| h as usize == hour) {
            return 0.0;
        }
        self.hour_weights.get(hour).copied().unwrap_or(1.0)
    }

    pub fn probability(&self, hour: usize, hours_utc: &[u8]) -> f64 {
        let total: f64 = (0..24).map(|h| self.weight(h, hours_utc)).sum();
        if total <= 0.0 {
            return 0.0;
        }
        (self.per_day * self.weight(hour, hours_utc) / total).min(1.0)
    }

    /// Whether the UTC hour containing `now` is a session.
    pub fn is_session(&self, now: Ms, hours_utc: &[u8]) -> bool {
        let hour_index = now.div_euclid(HOUR_MS);
        let hour = (now.rem_euclid(DAY_MS) / HOUR_MS) as usize;
        unit_hash(self.seed, hour_index as u64) < self.probability(hour, hours_utc)
    }
}

/// A uniform draw in [0, 1) from `seed` and `key` (SplitMix64 finalizer).
fn unit_hash(seed: u64, key: u64) -> f64 {
    let mut z = seed ^ key.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    (z >> 11) as f64 / (1u64 << 53) as f64
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Condition {
    pub feature: String,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
}

impl Condition {
    pub fn holds(&self, v: f64) -> bool {
        in_bounds(v, self.min, self.max)
    }
}

/// `lo <= v <= hi`, each bound optional.
pub fn in_bounds(v: f64, lo: Option<f64>, hi: Option<f64>) -> bool {
    lo.is_none_or(|m| v >= m) && hi.is_none_or(|m| v <= m)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LadderSpec {
    pub initial: Sizing,
    /// Adds after the first fill, in order.
    #[serde(default)]
    pub legs: Vec<Leg>,
    /// Repeated after `legs` run out, until `max_legs`.
    #[serde(default)]
    pub repeat: Option<Leg>,
    /// Total fills including the initial one.
    pub max_legs: u32,
    #[serde(default)]
    pub add_mode: AddMode,
    /// Every condition must hold on the symbol for an add to be placed.
    #[serde(default)]
    pub add_conditions: Vec<Condition>,
    /// An entry whose quantity rounds below the symbol's minimum is raised
    /// to the minimum instead of skipped.
    #[serde(default)]
    pub round_up_to_min_qty: bool,
    /// No add once the position's cost (qty x average price) reaches this,
    /// in quote currency; the add that crosses it is still placed.
    #[serde(default)]
    pub max_cost_to_add: Option<f64>,
    /// No add once price is more than this fraction against the average: a
    /// scan add stops chasing a runaway move, a resting add is not placed
    /// beyond it. A long is only capped when this is below 1.
    #[serde(default)]
    pub max_add_distance: Option<f64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddMode {
    /// A limit order rests at the trigger price.
    #[default]
    Resting,
    /// At each scan, a market add if price is at or past the trigger.
    Scan,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Sizing {
    /// Notional = equity x fraction.
    EquityFraction(f64),
    /// Notional in quote currency.
    Quote(f64),
    /// Notional = balance (realised, without open profit or loss) x fraction.
    BalanceFraction(f64),
}

impl Sizing {
    /// The first fill's notional at `equity` and the realised `balance`.
    pub fn notional(&self, equity: f64, balance: f64) -> f64 {
        match *self {
            Sizing::EquityFraction(f) => equity * f,
            Sizing::Quote(q) => q,
            Sizing::BalanceFraction(f) => balance * f,
        }
    }

    fn is_positive(&self) -> bool {
        let (Sizing::EquityFraction(v) | Sizing::Quote(v) | Sizing::BalanceFraction(v)) = *self;
        v.is_finite() && v > 0.0
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Leg {
    /// Adverse move that triggers this add, as a fraction.
    pub distance: f64,
    pub from: LegAnchor,
    /// Quantity relative to the previous fill's quantity.
    pub qty_mult: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LegAnchor {
    AvgPrice,
    LastFill,
    /// An evenly spaced grid from the position's first fill: add `k`
    /// (1 = the first add) rests at `distance x k` from it, sized at the
    /// first fill's quantity times the product of the legs' `qty_mult` up to
    /// `k`, so rounding one leg does not carry into the next.
    FirstFill,
    /// A grid from the position's first fill with its own spacing: each add
    /// rests at its own `distance` from that fill, sized as in `FirstFill`.
    /// Distances must rise from add to add.
    FirstFillAbsolute,
}

impl LegAnchor {
    /// Whether every add rests at once from the position's first fill.
    pub fn is_grid(self) -> bool {
        matches!(self, LegAnchor::FirstFill | LegAnchor::FirstFillAbsolute)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ExitSpec {
    /// Limit close at this favourable move from the average price.
    pub take_profit: Option<f64>,
    /// Market close once price has moved `threshold` in favour of the average
    /// and then retraced `retracement` from the best price since.
    /// `Trailing` has the options that narrow when it fires.
    pub trailing: Option<Trailing>,
    /// Stop-market close at this adverse move from the average price.
    pub stop_loss: Option<f64>,
    /// Market close after this many hours in the position.
    pub max_hold_hours: Option<f64>,
    /// Closing limits that take over from `take_profit` as the position ages
    /// or grows: of the entries that apply, the one with the largest
    /// `after_minutes` is in force (the later in the list on a tie). While
    /// none applies, `take_profit` is.
    pub timed: Vec<TimedExit>,
    /// Ages are read at UTC minutes divisible by this (a divisor of 1440),
    /// so an exit takes over at the first such mark at or past its age; an
    /// age of zero applies from the fill. 1 when absent.
    pub timed_step_minutes: Option<u32>,
    /// Market close at the close of an `intraday` bar on which it applies.
    pub signal: Option<SignalExit>,
    /// The position closes in equal parts at evenly spaced limits from the
    /// average, and may re-open what it closed. Not with `take_profit` (also
    /// per symbol), `timed`, `trailing` or ladder legs.
    pub scale_out: Option<ScaleOut>,
}

/// The position closes in `parts` limits: after `n` partial closes since
/// its last opening or add fill, one rests at `step x (n + 1)` in favour of
/// the average for `1 / (parts - n)` of what is held, so the last one takes
/// the rest. With `readd`, a limit rests at `readd` against the average for
/// everything closed since that fill; its fill is an add, from which the
/// parts count again. With `rest_all`, the parts after that one rest beside
/// it, each sized as if the ones before it had filled.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScaleOut {
    pub step: f64,
    pub parts: u32,
    #[serde(default)]
    pub readd: Option<f64>,
    /// Rest every remaining part at once instead of one at a time. Live, a
    /// part then fills at its level even when the price reaches it and turns
    /// within one pass, but gets no better price when the move runs past it.
    #[serde(default)]
    pub rest_all: bool,
}

/// Applies when every signal holds and the bar's close is at least
/// `min_profit` (a fraction, negative for a loss) in favour of the average.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignalExit {
    pub signals: Vec<BarCondition>,
    #[serde(default)]
    pub min_profit: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimedExit {
    /// Applies from this many minutes after the last opening or add fill.
    #[serde(default)]
    pub after_minutes: f64,
    /// Applies to positions of at least this many fills (default 1).
    #[serde(default = "one")]
    pub min_legs: u32,
    /// Applies to positions of at most this many fills.
    #[serde(default)]
    pub max_legs: Option<u32>,
    pub target: ExitTarget,
}

fn one() -> u32 {
    1
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ExitTarget {
    /// Favourable move from the average price.
    TakeProfit(f64),
    /// A moving-average level, whatever the position's profit there. While
    /// the average has no value, no closing limit rests.
    Ma(MaLevel),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trailing {
    pub threshold: f64,
    pub retracement: f64,
    /// Checked only at UTC minutes `offset_minutes` past a multiple of this
    /// (a divisor of 1440); every minute when absent.
    #[serde(default)]
    pub step_minutes: Option<u32>,
    /// Below `step_minutes`.
    #[serde(default)]
    pub offset_minutes: u32,
    /// `threshold` is read on the best 1m close since the last opening or
    /// add fill instead of on the best price; `retracement` still counts
    /// from the best price.
    #[serde(default)]
    pub threshold_on_close: bool,
    /// Closes only shortly after a run: a high at least this far above the
    /// average among the last bars.
    #[serde(default)]
    pub recent_high: Option<RecentHigh>,
    /// Closes only while price is at least this fraction in favour of the
    /// average, however far the best price ran.
    #[serde(default)]
    pub min_profit: Option<f64>,
}

/// A high of at least `min` (a fraction) above the average among the last
/// `bars` completed `intraday` bars, counting only bars that end after the
/// position's last opening or add fill. Long strategies only: no lows are
/// kept.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecentHigh {
    pub bars: usize,
    pub min: f64,
}

impl Trailing {
    /// Whether the exit is checked at `now`.
    pub fn due(&self, now: Ms) -> bool {
        self.step_minutes.is_none_or(|m| {
            now.div_euclid(MINUTE_MS).rem_euclid(i64::from(m)) == i64::from(self.offset_minutes)
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RiskSpec {
    pub max_positions: usize,
    /// Cap on total notional / equity; new positions and adds wait while above.
    #[serde(default)]
    pub max_total_exposure: Option<f64>,
    /// Cap on one symbol's notional / equity; adds stop at the cap.
    #[serde(default)]
    pub max_symbol_exposure: Option<f64>,
    /// Market close of a symbol whose unrealized loss exceeds this fraction of equity.
    #[serde(default)]
    pub max_symbol_loss: Option<f64>,
}

impl StrategyConfig {
    pub fn from_json(s: &str) -> Result<Self, ConfigError> {
        let cfg: StrategyConfig =
            serde_json::from_str(s).map_err(|e| ConfigError(e.to_string()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let err = |m: String| Err(ConfigError(m));
        if self.version != CONFIG_VERSION {
            return err(format!(
                "config version {} is not {CONFIG_VERSION}",
                self.version
            ));
        }
        for (name, spec) in &self.features {
            spec.validate()
                .map_err(|m| ConfigError(format!("feature {name}: {m}")))?;
        }
        let known = |f: &str| self.features.contains_key(f);
        if self.score.terms.is_empty()
            && self.universe.include.is_none()
            && self.entry.spike.is_none()
        {
            return err("score needs at least one term or a universe.include order".into());
        }
        for t in &self.score.terms {
            if !known(&t.feature) {
                return err(format!("score term names unknown feature {}", t.feature));
            }
            if !(t.weight.is_finite() && t.weight >= 0.0) {
                return err(format!(
                    "score weight for {} must be finite and >= 0",
                    t.feature
                ));
            }
        }
        for c in &self.entry.conditions {
            if !known(&c.feature) {
                return err(format!(
                    "entry condition names unknown feature {}",
                    c.feature
                ));
            }
        }
        if self.entry.every_minute && self.minute_entry_symbols().is_empty() {
            return err("entry.every_minute needs a non-empty universe.include".into());
        }
        let uses_pullback = self.entry.pullback.is_some()
            || self.symbols.values().any(|o| o.entry_pullback.is_some());
        if uses_pullback && !self.entry.every_minute {
            return err("entry pullback needs entry.every_minute".into());
        }
        self.validate_intraday()?;
        self.validate_spike()?;
        let mut legs = self.ladder.legs.iter().chain(&self.ladder.repeat);
        if legs.any(|l| l.from == LegAnchor::FirstFill)
            && self.symbols.values().any(|o| o.leg_distances.is_some())
        {
            return err("leg_distances cannot be combined with a first_fill leg".into());
        }
        if let Some(inc) = &self.universe.include
            && let Some(s) = self.symbols.keys().find(|s| !inc.contains(s))
        {
            return err(format!("symbols.{s} is not in universe.include"));
        }
        let positive = |f: Option<f64>| f.is_none_or(|f| f.is_finite() && f > 0.0);
        if !positive(self.entry.pullback)
            || !self.symbols.values().all(|o| {
                positive(o.leg_distance)
                    && positive(o.take_profit)
                    && positive(o.entry_pullback)
                    && o.leg_distances
                        .as_ref()
                        .is_none_or(|d| !d.is_empty() && d.iter().all(|&d| positive(Some(d))))
            })
        {
            return err("pullback, leg_distance and take_profit must be > 0".into());
        }
        if self.entry.top_n == 0 {
            return err("entry.top_n must be > 0".into());
        }
        if self.entry.hours_utc.iter().any(|&h| h > 23) {
            return err("entry.hours_utc must be 0-23".into());
        }
        if let Some(s) = &self.entry.sessions {
            if !(s.per_day.is_finite() && s.per_day >= 0.0) {
                return err("entry.sessions.per_day must be finite and >= 0".into());
            }
            if !s.hour_weights.is_empty()
                && (s.hour_weights.len() != 24
                    || s.hour_weights.iter().any(|w| !(w.is_finite() && *w >= 0.0)))
            {
                return err("entry.sessions.hour_weights must be 24 finite values >= 0".into());
            }
        }
        for g in &self.entry.market_gates {
            if !known(g.feature()) {
                return err(format!("market gate names unknown feature {}", g.feature()));
            }
            let crossed = |lo: Option<f64>, hi: Option<f64>| lo.zip(hi).is_some_and(|(l, h)| l > h);
            match g {
                MarketGate::Symbol {
                    symbol, min, max, ..
                } => {
                    if symbol.is_empty() || crossed(*min, *max) {
                        return err("symbol gate needs a symbol and min <= max".into());
                    }
                }
                MarketGate::Breadth {
                    min_share,
                    max_share,
                    ..
                } => {
                    let share_ok = |v: Option<f64>| v.is_none_or(|x| (0.0..=1.0).contains(&x));
                    if crossed(*min_share, *max_share)
                        || !share_ok(*min_share)
                        || !share_ok(*max_share)
                    {
                        return err("breadth gate shares must be 0-1 with min <= max".into());
                    }
                }
            }
        }
        for c in &self.ladder.add_conditions {
            if !known(&c.feature) {
                return err(format!("add condition names unknown feature {}", c.feature));
            }
        }
        if self
            .ladder
            .max_cost_to_add
            .is_some_and(|c| !(c.is_finite() && c > 0.0))
        {
            return err("ladder.max_cost_to_add must be > 0".into());
        }
        if self
            .ladder
            .max_add_distance
            .is_some_and(|d| !(d.is_finite() && d > 0.0))
        {
            return err("ladder.max_add_distance must be > 0".into());
        }
        if !self.ladder.initial.is_positive() {
            return err("ladder.initial must be > 0".into());
        }
        for (sym, o) in &self.symbols {
            if o.initial.as_ref().is_some_and(|s| !s.is_positive()) {
                return err(format!("symbols.{sym}.initial must be > 0"));
            }
        }
        if self.ladder.max_legs == 0 {
            return err("ladder.max_legs must be >= 1".into());
        }
        self.validate_absolute_legs()?;
        for leg in self.ladder.legs.iter().chain(self.ladder.repeat.iter()) {
            if !(leg.distance > 0.0 && leg.qty_mult > 0.0) {
                return err("ladder legs need distance > 0 and qty_mult > 0".into());
            }
        }
        if self.risk.max_positions == 0 {
            return err("risk.max_positions must be > 0".into());
        }
        let fractions = [
            self.exit.take_profit,
            self.exit.stop_loss,
            self.exit.trailing.as_ref().map(|t| t.threshold),
            self.exit.trailing.as_ref().map(|t| t.retracement),
        ];
        if fractions
            .iter()
            .flatten()
            .any(|f| !(f.is_finite() && *f > 0.0))
        {
            return err("exit fractions must be > 0".into());
        }
        Ok(())
    }

    fn validate_spike(&self) -> Result<(), ConfigError> {
        let err = |m: &str| Err(ConfigError(m.into()));
        let positive = |f: f64| f.is_finite() && f > 0.0;
        if let Some(s) = &self.entry.spike {
            if !positive(s.rise) || s.window_seconds == 0 || s.check_seconds == 0 {
                return err("entry.spike needs rise > 0, window_seconds and check_seconds > 0");
            }
            let e = &self.entry;
            if e.every_minute || e.band.is_some() || e.pullback.is_some() || !e.signals.is_empty() {
                return err("entry.spike is not with every_minute, band, pullback or signals");
            }
            // Spike entries do not read the scan's limits; refuse them rather
            // than ignore them.
            if e.max_per_day.is_some()
                || e.min_gap_minutes.is_some()
                || e.reentry_cooldown_hours != 0.0
                || !e.conditions.is_empty()
                || !e.hours_utc.is_empty()
                || e.sessions.is_some()
                || e.sell_off_pause.is_some()
                || self.universe.min_age_days != 0.0
            {
                return err(
                    "entry.spike is not with the scan's limits (max_per_day, min_gap_minutes, reentry_cooldown_hours, conditions, hours_utc, sessions, sell_off_pause, universe.min_age_days)",
                );
            }
            if s.loss_cooldown_hours
                .is_some_and(|h| !(h.is_finite() && h >= 0.0))
            {
                return err("entry.spike.loss_cooldown_hours must be >= 0");
            }
            if s.minute_lows_above
                .is_some_and(|m| !(m.is_finite() && m > 0.0 && m <= s.rise))
            {
                return err("entry.spike.minute_lows_above must be above 0 and at most rise");
            }
            if s.max_runup
                .is_some_and(|r| !(positive(r.days) && r.days <= 30.0 && positive(r.limit)))
            {
                return err("entry.spike.max_runup needs days in (0, 30] and limit > 0");
            }
            if s.min_below_ath.is_some_and(|m| !(0.0..1.0).contains(&m)) {
                return err("entry.spike.min_below_ath must be 0-1");
            }
            if s.min_turnover_14d.is_some_and(|m| !positive(m)) {
                return err("entry.spike.min_turnover_14d must be > 0");
            }
            if s.squeeze_guard.is_some_and(|g| {
                !(positive(g.max_index_discount) && g.max_index_discount < 1.0)
                    || g.min_oi_rise_30m.is_some_and(|m| !m.is_finite())
            }) {
                return err(
                    "entry.spike.squeeze_guard needs max_index_discount in (0, 1) and a finite min_oi_rise_30m",
                );
            }
            if s.squeeze_guard
                .and_then(|g| g.release)
                .is_some_and(|r| !(r.min_funding.is_finite() && positive(r.max_wait_hours)))
            {
                return err(
                    "entry.spike.squeeze_guard.release needs a finite min_funding and max_wait_hours > 0",
                );
            }
            if s.max_oi_rise_240m.is_some_and(|m| !positive(m)) {
                return err("entry.spike.max_oi_rise_240m must be > 0");
            }
            if s.max_oi_rise_240m.is_some() && s.squeeze_guard.is_some_and(|g| g.release.is_some())
            {
                return err(
                    "entry.spike.max_oi_rise_240m cannot be set with entry.spike.squeeze_guard.release",
                );
            }
        }
        if let Some(o) = &self.exit.scale_out {
            if !positive(o.step) || o.parts == 0 || o.readd.is_some_and(|r| !positive(r)) {
                return err("exit.scale_out needs step > 0, parts >= 1 and readd > 0");
            }
            let x = &self.exit;
            if x.take_profit.is_some()
                || !x.timed.is_empty()
                || x.trailing.is_some()
                || self.symbols.values().any(|o| o.take_profit.is_some())
            {
                return err("exit.scale_out is not with take_profit, timed or trailing");
            }
            if self.ladder.max_legs > 1
                && (!self.ladder.legs.is_empty() || self.ladder.repeat.is_some())
            {
                return err("exit.scale_out re-adds itself; the ladder must have no legs");
            }
        }
        Ok(())
    }

    /// Whether `symbol`'s entries are tied to the minute they are decided at,
    /// so that only a decision at a minute's own close may open it.
    pub fn enters_by_the_minute(&self, symbol: &str) -> bool {
        self.entry.cadence_minutes.is_some()
            || self.entry_band(symbol).is_some()
            || !self.entry_signals(symbol).is_empty()
    }

    fn validate_intraday(&self) -> Result<(), ConfigError> {
        let err = |m: &str| Err(ConfigError(m.into()));
        let divides =
            |n: Option<u32>, whole: u32| n.is_none_or(|n| n > 0 && whole.is_multiple_of(n));
        if !divides(self.intraday.map(|i| i.bar_minutes), 1440)
            || !divides(self.exit.timed_step_minutes, 1440)
        {
            return err("intraday.bar_minutes and exit.timed_step_minutes must divide 1440");
        }
        let e = &self.entry;
        if !divides(e.cadence_minutes, 60) {
            return err("entry.cadence_minutes must divide 60");
        }
        let bands: Vec<&MaLevel> = e
            .band
            .iter()
            .chain(self.symbols.values().filter_map(|o| o.entry_band.as_ref()))
            .collect();
        let timed: Vec<&TimedExit> = self
            .exit
            .timed
            .iter()
            .chain(
                self.symbols
                    .values()
                    .flat_map(|o| o.timed_exits.iter().flatten()),
            )
            .collect();
        let pullback =
            e.pullback.is_some() || self.symbols.values().any(|o| o.entry_pullback.is_some());
        if !bands.is_empty() && pullback {
            return err("an entry band and an entry pullback cannot be combined");
        }
        if e.cadence_minutes.is_some() && (!bands.is_empty() || pullback) {
            return err("entry.cadence_minutes cannot be combined with a band or a pullback");
        }
        if timed.iter().any(|t| {
            !(t.after_minutes.is_finite() && t.after_minutes >= 0.0)
                || matches!(t.target, ExitTarget::TakeProfit(f) if !(f.is_finite() && f > 0.0))
        }) {
            return err("timed exits need after_minutes >= 0 and take_profit > 0");
        }
        let levels = || {
            bands
                .iter()
                .copied()
                .chain(timed.iter().filter_map(|t| match &t.target {
                    ExitTarget::Ma(m) => Some(m),
                    ExitTarget::TakeProfit(_) => None,
                }))
        };
        if !levels().all(MaLevel::is_valid) {
            return err("a moving-average level needs length > 0 and an offset within -1..1");
        }
        if levels().next().is_some() && self.intraday.is_none() {
            return err("a moving-average level needs intraday.bar_minutes");
        }
        self.validate_signals(!bands.is_empty() || pullback)?;
        let per_minute = !bands.is_empty()
            || !timed.is_empty()
            || self.intraday.is_some()
            || e.cadence_minutes.is_some();
        if per_minute && !e.every_minute {
            return err("intraday, bands, cadence and timed exits need entry.every_minute");
        }
        Ok(())
    }

    fn validate_absolute_legs(&self) -> Result<(), ConfigError> {
        let err = |m: &str| Err(ConfigError(m.into()));
        let ladder = &self.ladder;
        let absolute = |l: &Leg| l.from == LegAnchor::FirstFillAbsolute;
        if ladder.repeat.as_ref().is_some_and(absolute) {
            return err("first_fill_absolute needs its own distance per leg, not a repeat");
        }
        if !ladder.legs.iter().any(absolute) {
            return Ok(());
        }
        if !ladder.legs.iter().all(absolute) || ladder.repeat.is_some() {
            return err("first_fill_absolute cannot be combined with another leg anchor");
        }
        let adds = ladder.legs.len().min(ladder.max_legs as usize - 1);
        let rises = |symbol: &str| {
            let d: Vec<f64> = ladder.legs[..adds]
                .iter()
                .enumerate()
                .map(|(n, l)| self.leg_distance(symbol, n, l))
                .collect();
            d.windows(2).all(|w| w[0] < w[1])
        };
        // An unlisted symbol reads the ladder's own distances.
        if !rises("") || !self.symbols.keys().all(|s| rises(s)) {
            return err("first_fill_absolute distances must rise from leg to leg");
        }
        Ok(())
    }

    fn validate_signals(&self, enters_at_a_level: bool) -> Result<(), ConfigError> {
        let err = |m: &str| Err(ConfigError(m.into()));
        let e = &self.entry;
        if !self.all_signals().all(BarCondition::is_valid) {
            return err("a bar signal needs a positive length (z_score: 2) and min <= max");
        }
        let uses_bars = self.all_signals().next().is_some()
            || e.sell_off_pause.is_some()
            || self.recent_high().is_some();
        if uses_bars && self.intraday.is_none() {
            return err("bar signals, sell_off_pause and recent_high need intraday.bar_minutes");
        }
        let entry_signals = !e.signals.is_empty()
            || self
                .symbols
                .values()
                .any(|o| o.entry_signals.as_ref().is_some_and(|s| !s.is_empty()));
        if entry_signals && enters_at_a_level {
            return err("entry signals cannot be combined with a band or a pullback");
        }
        if e.min_gap_minutes == Some(0) {
            return err("entry.min_gap_minutes must be > 0");
        }
        if e.sell_off_pause.is_some_and(|p| {
            p.bars == 0 || p.within_bars == 0 || !(p.drop.is_finite() && p.drop > 0.0)
        }) {
            return err("sell_off_pause needs bars, within_bars and drop > 0");
        }
        if let Some(x) = &self.exit.signal
            && (x.signals.is_empty() || x.min_profit.is_some_and(|p| !p.is_finite()))
        {
            return err("exit.signal needs a signal and a finite min_profit");
        }
        if let Some(t) = &self.exit.trailing
            && (t
                .step_minutes
                .is_some_and(|m| m == 0 || !1440u32.is_multiple_of(m))
                || t.offset_minutes >= t.step_minutes.unwrap_or(1)
                || t.min_profit.is_some_and(|p| !p.is_finite()))
        {
            return err(
                "exit.trailing needs a step dividing 1440, an offset below it, a finite min_profit",
            );
        }
        if let Some(r) = self.recent_high()
            && (self.side != Side::Long || r.bars == 0 || !(r.min.is_finite() && r.min > 0.0))
        {
            return err("exit.trailing.recent_high needs side long, bars > 0 and min > 0");
        }
        Ok(())
    }

    fn recent_high(&self) -> Option<RecentHigh> {
        self.exit.trailing.as_ref()?.recent_high
    }

    /// The completed intraday bars this strategy's moving averages, signals,
    /// trailing exit and sell-off pause need; `None` when it uses none.
    pub fn intraday_history(&self) -> Option<IntradayHistory> {
        let width = i64::from(self.intraday?.bar_minutes) * MINUTE_MS;
        let bands = self
            .entry
            .band
            .iter()
            .chain(self.symbols.values().filter_map(|o| o.entry_band.as_ref()))
            .map(|b| b.length);
        let exits = self
            .exit
            .timed
            .iter()
            .chain(
                self.symbols
                    .values()
                    .flat_map(|o| o.timed_exits.iter().flatten()),
            )
            .filter_map(|t| match t.target {
                ExitTarget::Ma(m) => Some(m.length),
                ExitTarget::TakeProfit(_) => None,
            });
        let pause = self.entry.sell_off_pause.map(|p| p.bars + p.within_bars);
        let signals = || self.all_signals().map(|c| c.signal);
        let closes = bands
            .chain(exits)
            .chain(pause)
            .chain(signals().map(|s| s.closes()))
            .chain(self.recent_high().map(|_| 1))
            .max()?;
        Some(IntradayHistory {
            width,
            closes,
            highs: signals()
                .map(|s| s.highs())
                .chain(self.recent_high().map(|r| r.bars))
                .max()
                .unwrap_or(0),
        })
    }

    /// Every bar condition of the config, of entries and of the exit.
    fn all_signals(&self) -> impl Iterator<Item = &BarCondition> {
        self.entry
            .signals
            .iter()
            .chain(
                self.symbols
                    .values()
                    .flat_map(|o| o.entry_signals.iter().flatten()),
            )
            .chain(self.exit.signal.iter().flat_map(|x| &x.signals))
    }

    pub fn entry_signals(&self, symbol: &str) -> &[BarCondition] {
        self.symbols
            .get(symbol)
            .and_then(|o| o.entry_signals.as_deref())
            .unwrap_or(&self.entry.signals)
    }

    pub fn entry_band(&self, symbol: &str) -> Option<&MaLevel> {
        self.symbols
            .get(symbol)
            .and_then(|o| o.entry_band.as_ref())
            .or(self.entry.band.as_ref())
    }

    pub fn timed_exits(&self, symbol: &str) -> &[TimedExit] {
        self.symbols
            .get(symbol)
            .and_then(|o| o.timed_exits.as_deref())
            .unwrap_or(&self.exit.timed)
    }

    /// Whether the resting orders of `symbol`, held, can change at `now`
    /// without a fill, so an executor must replace them there.
    pub fn exits_move_at(&self, symbol: &str, now: Ms) -> bool {
        !self.timed_exits(symbol).is_empty()
            && [
                self.exit.timed_step_minutes.unwrap_or(1),
                self.intraday.map_or(1440, |i| i.bar_minutes),
            ]
            .iter()
            .any(|&m| now.rem_euclid(i64::from(m) * MINUTE_MS) == 0)
    }

    /// The symbols whose bars the strategy reads, when it names them all:
    /// `universe.include` plus symbol-gate references. `None` when it needs
    /// the whole market's bars (a breadth gate, or no include list without
    /// `entry.spike`). Under `entry.spike` this does not bound what it trades.
    pub fn symbol_scope(&self) -> Option<Vec<String>> {
        // Spike entries read tickers, not bars: only the gates need bars.
        let mut out = match (&self.universe.include, &self.entry.spike) {
            (_, Some(_)) => self.universe.include.clone().unwrap_or_default(),
            (Some(include), None) => include.clone(),
            (None, None) => return None,
        };
        for g in &self.entry.market_gates {
            match g {
                MarketGate::Symbol { symbol, .. } => out.push(symbol.clone()),
                MarketGate::Breadth { .. } => return None,
            }
        }
        out.sort();
        out.dedup();
        Some(out)
    }

    /// Symbols whose entries are decided at every 1m close; empty unless
    /// `entry.every_minute`.
    pub fn minute_entry_symbols(&self) -> &[String] {
        match (&self.universe.include, self.entry.every_minute) {
            (Some(inc), true) => inc,
            _ => &[],
        }
    }

    pub fn take_profit(&self, symbol: &str) -> Option<f64> {
        self.symbols
            .get(symbol)
            .and_then(|o| o.take_profit)
            .or(self.exit.take_profit)
    }

    pub fn initial(&self, symbol: &str) -> &Sizing {
        self.symbols
            .get(symbol)
            .and_then(|o| o.initial.as_ref())
            .unwrap_or(&self.ladder.initial)
    }

    pub fn entry_pullback(&self, symbol: &str) -> Option<f64> {
        self.symbols
            .get(symbol)
            .and_then(|o| o.entry_pullback)
            .or(self.entry.pullback)
    }

    /// The distance for `symbol` of its `n`-th add (0 = the first), whose
    /// spec is `leg`.
    pub fn leg_distance(&self, symbol: &str, n: usize, leg: &Leg) -> f64 {
        let own = self.symbols.get(symbol);
        own.and_then(|o| o.leg_distances.as_ref())
            .and_then(|d| d.get(n).or(d.last()).copied())
            .or(own.and_then(|o| o.leg_distance))
            .unwrap_or(leg.distance)
    }

    /// The leg spec for the `n`-th add (0 = the first add after the initial fill).
    pub fn leg(&self, n: usize) -> Option<&Leg> {
        self.ladder.legs.get(n).or(self.ladder.repeat.as_ref())
    }
}

#[derive(Debug, thiserror::Error, PartialEq)]
#[error("invalid strategy config: {0}")]
pub struct ConfigError(pub String);

/// Sets `ptr` (a JSON pointer) in a config's JSON, creating objects along
/// the way: how a searcher's parameters patch a base config.
pub fn set_pointer(
    v: &mut serde_json::Value,
    ptr: &str,
    new: serde_json::Value,
) -> Result<(), String> {
    let Some(rest) = ptr.strip_prefix('/') else {
        return Err(format!("param {ptr} is not a JSON pointer"));
    };
    let parts: Vec<String> = rest
        .split('/')
        .map(|p| p.replace("~1", "/").replace("~0", "~"))
        .collect();
    let mut cur = v;
    for (i, p) in parts.iter().enumerate() {
        let last = i + 1 == parts.len();
        cur = match cur {
            serde_json::Value::Object(m) => {
                if last {
                    m.insert(p.clone(), new);
                    return Ok(());
                }
                m.entry(p.clone())
                    .or_insert_with(|| serde_json::Value::Object(Default::default()))
            }
            serde_json::Value::Array(a) => {
                let k: usize = p.parse().map_err(|_| format!("param {ptr}: index {p}"))?;
                let Some(slot) = a.get_mut(k) else {
                    return Err(format!("param {ptr}: index {k} out of range"));
                };
                if last {
                    *slot = new;
                    return Ok(());
                }
                slot
            }
            _ => return Err(format!("param {ptr}: {p} is inside a non-container")),
        };
    }
    Err(format!("param {ptr} is empty"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spike_turnover_floor_is_optional_finite_and_positive() {
        let doc = |floor: Option<f64>| {
            let mut v = serde_json::json!({
                "version": 1, "name": "t", "side": "short",
                "features": {}, "universe": {}, "score": { "terms": [] },
                "entry": { "top_n": 1, "spike": {
                    "rise": 0.12, "window_seconds": 540, "check_seconds": 2 } },
                "ladder": { "initial": { "balance_fraction": 0.15 }, "max_legs": 1 },
                "exit": { "take_profit": 0.02 },
                "risk": { "max_positions": 6 }
            });
            if let Some(f) = floor {
                v["entry"]["spike"]["min_turnover_14d"] = f.into();
            }
            v.to_string()
        };
        let floor = |c: &StrategyConfig| c.entry.spike.as_ref().unwrap().min_turnover_14d;
        let mut plain = StrategyConfig::from_json(&doc(None)).unwrap();
        assert_eq!(floor(&plain), None);
        // A config without the field is written back without it.
        let text = serde_json::to_string(&plain).unwrap();
        assert!(!text.contains("min_turnover_14d"));
        assert_eq!(StrategyConfig::from_json(&text).unwrap(), plain);
        let set = StrategyConfig::from_json(&doc(Some(50.0))).unwrap();
        assert_eq!(floor(&set), Some(50.0));
        for bad in [0.0, -1.0] {
            let e = StrategyConfig::from_json(&doc(Some(bad))).unwrap_err();
            assert!(e.0.contains("min_turnover_14d"), "{}", e.0);
        }
        for bad in [f64::NAN, f64::INFINITY] {
            plain.entry.spike.as_mut().unwrap().min_turnover_14d = Some(bad);
            assert!(plain.validate().is_err());
        }
    }

    #[test]
    fn a_spike_open_interest_limit_is_optional_finite_and_positive_and_not_with_a_release() {
        let doc = |limit: Option<f64>, guard: Option<serde_json::Value>| {
            let mut v = serde_json::json!({
                "version": 1, "name": "t", "side": "short",
                "features": {}, "universe": {}, "score": { "terms": [] },
                "entry": { "top_n": 1, "spike": {
                    "rise": 0.12, "window_seconds": 540, "check_seconds": 2 } },
                "ladder": { "initial": { "balance_fraction": 0.15 }, "max_legs": 1 },
                "exit": { "take_profit": 0.02 },
                "risk": { "max_positions": 6 }
            });
            if let Some(l) = limit {
                v["entry"]["spike"]["max_oi_rise_240m"] = l.into();
            }
            if let Some(g) = guard {
                v["entry"]["spike"]["squeeze_guard"] = g;
            }
            v.to_string()
        };
        let limit = |c: &StrategyConfig| c.entry.spike.as_ref().unwrap().max_oi_rise_240m;
        let judges = |c: &StrategyConfig| c.entry.spike.as_ref().unwrap().judges_oi_rises();
        let guard = serde_json::json!({ "max_index_discount": 0.05 });
        let mut plain = StrategyConfig::from_json(&doc(None, None)).unwrap();
        assert_eq!(limit(&plain), None);
        assert!(!judges(&plain));
        // A config without the field is written back without it.
        let text = serde_json::to_string(&plain).unwrap();
        assert!(!text.contains("max_oi_rise_240m"));
        assert_eq!(StrategyConfig::from_json(&text).unwrap(), plain);
        let set = StrategyConfig::from_json(&doc(Some(2.0), None)).unwrap();
        assert_eq!(limit(&set), Some(2.0));
        assert!(judges(&set));
        let text = serde_json::to_string(&set).unwrap();
        assert_eq!(StrategyConfig::from_json(&text).unwrap(), set);
        for bad in [0.0, -1.0] {
            let e = StrategyConfig::from_json(&doc(Some(bad), None)).unwrap_err();
            assert!(e.0.contains("max_oi_rise_240m"), "{}", e.0);
        }
        for bad in [f64::NAN, f64::INFINITY] {
            plain.entry.spike.as_mut().unwrap().max_oi_rise_240m = Some(bad);
            assert!(plain.validate().is_err());
        }
        let release = serde_json::json!({
            "max_index_discount": 0.05,
            "release": { "min_funding": -0.0005, "max_wait_hours": 24 }
        });
        let e = StrategyConfig::from_json(&doc(Some(2.0), Some(release))).unwrap_err();
        assert!(e.0.contains("max_oi_rise_240m"), "{}", e.0);
        for l in [None, Some(2.0)] {
            let c = StrategyConfig::from_json(&doc(l, Some(guard.clone()))).unwrap();
            assert_eq!(limit(&c), l);
            assert!(judges(&c));
        }
    }

    #[test]
    fn a_squeeze_guards_index_defaults_to_before_the_minute_and_is_written_only_when_set() {
        let guard = |v: serde_json::Value| serde_json::from_value::<SqueezeGuard>(v);
        let plain = guard(serde_json::json!({ "max_index_discount": 0.05 })).unwrap();
        assert_eq!(plain.index, SqueezeIndex::BeforeMinute);
        assert_eq!(
            serde_json::to_string(&plain).unwrap(),
            r#"{"max_index_discount":0.05,"min_oi_rise_30m":null}"#
        );
        let doc = serde_json::json!({
            "max_index_discount": 0.05, "index": "snapshot", "min_oi_rise_30m": 0.1
        });
        let set = guard(doc.clone()).unwrap();
        assert_eq!(set.index, SqueezeIndex::Snapshot);
        assert_eq!(serde_json::to_value(set).unwrap(), doc);
        assert!(guard(serde_json::json!({ "max_index_discount": 0.05, "index": "mark" })).is_err());
    }

    fn sessions(per_day: f64, hour_weights: Vec<f64>) -> Sessions {
        Sessions {
            per_day,
            hour_weights,
            seed: 7,
        }
    }

    fn count(s: &Sessions, days: i64, hours_utc: &[u8]) -> [u32; 24] {
        let mut n = [0; 24];
        for h in 0..days * 24 {
            if s.is_session(h * HOUR_MS + 5 * 60_000, hours_utc) {
                n[(h % 24) as usize] += 1;
            }
        }
        n
    }

    #[test]
    fn sessions_average_per_day_and_follow_weights() {
        let mut w = vec![0.0; 24];
        w[8] = 3.0;
        w[14] = 1.0;
        let days = 4000;
        let n = count(&sessions(0.8, w), days, &[]);
        assert_eq!(n.iter().sum::<u32>(), n[8] + n[14]);
        // p(8) = 0.6, p(14) = 0.2.
        assert!((n[8] as f64 / days as f64 - 0.6).abs() < 0.03, "{}", n[8]);
        assert!((n[14] as f64 / days as f64 - 0.2).abs() < 0.03, "{}", n[14]);
    }

    #[test]
    fn market_gates_with_impossible_bounds_are_rejected() {
        let with = |gate: serde_json::Value| {
            let v = serde_json::json!({
                "version": 1, "name": "t", "side": "short",
                "features": { "ret": { "kind": "return", "hours": 1 } },
                "universe": {},
                "score": { "terms": [ { "feature": "ret", "weight": 1.0 } ] },
                "entry": { "top_n": 1, "market_gates": [gate] },
                "ladder": { "initial": { "quote": 10.0 }, "max_legs": 1 },
                "exit": {},
                "risk": { "max_positions": 1 }
            });
            StrategyConfig::from_json(&v.to_string())
        };
        let sym = |s: &str, min: f64, max: f64| serde_json::json!({ "kind": "symbol", "symbol": s, "feature": "ret", "min": min, "max": max });
        let br = |min: f64, max: f64| serde_json::json!({ "kind": "breadth", "feature": "ret", "above": 0.0, "min_share": min, "max_share": max });
        assert!(with(sym("BTCUSDT", -0.1, 0.1)).is_ok());
        assert!(with(sym("BTCUSDT", 0.2, 0.1)).is_err());
        assert!(with(sym("", -0.1, 0.1)).is_err());
        assert!(with(br(0.1, 0.6)).is_ok());
        assert!(with(br(0.6, 0.1)).is_err());
        assert!(with(br(0.1, 1.5)).is_err());
        assert!(
            with(serde_json::json!({ "kind": "breadth", "feature": "nope", "above": 0.0 }))
                .is_err()
        );
    }

    #[test]
    fn sessions_respect_allowed_hours_and_saturate() {
        let n = count(&sessions(100.0, vec![]), 30, &[3, 9]);
        let expected: [u32; 24] = std::array::from_fn(|h| if h == 3 || h == 9 { 30 } else { 0 });
        assert_eq!(n, expected);
        assert_eq!(count(&sessions(0.0, vec![]), 30, &[]), [0; 24]);
    }

    #[test]
    fn sessions_are_a_function_of_seed_and_hour() {
        let a = sessions(2.0, vec![]);
        let b = Sessions {
            seed: 8,
            ..a.clone()
        };
        let draws = |s: &Sessions| count(s, 200, &[]);
        assert_eq!(draws(&a), draws(&a));
        assert_ne!(draws(&a), draws(&b));
        // Minutes inside one hour share its draw.
        for h in 0..500 {
            let t = h * HOUR_MS;
            assert_eq!(a.is_session(t, &[]), a.is_session(t + 59 * 60_000, &[]));
        }
    }
}
