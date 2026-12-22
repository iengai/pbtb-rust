//! Line 9 hard stop loss: a factual account/fill/candle capture per HSL scope,
//! evaluated by the engine's continuous replay (`HslV9Replay`), and the
//! resulting per symbol/side permission.
//!
//! Sources (passivbot v9.0.0): `live/hsl_runtime.py` (`enabled`, `_policies`,
//! `history_start_ms`, `capture`, `evaluate`), `live/hsl_inputs.py`
//! (`capture_fills`, `capture_candles`), `live/hsl_candles.py` (`Sources`),
//! `live/hsl_budget.py` (`BudgetObservations`), `live/hsl_continuity.py`
//! (`continuity_status_decoded`, `ScopeReplay`, `FactualReplays`),
//! `live/hsl_live.py` (`Wave.permission`, `matches`), `config/hsl.py`
//! (`require_live_runtime_support`, `require_live_balance_support`,
//! `minutes_to_ms_half_up`) and the HSL block of
//! `Passivbot._calculate_prepared_ideal_orders`.
//!
//! The runner reads every observation on the exchange clock, so the capture
//! runs without Python's synthetic clock offset and fact projectors. Markets
//! are linear (Bybit USDT perpetuals): every position is sent with
//! `inverse: false`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use passivbot_rust::hsl_prices::{HslCandleSource, HslPriceGrid};
use passivbot_rust::hsl_v9_live::HslV9Replay;
use serde_json::{json, Map, Value};

use super::bot_params::ConfigV9;
use super::emas::Candle;
use super::realized::bootstrap_horizon_minutes;

const PSIDES: [&str; 2] = ["long", "short"];
/// `hsl_budget.CURRENT_ORDER`.
const CURRENT_ORDER: i64 = i64::MAX;
/// `config/hsl.py` `FIELDS`.
const FIELDS: [&str; 7] = [
    "enabled",
    "scale_budget_with_excess_allowance",
    "drawdown_threshold_fraction",
    "drawdown_fraction_ema_span_minutes",
    "memory_ema_span_minutes",
    "panic_close_order_type",
    "cooldown_after_red_minutes",
];

fn get_path<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(v, |v, k| v.get(*k))
}

fn finite(v: Option<&Value>, field: &str) -> Result<f64> {
    v.and_then(Value::as_f64)
        .filter(|x| x.is_finite())
        .ok_or_else(|| anyhow!("{field} must be a finite number"))
}

fn flag(v: Option<&Value>, field: &str) -> Result<bool> {
    v.and_then(Value::as_bool)
        .ok_or_else(|| anyhow!("{field} must be a boolean"))
}

/// `minutes_to_ms_half_up`: `minutes * 60000` rounded half up.
pub fn minutes_to_ms_half_up(minutes: f64) -> i64 {
    let ms = minutes * 60_000.0;
    let whole = ms.trunc();
    whole as i64 + i64::from(ms - whole >= 0.5)
}

/// Native HSL signal mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Mode {
    Portfolio,
    Pside,
    Coin,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Portfolio => "portfolio",
            Mode::Pside => "pside",
            Mode::Coin => "coin",
        }
    }
}

/// `bot.portfolio.risk.hsl.scope` (default `coin`) as a native mode.
pub fn scope_mode(cfg: &ConfigV9) -> Result<Mode> {
    let raw = match get_path(cfg.portfolio(), &["risk", "hsl", "scope"]) {
        None => "coin".to_string(),
        Some(Value::String(s)) => s.trim().to_ascii_lowercase(),
        Some(_) => bail!("bot.portfolio.risk.hsl.scope must be coin, position_side or portfolio"),
    };
    match raw.as_str() {
        "coin" => Ok(Mode::Coin),
        "position_side" => Ok(Mode::Pside),
        "portfolio" => Ok(Mode::Portfolio),
        _ => bail!("bot.portfolio.risk.hsl.scope must be coin, position_side or portfolio"),
    }
}

/// One HSL scope: the whole account, one side, or one symbol/side.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Scope {
    pub mode: Mode,
    pub pside: Option<&'static str>,
    pub symbol: Option<String>,
}

impl Scope {
    /// `hsl_live.matches`.
    pub fn matches(&self, symbol: &str, pside: &str) -> bool {
        self.symbol.as_deref().is_none_or(|s| s == symbol) && self.pside.is_none_or(|p| p == pside)
    }
}

/// The resolved HSL policy of one scope (the `FIELDS` of its block).
#[derive(Debug, Clone, PartialEq)]
pub struct Policy {
    pub enabled: bool,
    pub scale_budget_with_excess_allowance: bool,
    pub drawdown_threshold_fraction: f64,
    pub drawdown_fraction_ema_span_minutes: f64,
    pub memory_ema_span_minutes: f64,
    pub panic_close_order_type: String,
    pub cooldown_after_red_minutes: f64,
}

impl Policy {
    fn from_block(block: &Map<String, Value>, path: &str) -> Result<Self> {
        let f = |k: &str| finite(block.get(k), &format!("{path}.{k}"));
        Ok(Self {
            enabled: flag(block.get("enabled"), &format!("{path}.enabled"))?,
            scale_budget_with_excess_allowance: flag(
                block.get("scale_budget_with_excess_allowance"),
                &format!("{path}.scale_budget_with_excess_allowance"),
            )?,
            drawdown_threshold_fraction: f("drawdown_threshold_fraction")?,
            drawdown_fraction_ema_span_minutes: f("drawdown_fraction_ema_span_minutes")?,
            memory_ema_span_minutes: f("memory_ema_span_minutes")?,
            panic_close_order_type: block
                .get("panic_close_order_type")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("{path}.panic_close_order_type must be a string"))?
                .to_string(),
            cooldown_after_red_minutes: f("cooldown_after_red_minutes")?,
        })
    }
}

fn block<'a>(v: Option<&'a Value>, path: &str) -> Result<&'a Map<String, Value>> {
    v.and_then(Value::as_object)
        .ok_or_else(|| anyhow!("{path} must be an object"))
}

fn portfolio_block(cfg: &ConfigV9) -> Result<&Map<String, Value>> {
    block(
        get_path(cfg.portfolio(), &["risk", "hsl"]),
        "bot.portfolio.risk.hsl",
    )
}

fn side_block(cfg: &ConfigV9, pside: &str) -> Result<Map<String, Value>> {
    let base = block(
        get_path(cfg.side(pside)?, &["risk", "hsl"]),
        &format!("bot.{pside}.risk.hsl"),
    )?;
    let mut out = Map::new();
    for k in FIELDS {
        let v = base
            .get(k)
            .ok_or_else(|| anyhow!("bot.{pside}.risk.hsl.{k} missing"))?;
        out.insert(k.into(), v.clone());
    }
    Ok(out)
}

fn override_hsl<'a>(patch: &'a Value, pside: &str) -> Option<&'a Map<String, Value>> {
    get_path(patch, &["bot", pside, "risk", "hsl"]).and_then(Value::as_object)
}

/// `hsl_runtime.enabled`: whether any configured scope, resolved coin
/// overrides included, can use HSL.
pub fn enabled(cfg: &ConfigV9) -> Result<bool> {
    let mode = scope_mode(cfg)?;
    if mode == Mode::Portfolio {
        return flag(
            portfolio_block(cfg)?.get("enabled"),
            "bot.portfolio.risk.hsl.enabled",
        );
    }
    for pside in PSIDES {
        if flag(
            side_block(cfg, pside)?.get("enabled"),
            &format!("bot.{pside}.risk.hsl.enabled"),
        )? {
            return Ok(true);
        }
        if mode == Mode::Coin
            && cfg.override_symbols().any(|s| {
                cfg.symbol_override(s)
                    .and_then(|p| override_hsl(p, pside))
                    .and_then(|h| h.get("enabled"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            })
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `require_live_runtime_support`: the longest enabled cooldown, refused when
/// it exceeds the bootstrap history cap.
pub fn live_runtime_support(cfg: &ConfigV9) -> Result<f64> {
    const CAP: &str = "live.startup.risk_bootstrap_max_lookback_minutes";
    let cap = finite(
        Some(cfg.live_value("risk_bootstrap_max_lookback_minutes")?),
        CAP,
    )?;
    if !(1.0..=129_600.0).contains(&cap) {
        bail!("{CAP} must be in [1.0, 129600.0] minutes");
    }
    let mode = scope_mode(cfg)?;
    let mut policies = Vec::new();
    if mode == Mode::Portfolio {
        policies.push((
            "bot.portfolio.risk.hsl".to_string(),
            portfolio_block(cfg)?.clone(),
        ));
    } else {
        let overrides = cfg
            .config()
            .get("coin_overrides")
            .and_then(Value::as_object);
        for pside in PSIDES {
            let base = block(
                get_path(cfg.side(pside)?, &["risk", "hsl"]),
                &format!("bot.{pside}.risk.hsl"),
            )?;
            policies.push((format!("bot.{pside}.risk.hsl"), base.clone()));
            if mode == Mode::Coin {
                for (coin, patch) in overrides.into_iter().flatten() {
                    if let Some(hsl) = override_hsl(patch, pside).filter(|h| !h.is_empty()) {
                        let mut merged = base.clone();
                        merged.extend(hsl.iter().map(|(k, v)| (k.clone(), v.clone())));
                        policies.push((
                            format!("coin_overrides.{coin}.bot.{pside}.risk.hsl"),
                            merged,
                        ));
                    }
                }
            }
        }
    }
    let mut required = 0.0f64;
    for (path, policy) in policies {
        if !flag(policy.get("enabled"), &format!("{path}.enabled"))? {
            continue;
        }
        let cooldown = finite(
            policy.get("cooldown_after_red_minutes"),
            &format!("{path}.cooldown_after_red_minutes"),
        )?;
        required = required.max(cooldown);
        if cooldown > cap {
            bail!(
                "{path}.cooldown_after_red_minutes exceeds {CAP}; live cannot reconstruct its full finite cooldown within this history cap"
            );
        }
    }
    Ok(required)
}

/// Start-time refusals of this runner: the configured scope must be one the
/// runner evaluates, and portfolio/position-side HSL does not take a balance
/// override (`require_live_balance_support`).
pub fn check_supported(cfg: &ConfigV9, supported: &[Mode]) -> Result<()> {
    if cfg
        .config()
        .get("live")
        .and_then(|l| l.get("hsl_engine"))
        .is_some()
    {
        bail!("live.hsl_engine is obsolete; migrate this config with passivbot tool migrate-config-v9 and re-backtest before use");
    }
    live_runtime_support(cfg)?;
    let mode = scope_mode(cfg)?;
    if enabled(cfg)? && !supported.contains(&mode) {
        bail!(
            "HSL {} scope is not supported by this runner",
            mode.as_str()
        );
    }
    if mode != Mode::Coin && enabled(cfg)? {
        let override_set = cfg
            .config()
            .get("live")
            .and_then(|l| l.get("account"))
            .and_then(|a| a.get("balance_override"))
            .is_some_and(|v| !v.is_null() && v != "");
        if override_set {
            bail!("enabled portfolio/position_side HSL does not support live.account.balance_override; remove the override, select coin mode, or disable HSL");
        }
    }
    Ok(())
}

/// `hsl_runtime.history_start_ms`.
pub fn history_start_ms(cfg: &ConfigV9, now_ms: i64) -> Result<i64> {
    let (horizon, _) = bootstrap_horizon_minutes(cfg)?;
    let minutes = horizon.max(live_runtime_support(cfg)?);
    Ok((now_ms - minutes_to_ms_half_up(minutes)).max(0))
}

/// `hsl_runtime._policies`: enabled scopes over `pairs` with their policy and
/// budget slots.
pub fn policies(
    cfg: &ConfigV9,
    pairs: &BTreeSet<(String, &'static str)>,
) -> Result<Vec<(Scope, Policy, u64)>> {
    let mode = scope_mode(cfg)?;
    let mut out = Vec::new();
    if mode == Mode::Portfolio {
        let policy = Policy::from_block(portfolio_block(cfg)?, "bot.portfolio.risk.hsl")?;
        if policy.enabled {
            out.push((
                Scope {
                    mode,
                    pside: None,
                    symbol: None,
                },
                policy,
                1,
            ));
        }
        return Ok(out);
    }
    for pside in PSIDES {
        let symbols: Vec<Option<String>> = if mode == Mode::Coin {
            pairs
                .iter()
                .filter(|(_, p)| *p == pside)
                .map(|(s, _)| Some(s.clone()))
                .collect()
        } else {
            vec![None]
        };
        for symbol in symbols {
            let mut merged = side_block(cfg, pside)?;
            let path = match &symbol {
                Some(s) => {
                    if let Some(o) = cfg.symbol_override(s).and_then(|p| override_hsl(p, pside)) {
                        merged.extend(o.iter().map(|(k, v)| (k.clone(), v.clone())));
                    }
                    format!("coin_overrides[{s}].bot.{pside}.risk.hsl")
                }
                None => format!("bot.{pside}.risk.hsl"),
            };
            let policy = Policy::from_block(&merged, &path)?;
            if policy.enabled {
                let slots = if mode == Mode::Coin {
                    u64::try_from(cfg.n_positions(pside)?).unwrap_or(0)
                } else {
                    1
                };
                out.push((
                    Scope {
                        mode,
                        pside: Some(pside),
                        symbol,
                    },
                    policy,
                    slots,
                ));
            }
        }
    }
    Ok(out)
}

/// How the fill ledger accounts a fill's PnL (`pnl_status` / `pnl_source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PnlState {
    /// Complete and authoritative (or authoritative after cycle reconciliation).
    Authoritative,
    /// Complete but estimated.
    Estimated,
    Pending,
    /// Any other completeness status.
    Unknown,
}

/// One fill-ledger row as `capture_fills` reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct LedgerFill {
    pub symbol: String,
    /// `long`, `short`, or anything else (unattributed).
    pub position_side: String,
    pub id: String,
    pub timestamp_ms: i64,
    /// `buy` / `sell`.
    pub side: String,
    /// Signed contract quantity.
    pub qty: f64,
    pub c_mult: f64,
    pub price: f64,
    pub pnl: f64,
    /// Signed fee impact (a paid fee is negative).
    pub fee_paid: f64,
    /// The row uses the ledger's current PnL accounting contract.
    pub current_contract: bool,
    pub pnl_state: PnlState,
    /// The fee is exact or converted at a known rate.
    pub fee_exact: bool,
    /// More than one exchange execution was merged into this row.
    pub aggregate: bool,
}

/// `hsl_inputs.Fill`.
#[derive(Debug, Clone, PartialEq)]
pub struct TapeFill {
    pub identity: String,
    pub timestamp: i64,
    pub delta: Option<f64>,
    pub price: Option<f64>,
    pub realized: Option<f64>,
    pub fee: Option<f64>,
}

impl TapeFill {
    fn payload(&self) -> Value {
        json!({
            "identity": self.identity,
            "timestamp": self.timestamp,
            "delta": self.delta,
            "price": self.price,
            "realized": self.realized,
            "fee": self.fee,
            "sequence": null,
            "revision": 0,
        })
    }
}

/// `hsl_inputs.PairFills`.
#[derive(Debug, Clone, PartialEq)]
pub struct PairFills {
    pub symbol: String,
    pub pside: &'static str,
    pub fills: Vec<TapeFill>,
    pub reasons: BTreeSet<String>,
}

/// `hsl_inputs.FillTape`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FillTape {
    pub pairs: Vec<PairFills>,
    pub reasons: BTreeSet<String>,
}

fn opt_finite(x: f64) -> Option<f64> {
    x.is_finite().then_some(x)
}

fn identified(s: &str) -> bool {
    !matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "" | "none" | "null" | "nan"
    )
}

/// `hsl_inputs.capture_fills`: the ledger's canonical fills per pair in native
/// contract quantities, with each defect disclosed instead of dropped.
pub fn capture_fills(events: &[LedgerFill], multipliers: &BTreeMap<String, f64>) -> FillTape {
    type Rows = (Vec<TapeFill>, BTreeSet<String>);
    let mut grouped: BTreeMap<(String, &'static str), Rows> = BTreeMap::new();
    let mut global = BTreeSet::new();
    for e in events {
        let pside = match e.position_side.as_str() {
            "long" => "long",
            "short" => "short",
            _ => {
                global.insert("unattributed_fill".to_string());
                continue;
            }
        };
        if !identified(&e.symbol) {
            global.insert("unattributed_fill".to_string());
            continue;
        }
        let (rows, reasons) = grouped.entry((e.symbol.clone(), pside)).or_default();
        if !identified(&e.id) || e.timestamp_ms <= 0 {
            reasons.insert("unidentified_or_undated_fill".into());
            continue;
        }
        if e.aggregate {
            reasons.insert("aggregate_fill_sequence_unavailable".into());
        }
        let mut quantity = opt_finite(e.qty);
        if !matches!(e.side.as_str(), "buy" | "sell")
            || quantity.is_none()
            || (e.side == "buy" && e.qty < 0.0)
            || (e.side == "sell" && e.qty > 0.0)
        {
            quantity = None;
            reasons.insert("invalid_fill_quantity".into());
        }
        let fill_mult = opt_finite(e.c_mult).filter(|m| *m > 0.0);
        let current_mult = multipliers
            .get(&e.symbol)
            .copied()
            .and_then(opt_finite)
            .filter(|m| *m > 0.0);
        let same = match (fill_mult, current_mult) {
            (Some(a), Some(b)) => (a - b).abs() <= 1e-12 * a.abs().max(b.abs()),
            _ => false,
        };
        if !same {
            quantity = None;
            reasons.insert("fill_contract_units_unavailable".into());
        }
        let mut price = opt_finite(e.price);
        if price.is_none_or(|p| p <= 0.0) {
            price = None;
            reasons.insert("invalid_fill_price".into());
        }
        let (mut realized, mut fee) = (opt_finite(e.pnl), opt_finite(e.fee_paid));
        if !e.current_contract {
            realized = None;
            fee = None;
            reasons.insert("fill_accounting_contract_unavailable".into());
        } else {
            match e.pnl_state {
                PnlState::Pending => {
                    realized = None;
                    reasons.insert("pending_realized_pnl".into());
                }
                PnlState::Unknown => {
                    realized = None;
                    reasons.insert("unknown_pnl_completeness".into());
                }
                PnlState::Estimated => {
                    reasons.insert("estimated_realized_pnl".into());
                }
                PnlState::Authoritative => {}
            }
            if realized.is_none() {
                reasons.insert("missing_realized_pnl".into());
            }
            if fee.is_none() {
                reasons.insert("missing_fill_fee".into());
            } else if !e.fee_exact {
                reasons.insert("estimated_fill_fee".into());
            }
        }
        rows.push(TapeFill {
            identity: e.id.clone(),
            timestamp: e.timestamp_ms,
            delta: quantity,
            price,
            realized,
            fee,
        });
    }
    FillTape {
        pairs: grouped
            .into_iter()
            .map(|((symbol, pside), (fills, reasons))| PairFills {
                symbol,
                pside,
                fills,
                reasons,
            })
            .collect(),
        reasons: global,
    }
}

/// One source candle: (start, minutes, open, high, low, close, available_at).
pub type CandleRow = (
    i64,
    i64,
    Option<f64>,
    Option<f64>,
    Option<f64>,
    Option<f64>,
    Option<i64>,
);

/// A minute-price grid, the last close with its time, and the reasons the
/// projection disclosed.
pub type Projection = (HslPriceGrid, Option<(f64, i64)>, Vec<String>);

/// `hsl_candles.Sources` of one symbol: the factual 1m/5m/15m/1h reads over
/// the history window, their capture reasons, and the resolutions whose read
/// failed (`candle_<stage>_unavailable:<timeframe>`).
pub struct CandleSources<'a> {
    pub has_candles: bool,
    pub reasons: BTreeSet<String>,
    /// The rows end too long before now to project: the symbol's open
    /// pairs are unavailable (`candle_source_incomplete`).
    pub incomplete: bool,
    rows: SourceRows<'a>,
}

enum SourceRows<'a> {
    Native(HslCandleSource),
    /// Finalized 1m closes, converted to the engine's 96-byte rows only for
    /// the projection: a held engine copy of a 90-day window costs ~12 MB per
    /// symbol, six times the borrowed closes.
    Minutes(&'a [MinuteClose]),
}

/// One finalized 1m candle as the HSL projection reads it: a 1m row
/// contributes its close only (`hsl_prices.minute_prices_from_candles` reads
/// open, high and low of coarser rows alone), at its float32 width.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MinuteClose {
    pub ts: u64,
    pub close: f32,
}

impl From<&Candle> for MinuteClose {
    fn from(c: &Candle) -> Self {
        Self {
            ts: c.ts,
            close: c.c,
        }
    }
}

impl<'a> CandleSources<'a> {
    pub fn new(rows: Vec<CandleRow>, reasons: BTreeSet<String>) -> Self {
        Self {
            has_candles: !rows.is_empty(),
            reasons,
            incomplete: false,
            rows: SourceRows::Native(HslCandleSource::new(rows)),
        }
    }

    /// Finalized 1m rows, each observed at its close.
    pub fn minutes(rows: &'a [MinuteClose]) -> Self {
        Self {
            has_candles: !rows.is_empty(),
            reasons: BTreeSet::new(),
            incomplete: false,
            rows: SourceRows::Minutes(rows),
        }
    }

    /// The held 1m rows of a symbol whose fetch failed
    /// (`candle_fetch_unavailable:1m`); `current` when they reach close
    /// enough to now to be projected.
    pub fn minutes_failed(rows: &'a [MinuteClose], current: bool) -> Self {
        Self {
            reasons: BTreeSet::from(["candle_fetch_unavailable:1m".to_string()]),
            incomplete: !current,
            ..Self::minutes(rows)
        }
    }

    /// The engine's minute-price projection of these candles over
    /// `[start, end]`.
    pub fn project(&self, start: i64, end: i64) -> Result<Projection, String> {
        match &self.rows {
            SourceRows::Native(native) => native.project_native(start, end, 0),
            SourceRows::Minutes(rows) => {
                let rows = rows.iter().map(minute_row).collect();
                HslCandleSource::new(rows).project_native(start, end, 0)
            }
        }
    }
}

fn minute_row(c: &MinuteClose) -> CandleRow {
    let ts = c.ts as i64;
    let close = Some(f64::from(c.close)).filter(|x| x.is_finite());
    (ts, 1, None, None, None, close, Some(ts + 60_000))
}

/// `hsl_inputs.capture_candles` for one resolution: rows `(ts, o, h, l, c)`
/// read at `observed_at`; a missing component stays missing and is disclosed.
pub fn capture_candles(
    rows: &[(i64, f64, f64, f64, f64)],
    minutes: i64,
    observed_at: i64,
    out: &mut Vec<CandleRow>,
    reasons: &mut BTreeSet<String>,
) -> Result<()> {
    if ![1, 5, 15, 60].contains(&minutes) {
        bail!("unsupported HSL candle resolution");
    }
    if observed_at < 0 {
        bail!("invalid HSL candle capture time");
    }
    for &(ts, o, h, l, c) in rows {
        let values = [o, h, l, c].map(opt_finite);
        if values.iter().any(Option::is_none) {
            reasons.insert("missing_candle_component".into());
        }
        out.push((
            ts,
            minutes,
            values[0],
            values[1],
            values[2],
            values[3],
            Some(observed_at),
        ));
    }
    Ok(())
}

/// A current quote (`MarketSnapshot`): last price and its fetch time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quote {
    pub last: f64,
    pub fetched_ms: i64,
    /// `MarketSnapshot.is_valid()`.
    pub valid: bool,
}

/// `hsl_budget.BudgetObservations`: per scope, the observed budget components
/// with their source clocks.
#[derive(Debug, Default)]
pub struct BudgetObservations {
    scopes: BTreeMap<Scope, Vec<Value>>,
    policies: BTreeMap<Scope, (Value, i64)>,
    captured: BTreeMap<Scope, i64>,
}

fn fact_key(v: &Value) -> (i64, i64) {
    (
        v["timestamp"].as_i64().unwrap_or_default(),
        v["order"].as_i64().unwrap_or_default(),
    )
}

impl BudgetObservations {
    pub fn retain_scopes(&mut self, scopes: &BTreeSet<Scope>) {
        self.scopes.retain(|k, _| scopes.contains(k));
        self.policies.retain(|k, _| scopes.contains(k));
        self.captured.retain(|k, _| scopes.contains(k));
    }

    #[allow(clippy::too_many_arguments)]
    pub fn capture_rows(
        &mut self,
        scope: &Scope,
        start: i64,
        now: i64,
        balance: f64,
        slots: u64,
        scale: bool,
        exposure: &Value,
        balance_at: i64,
    ) -> Result<Vec<Value>> {
        if !(0..=now).contains(&balance_at) {
            bail!("invalid HSL balance source clock");
        }
        if now < *self.captured.get(scope).unwrap_or(&now) {
            bail!("HSL budget capture clock moved backwards");
        }
        self.captured.insert(scope.clone(), now);
        let policy = json!({
            "slots": slots,
            "scale_budget_with_excess_allowance": scale,
            "exposure_budget": exposure,
        });
        if self.policies.get(scope).is_none_or(|(p, _)| *p != policy) {
            self.policies.insert(scope.clone(), (policy.clone(), now));
        }
        let policy_at = self.policies[scope].1;
        let source_at = balance_at.max(policy_at);
        let history = self.scopes.entry(scope.clone()).or_default();
        let row = |at: Option<i64>, order: i64, estimated: bool, balance: f64, policy: &Value| {
            let mut m = Map::new();
            m.insert("timestamp".into(), json!(at.unwrap_or(start)));
            if at.is_some() {
                m.insert("observed_at".into(), json!(now));
            }
            m.insert("order".into(), json!(order));
            m.insert("estimated".into(), json!(estimated));
            m.insert("balance".into(), json!(balance));
            for k in [
                "slots",
                "scale_budget_with_excess_allowance",
                "exposure_budget",
            ] {
                m.insert(k.into(), policy[k].clone());
            }
            Value::Object(m)
        };
        if history.is_empty() {
            history.push(row(None, -1, true, balance, &policy));
        }
        let record = |history: &mut Vec<Value>, current: Value| {
            let key = fact_key(&current);
            let index = history.partition_point(|f| fact_key(f) < key);
            if index < history.len() && fact_key(&history[index]) == key {
                history[index] = current;
            } else {
                history.insert(index, current);
            }
        };
        if balance_at < policy_at {
            let prior = history
                .iter()
                .rev()
                .find(|f| {
                    f["estimated"] == json!(false)
                        && f["timestamp"].as_i64().unwrap_or(i64::MAX) <= balance_at
                })
                .cloned();
            if let Some(prior) = prior {
                if prior["balance"].as_f64() != Some(balance) {
                    record(
                        history,
                        row(Some(balance_at), CURRENT_ORDER, false, balance, &prior),
                    );
                }
            }
        }
        let latest = history.last().cloned().unwrap_or(Value::Null);
        let changed = latest["estimated"] == json!(true)
            || latest["balance"].as_f64() != Some(balance)
            || [
                "slots",
                "scale_budget_with_excess_allowance",
                "exposure_budget",
            ]
            .iter()
            .any(|k| latest[*k] != policy[*k]);
        if changed {
            record(
                history,
                row(Some(source_at), CURRENT_ORDER, false, balance, &policy),
            );
        }
        let left = history
            .partition_point(|f| f["timestamp"].as_i64().unwrap_or_default() <= start)
            .saturating_sub(1);
        if left > 0 {
            history.drain(..left);
        }
        Ok(history.clone())
    }
}

/// `hsl_continuity.continuity_status_decoded`: the native continuity envelope,
/// returning `(initialized, bootstrap origin)`.
pub fn continuity_status(output: &Value, now: i64) -> Result<(bool, Option<i64>)> {
    let status = output
        .get("continuity")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow!("invalid HSL continuity initialization status"))?;
    let initialized = status
        .get("initialized")
        .and_then(Value::as_bool)
        .ok_or_else(|| anyhow!("invalid HSL continuity initialization status"))?;
    if status
        .get("retention_horizon_ms")
        .and_then(Value::as_i64)
        .is_none_or(|h| h < 60_000)
    {
        bail!("invalid HSL continuity retention horizon");
    }
    const RECONSTRUCTIONS: [&str; 7] = [
        "not_initialized",
        "bounded_bootstrap",
        "policy_changed_beyond_retained_support",
        "request_before_retained_support",
        "position_correction_before_retained_support",
        "budget_correction_before_retained_support",
        "unavailable_prefix_reconstruction",
    ];
    if !status
        .get("reconstruction")
        .and_then(Value::as_str)
        .is_some_and(|r| RECONSTRUCTIONS.contains(&r))
    {
        bail!("invalid HSL continuity reconstruction status");
    }
    let keys = [
        "bootstrap_origin_ms",
        "bootstrap_observed_ms",
        "retained_from_ms",
    ];
    if initialized {
        let mut vals = [0i64; 3];
        for (i, k) in keys.iter().enumerate() {
            vals[i] = status
                .get(*k)
                .and_then(Value::as_i64)
                .filter(|v| (0..=now).contains(v))
                .ok_or_else(|| anyhow!("invalid HSL continuity source clocks"))?;
        }
        let [origin, observed, retained] = vals;
        let boundary = status.get("boundary_at_ms").unwrap_or(&Value::Null);
        let ok = origin <= observed
            && observed <= now
            && retained >= origin
            && match boundary {
                Value::Null => retained == origin,
                b => b
                    .as_i64()
                    .is_some_and(|b| observed <= b && b < now && retained == b + 1),
            };
        if !ok {
            bail!("incoherent HSL continuity boundary");
        }
        Ok((true, Some(origin)))
    } else {
        if keys
            .iter()
            .chain(["boundary_at_ms"].iter())
            .any(|k| status.get(*k).is_some_and(|v| !v.is_null()))
        {
            bail!("uninitialized HSL continuity has retained history");
        }
        Ok((false, None))
    }
}

type Grids = Vec<Arc<HslPriceGrid>>;

fn same_grids(a: &Grids, b: &Grids) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| Arc::ptr_eq(x, y))
}

/// `hsl_continuity.ScopeReplay`: one native replay with its transactional
/// initializer (the capture that created the scope).
pub struct ScopeReplay {
    native: HslV9Replay,
    pending: Option<(String, Grids)>,
    initialized: bool,
    /// `BootstrapAnchor.origin_ms`.
    pub origin_ms: i64,
    pub last_seen_ms: i64,
    pub horizon_ms: i64,
    /// Capture clock that created this owner.
    created_ms: i64,
}

impl ScopeReplay {
    fn new(metadata: &str, grids: &Grids, start: i64, now: i64, cooldown_ms: i64) -> Self {
        Self {
            native: HslV9Replay::new(),
            pending: Some((metadata.to_string(), grids.clone())),
            initialized: false,
            origin_ms: start,
            last_seen_ms: now,
            horizon_ms: (now - start).max(cooldown_ms).max(60_000),
            created_ms: now,
        }
    }

    fn evaluate_native(&mut self, metadata: &str, grids: &Grids, now: i64) -> Result<Value> {
        let refs: Vec<&HslPriceGrid> = grids.iter().map(|g| &**g).collect();
        let text = self
            .native
            .evaluate_grids_json(metadata, &refs)
            .map_err(|e| anyhow!("HSL native evaluation failed: {e}"))?;
        // Correctly rounded, as Python's `json.loads` reads it (D8).
        let decoded = crate::jsonexact::parse_exact(&text)?;
        let (initialized, origin) = continuity_status(&decoded, now)?;
        self.initialized = initialized;
        if let Some(origin) = origin {
            self.origin_ms = origin;
        }
        Ok(decoded)
    }

    /// `ScopeReplay.evaluate_decoded_grids`.
    pub fn evaluate(&mut self, metadata: &str, grids: &Grids, now: i64) -> Result<Value> {
        if !self.initialized {
            let (init_meta, init_grids) = self
                .pending
                .take()
                .unwrap_or_else(|| (metadata.to_string(), grids.clone()));
            let current = init_meta == metadata && same_grids(&init_grids, grids);
            let init_now = if current {
                now
            } else {
                snapshot_now(&init_meta)?
            };
            let output = match self.evaluate_native(&init_meta, &init_grids, init_now) {
                Ok(o) => o,
                Err(e) => {
                    self.pending = Some((init_meta, init_grids));
                    return Err(e);
                }
            };
            if current {
                return Ok(output);
            }
        }
        if !self.initialized {
            self.pending = Some((metadata.to_string(), grids.clone()));
        }
        let output = self.evaluate_native(metadata, grids, now)?;
        self.pending = None;
        Ok(output)
    }
}

fn snapshot_now(metadata: &str) -> Result<i64> {
    let v: Value = serde_json::from_str(metadata)?;
    v["snapshot"]["now"]
        .as_i64()
        .ok_or_else(|| anyhow!("HSL metadata has no snapshot.now"))
}

/// `hsl_continuity.FactualReplays`: the bounded set of live scope owners.
#[derive(Default)]
pub struct FactualReplays {
    scopes: BTreeMap<Scope, ScopeReplay>,
}

impl FactualReplays {
    /// Drop owners dormant past their horizon; returns the retained scopes.
    pub fn prune(&mut self, now: i64) -> BTreeSet<Scope> {
        self.scopes
            .retain(|_, r| now - r.last_seen_ms <= r.horizon_ms);
        self.scopes.keys().cloned().collect()
    }

    fn scope_from_capture(
        &mut self,
        key: &Scope,
        metadata: &str,
        grids: &Grids,
        start: i64,
        now: i64,
        cooldown_ms: i64,
    ) {
        let replay = self
            .scopes
            .entry(key.clone())
            .or_insert_with(|| ScopeReplay::new(metadata, grids, start, now, cooldown_ms));
        replay.last_seen_ms = now;
        replay.horizon_ms = (now - start).max(cooldown_ms).max(60_000);
    }

    pub fn get_mut(&mut self, key: &Scope) -> Option<&mut ScopeReplay> {
        self.scopes.get_mut(key)
    }

    fn remove(&mut self, key: &Scope) {
        self.scopes.remove(key);
    }

    /// The native replays' `cache_info` counters summed over every scope
    /// (retained events, prices, positions, budgets...), for the heartbeat.
    pub fn cache_totals(&self) -> BTreeMap<String, usize> {
        let mut totals = BTreeMap::new();
        for replay in self.scopes.values() {
            for (k, v) in replay.native.cache_info() {
                *totals.entry(k).or_insert(0) += v;
            }
        }
        totals
    }

    pub fn len(&self) -> usize {
        self.scopes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.scopes.is_empty()
    }
}

/// Every fact one capture reads, on the exchange clock.
pub struct CaptureInput<'a> {
    pub now_ms: i64,
    pub max_current_age_ms: i64,
    pub balance: f64,
    pub balance_observed_ms: i64,
    /// A balance refresh is pending confirmation.
    pub balance_invalidated: bool,
    /// Nonzero positions: (symbol, side) -> (size, entry price).
    pub positions: &'a BTreeMap<(String, &'static str), (f64, f64)>,
    pub positions_observed_ms: i64,
    pub positions_revision: u64,
    pub positions_invalidated: bool,
    /// (symbol, side) of every open order.
    pub open_order_pairs: &'a BTreeSet<(String, &'static str)>,
    /// Eligible symbols per side (`approved_coins_minus_ignored_coins`).
    pub eligible: &'a [BTreeSet<String>; 2],
    /// Ledger rows from the history start on.
    pub fills: &'a [LedgerFill],
    /// The remote fetch interval that produced `fills`, when known.
    pub fill_interval: Option<(i64, i64)>,
    pub quotes: &'a BTreeMap<String, Quote>,
    pub sources: &'a BTreeMap<String, CandleSources<'a>>,
    pub c_mults: &'a BTreeMap<String, f64>,
    pub qty_steps: &'a BTreeMap<String, f64>,
    /// Restrict the capture to the scopes covering one symbol/side.
    pub target: Option<(&'a str, &'static str)>,
}

/// A scope whose current facts are not usable.
#[derive(Debug, Clone, PartialEq)]
pub struct Unavailable {
    pub scope: Scope,
    pub reason: String,
}

/// One scope ready for native evaluation.
pub struct Request {
    pub scope: Scope,
    pub metadata: String,
    pub execution_type: String,
    pub reasons: BTreeSet<String>,
    pub grids: Grids,
    now_ms: i64,
    slots: u64,
    exposed: bool,
    drawdown_threshold_fraction: f64,
    cooldown_ms: i64,
}

/// A scope's evaluated permission.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub scope: Scope,
    pub drawdown_threshold_fraction: f64,
    /// `normal`, `panic`, `halted`, or `None` for an inactive coin scope.
    pub action: Option<String>,
    pub execution_type: String,
    pub output: Value,
    pub reasons: BTreeSet<String>,
}

/// Native HSL state carried across cycles.
pub struct HslState {
    pub replays: FactualReplays,
    pub budgets: BudgetObservations,
    /// Owner age that makes a scope rebuildable ([`RECYCLE_AFTER_MS`]).
    pub recycle_after_ms: i64,
}

impl Default for HslState {
    fn default() -> Self {
        Self {
            replays: FactualReplays::default(),
            budgets: BudgetObservations::default(),
            recycle_after_ms: RECYCLE_AFTER_MS,
        }
    }
}

fn is_finite_num(v: f64, positive: bool) -> bool {
    v.is_finite() && (!positive || v > 0.0)
}

impl HslState {
    /// `hsl_runtime.capture`.
    pub fn capture(
        &mut self,
        cfg: &ConfigV9,
        input: &CaptureInput,
    ) -> Result<(Vec<Request>, Vec<Unavailable>)> {
        let now = input.now_ms;
        let max_age = input.max_current_age_ms;
        if max_age < 0 {
            bail!("invalid HSL capture clock");
        }
        let retained = self.replays.prune(now);
        self.budgets.retain_scopes(&retained);
        if !enabled(cfg)? {
            return Ok((Vec::new(), Vec::new()));
        }
        let start = history_start_ms(cfg, now)?;
        let (_, truncated) = bootstrap_horizon_minutes(cfg)?;
        let balance = input.balance;
        let tape = capture_fills(input.fills, input.c_mults);
        let by_pair: BTreeMap<(&str, &str), &PairFills> = tape
            .pairs
            .iter()
            .map(|p| ((p.symbol.as_str(), p.pside), p))
            .collect();
        let mut relevant: BTreeSet<(String, &'static str)> = tape
            .pairs
            .iter()
            .filter(|p| p.fills.iter().any(|f| (start..=now).contains(&f.timestamp)))
            .map(|p| (p.symbol.clone(), p.pside))
            .collect();
        relevant.extend(
            input
                .positions
                .iter()
                .filter(|(_, (size, _))| *size != 0.0)
                .map(|(k, _)| k.clone()),
        );
        relevant.extend(input.open_order_pairs.iter().cloned());
        let mut global: BTreeSet<String> = tape.reasons.clone();
        if truncated {
            global.insert("bootstrap_target_truncated".into());
        }
        if input.fill_interval.is_none() {
            global.insert("fill_capture_unknown".into());
        }
        if tape
            .pairs
            .iter()
            .any(|p| p.fills.iter().any(|f| f.timestamp > now))
        {
            global.insert("future_fill_outside_evaluation".into());
        }
        if scope_mode(cfg)? == Mode::Coin {
            for (i, pside) in PSIDES.iter().enumerate() {
                relevant.extend(input.eligible[i].iter().map(|s| (s.clone(), *pside)));
            }
        }
        let policies: Vec<_> = policies(cfg, &relevant)?
            .into_iter()
            .filter(|(scope, _, _)| {
                input
                    .target
                    .is_none_or(|(sym, side)| scope.matches(sym, side))
            })
            .collect();
        let fresh = |ts: i64| ts > 0 && (0..=max_age).contains(&(now - ts));
        let problem = if input.balance_invalidated
            || !balance.is_finite()
            || !fresh(input.balance_observed_ms)
        {
            Some("current_balance_unavailable")
        } else if input.positions_invalidated || !fresh(input.positions_observed_ms) {
            Some("current_positions_unavailable")
        } else {
            None
        };
        if let Some(problem) = problem {
            return Ok((
                Vec::new(),
                policies
                    .into_iter()
                    .map(|(scope, _, _)| Unavailable {
                        scope,
                        reason: problem.into(),
                    })
                    .collect(),
            ));
        }
        for at in [input.balance_observed_ms, input.positions_observed_ms] {
            if !(at > 0 && at <= now) {
                bail!("invalid projected HSL account clock");
            }
        }
        let balance_at = input.balance_observed_ms;
        let position_at = input.positions_observed_ms;
        let (fill_start, fill_end) = match input.fill_interval {
            Some((a, b)) => {
                if a <= 0 || a > now || b <= 0 || b > now {
                    bail!("invalid observed fill capture interval");
                }
                if a > b {
                    bail!("reversed observed fill capture interval");
                }
                (Some(a), Some(b))
            }
            None => (None, None),
        };

        let scoped_keys: Vec<Vec<(String, &'static str)>> = policies
            .iter()
            .map(|(scope, _, _)| {
                relevant
                    .iter()
                    .filter(|(sym, side)| scope.matches(sym, side))
                    .cloned()
                    .collect()
            })
            .collect();

        let mut pairs: BTreeMap<(String, &'static str), Value> = BTreeMap::new();
        let mut pair_problems: BTreeMap<(String, &'static str), &'static str> = BTreeMap::new();
        let mut pair_reasons: BTreeMap<(String, &'static str), BTreeSet<String>> = BTreeMap::new();
        let mut empty_flat: BTreeSet<(String, &'static str)> = BTreeSet::new();
        let mut flat_coins: BTreeMap<Scope, Value> = BTreeMap::new();
        type Projection = (Arc<HslPriceGrid>, Option<(f64, i64)>, Vec<String>);
        let mut projected: BTreeMap<String, Projection> = BTreeMap::new();
        let empty_reasons = BTreeSet::new();
        for ((scope, _, _), keys) in policies.iter().zip(&scoped_keys) {
            for key in keys {
                if pairs.contains_key(key)
                    || pair_problems.contains_key(key)
                    || empty_flat.contains(key)
                {
                    continue;
                }
                let (symbol, side) = (key.0.as_str(), key.1);
                let (size, basis) = input.positions.get(key).copied().unwrap_or((0.0, 0.0));
                if !size.is_finite()
                    || (size != 0.0 && !is_finite_num(basis, true))
                    || (side == "long" && size < 0.0)
                    || (side == "short" && size > 0.0)
                {
                    pair_problems.insert(key.clone(), "current_position_unavailable");
                    continue;
                }
                let history = by_pair.get(&(symbol, side)).copied();
                let quote = input.quotes.get(symbol);
                let source = input.sources.get(symbol);
                let source_reasons = source.map_or(&empty_reasons, |s| &s.reasons);
                if size == 0.0
                    && quote.is_none()
                    && source.is_none_or(|s| !s.has_candles)
                    && history.is_none_or(|h| h.fills.is_empty())
                {
                    empty_flat.insert(key.clone());
                    if scope.mode == Mode::Coin {
                        flat_coins.insert(
                            scope.clone(),
                            json!({
                                "symbol": symbol,
                                "pside": side,
                                "position_at": position_at,
                                "fills_at": fill_end,
                                "history_start": start,
                            }),
                        );
                    }
                    let mut reasons = global.clone();
                    reasons.extend(source_reasons.iter().cloned());
                    if let Some(h) = history {
                        reasons.extend(h.reasons.iter().cloned());
                    }
                    match input.fill_interval {
                        None => {
                            reasons.insert("fill_capture_unknown".into());
                        }
                        Some((_, completed)) if completed != input.positions_observed_ms => {
                            reasons.insert("snapshot_skew".into());
                        }
                        Some(_) => {}
                    }
                    pair_reasons.insert(key.clone(), reasons);
                    continue;
                }
                let Some(multiplier) = input
                    .c_mults
                    .get(symbol)
                    .copied()
                    .filter(|m| is_finite_num(*m, true))
                else {
                    pair_problems.insert(key.clone(), "current_contract_metadata_unavailable");
                    continue;
                };
                // A flat pair's PnL stops at its last fill, so only an open
                // position turns a forward-filled stale close into drawdown.
                if size != 0.0 && source.is_some_and(|s| s.incomplete) {
                    pair_problems.insert(key.clone(), "candle_source_incomplete");
                    continue;
                }
                if !projected.contains_key(symbol) {
                    let (grid, last, reasons) = match source {
                        Some(s) => s.project(start, now),
                        None => HslCandleSource::new(Vec::new()).project_native(start, now, 0),
                    }
                    .map_err(|e| anyhow!("HSL price projection failed for {symbol}: {e}"))?;
                    projected.insert(symbol.to_string(), (Arc::new(grid), last, reasons));
                }
                let (_, last_price, price_reasons) = &projected[symbol];
                let flat_fill_price = history.and_then(|h| {
                    h.fills
                        .iter()
                        .filter(|f| (start..=now).contains(&f.timestamp))
                        .filter_map(|f| {
                            f.price
                                .filter(|p| is_finite_num(*p, true))
                                .map(|p| (f.timestamp, p))
                        })
                        .max_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)))
                });
                let quote_valid =
                    quote.is_some_and(|q| q.valid && 0 < q.fetched_ms && q.fetched_ms <= now);
                let (mark, mark_at, flat_price_reason) =
                    if quote_valid && (size == 0.0 || fresh(quote.map_or(0, |q| q.fetched_ms))) {
                        let q = quote.copied().unwrap_or(Quote {
                            last: f64::NAN,
                            fetched_ms: 0,
                            valid: false,
                        });
                        if size != 0.0 && !(0..=max_age).contains(&(now - q.fetched_ms)) {
                            pair_problems.insert(key.clone(), "current_mark_unavailable");
                            continue;
                        }
                        (q.last, q.fetched_ms, None)
                    } else if size == 0.0 && last_price.is_some() {
                        let (close, at) = last_price.unwrap_or_default();
                        (close, at, Some("flat_historical_close"))
                    } else if size == 0.0 && flat_fill_price.is_some() {
                        let (at, price) = flat_fill_price.unwrap_or_default();
                        (price, at, Some("flat_historical_fill_price"))
                    } else {
                        pair_problems.insert(key.clone(), "current_mark_unavailable");
                        continue;
                    };
                let mut reasons = global.clone();
                reasons.extend(price_reasons.iter().cloned());
                if let Some(r) = flat_price_reason {
                    reasons.insert(r.into());
                }
                if let Some(h) = history {
                    reasons.extend(h.reasons.iter().cloned());
                }
                reasons.extend(source_reasons.iter().cloned());
                pair_reasons.insert(key.clone(), reasons);
                pairs.insert(
                    key.clone(),
                    json!({
                        "symbol": symbol,
                        "position": {
                            "size": size,
                            "basis": if size != 0.0 { basis } else { 0.0 },
                            "mark": mark,
                            "multiplier": multiplier,
                            "inverse": false,
                            "pside": side,
                            "quantity_step": input.qty_steps.get(symbol),
                        },
                        "position_at": position_at,
                        "mark_at": mark_at,
                        "fills_started_at": fill_start,
                        "fills_at": fill_end,
                        "prices_at": now,
                        "prices": {},
                        "fills": history.map_or(Vec::new(), |h| h.fills.iter().map(TapeFill::payload).collect()),
                        "revisions": [input.positions_revision, 0, 0, 0],
                        "fills_position_anchor": null,
                    }),
                );
            }
        }

        let mut requests = Vec::new();
        let mut unavailable = Vec::new();
        for ((scope, policy, slots), keys) in policies.iter().zip(&scoped_keys) {
            let problems: BTreeSet<&str> = keys
                .iter()
                .filter_map(|k| pair_problems.get(k).copied())
                .collect();
            if !problems.is_empty() {
                unavailable.push(Unavailable {
                    scope: scope.clone(),
                    reason: problems.into_iter().collect::<Vec<_>>().join(","),
                });
                continue;
            }
            let scope_pairs: Vec<&Value> = keys.iter().filter_map(|k| pairs.get(k)).collect();
            let mut snapshot = json!({
                "now": now,
                "start": start,
                "balance": balance,
                "balance_at": balance_at,
                "config_at": now,
                "max_current_age_ms": max_age,
                "mode": scope.mode.as_str(),
                "pside": scope.pside,
                "symbol": scope.symbol,
                "pairs": scope_pairs,
            });
            if let Some(flat) = flat_coins.get(scope) {
                snapshot["flat_coin"] = flat.clone();
            }
            let cooldown_ms = minutes_to_ms_half_up(policy.cooldown_after_red_minutes);
            let exposure = if policy.scale_budget_with_excess_allowance {
                exposure_budget(cfg, scope)?
            } else {
                Value::Null
            };
            let budget_rows = self.budgets.capture_rows(
                scope,
                start,
                now,
                balance,
                *slots,
                policy.scale_budget_with_excess_allowance,
                &exposure,
                balance_at,
            )?;
            let invalidated: Vec<&str> = keys
                .iter()
                .filter(|k| pairs.contains_key(*k))
                .map(|k| k.0.as_str())
                .filter(|s| {
                    projected[*s]
                        .2
                        .iter()
                        .any(|r| r == "candle_conflict" || r == "unusable_historical_candle")
                })
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let mut reasons = global.clone();
            if scope.mode != Mode::Coin {
                for pair in &tape.pairs {
                    if scope.pside.is_none_or(|p| p == pair.pside) {
                        reasons.extend(pair.reasons.iter().cloned());
                    }
                }
            }
            for k in keys {
                if let Some(r) = pair_reasons.get(k) {
                    reasons.extend(r.iter().cloned());
                }
            }
            let payload = json!({
                "snapshot": snapshot,
                "slots": slots,
                "memory_ema_span_minutes": policy.memory_ema_span_minutes,
                "drawdown_fraction_ema_span_minutes": policy.drawdown_fraction_ema_span_minutes,
                "drawdown_threshold_fraction": policy.drawdown_threshold_fraction,
                "cooldown_ms": cooldown_ms,
                "scale_budget_with_excess_allowance": policy.scale_budget_with_excess_allowance,
                "exposure_budget": exposure,
                "budget_observations": budget_rows,
                "invalidated_price_symbols": invalidated,
            });
            // Written as passivbot's `json.dumps` writes it (digits and
            // int/float spelling), the text the engine parses in Python (D31).
            let metadata = crate::pyjson::dumps(&payload)?;
            let grids: Grids = keys
                .iter()
                .filter(|k| pairs.contains_key(*k))
                .map(|k| projected[&k.0].0.clone())
                .collect();
            self.replays
                .scope_from_capture(scope, &metadata, &grids, start, now, cooldown_ms);
            let exposed = scope_pairs
                .iter()
                .any(|p| p["position"]["size"].as_f64().is_some_and(|s| s != 0.0));
            requests.push(Request {
                scope: scope.clone(),
                metadata,
                execution_type: policy.panic_close_order_type.clone(),
                reasons,
                grids,
                now_ms: now,
                slots: *slots,
                exposed,
                drawdown_threshold_fraction: policy.drawdown_threshold_fraction,
                cooldown_ms,
            });
        }
        Ok((requests, unavailable))
    }

    /// `hsl_runtime.evaluate`: the whole batch, or an error and no decision.
    pub fn evaluate(&mut self, requests: &[Request]) -> Result<(Vec<Decision>, Vec<Unavailable>)> {
        let mut decisions = Vec::new();
        let mut unavailable = Vec::new();
        let mut recycled = BTreeSet::new();
        for request in requests {
            let replay = self
                .replays
                .get_mut(&request.scope)
                .ok_or_else(|| anyhow!("HSL scope has no replay owner"))?;
            let output = replay
                .evaluate(&request.metadata, &request.grids, request.now_ms)
                .context("invalid HSL native evaluation")?;
            let origin_ms = replay.origin_ms;
            let age_ms = request.now_ms - replay.created_ms;
            match check_output(request, &output, origin_ms)
                .context("invalid HSL native evaluation")?
            {
                Checked::Unavailable(reason) => unavailable.push(Unavailable {
                    scope: request.scope.clone(),
                    reason,
                }),
                Checked::Decision(action, native_reasons) => {
                    if age_ms >= self.recycle_after_ms && recyclable(request, &action, &output) {
                        recycled.insert(request.scope.clone());
                    }
                    let mut reasons = request.reasons.clone();
                    reasons.extend(native_reasons);
                    decisions.push(Decision {
                        scope: request.scope.clone(),
                        drawdown_threshold_fraction: request.drawdown_threshold_fraction,
                        action,
                        execution_type: request.execution_type.clone(),
                        output,
                        reasons,
                    });
                }
            }
        }
        if !recycled.is_empty() {
            tracing::info!(scopes = ?recycled, "[hsl] rebuilding scope owners");
            for scope in &recycled {
                self.replays.remove(scope);
            }
            let kept = self.replays.scopes.keys().cloned().collect();
            self.budgets.retain_scopes(&kept);
        }
        Ok((decisions, unavailable))
    }
}

/// Age after which a scope owner is rebuilt from the exchange history.
///
/// The native replay keeps one account observation per pair per evaluation
/// and replays all of them on every call until its ledger spans twice the
/// acquisition horizon (180 days for a 90-day window), so its memory and its
/// per-call cost grow with the cycle count (D42). Dropping an owner is the
/// path a scope takes when it goes dormant past its horizon: the next capture
/// creates a new owner whose initializer the native replay bootstraps from
/// the retained fills and prices, as after a process restart. On a real
/// account the raw balance (valued in USD) changes nearly every cycle, so
/// each scope also adds a budget observation per cycle (~9.5 MB/h over 17
/// scopes); six hours bounds that below the line's task memory (D47).
pub const RECYCLE_AFTER_MS: i64 = 6 * 3_600_000;

/// A scope is rebuilt only while `normal` and outside any cooldown, so no
/// panic, halt or cooldown deadline is carried across the rebuild. A held
/// scope is rebuilt only while both drawdown signals stay below half its
/// threshold: the rebuilt owner re-derives them from fills and prices rather
/// than from the account observations, as a restart with a position does,
/// and the margin keeps that from moving the scope across its threshold.
fn recyclable(request: &Request, action: &Option<String>, output: &Value) -> bool {
    let risk = &output["risk"];
    let calm = || {
        let margin = request.drawdown_threshold_fraction / 2.0;
        ["signal_raw_fraction", "signal_ema_fraction"]
            .iter()
            .all(|k| risk[*k].as_f64().is_some_and(|v| v < margin))
    };
    action.as_deref() == Some("normal")
        && risk["cooldown_until"]
            .as_i64()
            .is_none_or(|until| until <= request.now_ms)
        && (!request.exposed || calm())
}

/// The exposure budget of a scope that scales with excess allowance.
fn exposure_budget(cfg: &ConfigV9, scope: &Scope) -> Result<Value> {
    let pside = scope
        .pside
        .ok_or_else(|| anyhow!("budget scaling needs a position side"))?;
    let side = cfg.side(pside)?;
    let override_side = scope
        .symbol
        .as_deref()
        .and_then(|s| cfg.symbol_override(s))
        .and_then(|o| get_path(o, &["bot", pside]));
    let wel = override_side
        .and_then(|o| o.get("wallet_exposure_limit_ratio"))
        .or_else(|| side.get("wallet_exposure_limit_ratio"))
        .cloned()
        .unwrap_or(json!(-1.0));
    let twel = get_path(side, &["risk", "total_wallet_exposure_limit_ratio"])
        .cloned()
        .ok_or_else(|| anyhow!("bot.{pside}.risk.total_wallet_exposure_limit_ratio missing"))?;
    let excess = override_side
        .and_then(|o| get_path(o, &["risk", "we_excess_allowance_fraction"]))
        .or_else(|| get_path(side, &["risk", "we_excess_allowance_fraction"]))
        .cloned()
        .ok_or_else(|| anyhow!("bot.{pside}.risk.we_excess_allowance_fraction missing"))?;
    Ok(json!({
        "wallet_exposure_limit_ratio": wel,
        "total_wallet_exposure_limit_ratio": twel,
        "we_excess_allowance_fraction": excess,
    }))
}

enum Checked {
    Unavailable(String),
    Decision(Option<String>, Vec<String>),
}

fn int(v: &Value) -> Option<i64> {
    v.as_i64().filter(|_| v.is_i64() || v.is_u64())
}

fn nonneg(v: &Value) -> Option<f64> {
    v.as_f64().filter(|x| x.is_finite() && *x >= 0.0)
}

/// The envelope checks of `hsl_runtime._evaluate`.
fn check_output(request: &Request, output: &Value, origin_ms: i64) -> Result<Checked> {
    let now = request.now_ms;
    let decision = &output["decision"];
    let native_reasons = || -> Result<Vec<String>> {
        output["reasons"]
            .as_array()
            .ok_or_else(|| anyhow!("HSL reasons must be a list"))?
            .iter()
            .map(|r| {
                r.as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .ok_or_else(|| anyhow!("HSL reason must be a nonempty string"))
            })
            .collect()
    };
    if let Some(reason) = output["unavailable_reason"].as_str() {
        const ALLOWED: [&str; 3] = [
            "causal_position_mark_unavailable",
            "causal_position_snapshot_precedes_fill",
            "causal_scope_inventory_unavailable",
        ];
        if !ALLOWED.contains(&reason)
            || !decision.is_null()
            || !output["risk"].is_null()
            || output["events"] != json!([])
            || int(&output["observations"]) != Some(0)
            || int(&output["episodes"]) != Some(0)
        {
            bail!("incoherent HSL unavailable envelope");
        }
        native_reasons()?;
        return Ok(Checked::Unavailable(reason.to_string()));
    }
    if !output["unavailable_reason"].is_null() {
        bail!("incoherent HSL unavailable envelope");
    }
    let inactive = request.scope.mode == Mode::Coin && request.slots == 0;
    if decision.is_null() != inactive {
        bail!("unexpected HSL scope activity");
    }
    if decision.is_null() {
        return Ok(Checked::Decision(None, native_reasons()?));
    }
    let risk = &output["risk"];
    let threshold = request.drawdown_threshold_fraction as f32 as f64;
    let deadline = &risk["cooldown_until"];
    let action = decision["action"].as_str().unwrap_or_default();
    let raw = nonneg(&risk["signal_raw_fraction"]);
    let ema = nonneg(&risk["signal_ema_fraction"]);
    let memory = nonneg(&risk["drawdown_memory_usd"]);
    let red = risk["red"].as_bool();
    let nonpositive = risk["nonpositive_equity"].as_bool();
    let deadline_val = if deadline.is_null() {
        Some(None)
    } else {
        int(deadline).filter(|d| *d >= 0).map(Some)
    };
    let risk_ok = int(&risk["timestamp_ms"]) == Some(now)
        && risk["exposed"].as_bool() == Some(request.exposed)
        && red.is_some()
        && nonpositive.is_some()
        && raw.is_some()
        && ema.is_some()
        && memory.is_some()
        && risk["signal_raw_fraction"] == decision["signal_raw_fraction"]
        && risk["signal_ema_fraction"] == decision["signal_ema_fraction"]
        && risk["action"] == decision["action"]
        && red
            == Some(
                nonpositive.unwrap_or(false)
                    || raw.unwrap_or(0.0).min(ema.unwrap_or(0.0)) > threshold,
            )
        && deadline_val.is_some()
        && (!request.exposed || action == if red == Some(true) { "panic" } else { "normal" })
        && (request.exposed
            || action
                == match deadline_val.flatten() {
                    Some(d) if now < d => "halted",
                    _ => "normal",
                });
    if !risk_ok {
        bail!("incoherent v9 risk decision envelope");
    }
    let red_at = &decision["red_at"];
    let flat_at = &decision["flat_at"];
    let clock_ok = |t: &Value| t.is_null() || int(t).is_some_and(|t| origin_ms <= t && t <= now);
    let red_v = int(red_at);
    let flat_v = int(flat_at);
    let ok = int(&decision["timestamp"]) == Some(now)
        && ["normal", "panic", "halted"].contains(&action)
        && nonneg(&decision["signal_raw_fraction"]).is_some()
        && nonneg(&decision["signal_ema_fraction"]).is_some()
        && clock_ok(red_at)
        && clock_ok(flat_at)
        && decision["reason"].as_str().is_some_and(|r| !r.is_empty())
        && decision["numeric_range_approximation"].is_boolean()
        && !(action == "normal" && (!red_at.is_null() || !flat_at.is_null()))
        && !(action != "normal" && red_at.is_null())
        && !(action == "panic" && (!request.exposed || !flat_at.is_null()))
        && !(action == "halted" && request.exposed)
        && !(!flat_at.is_null() && (red_at.is_null() || flat_v < red_v))
        && !(action == "halted"
            && (flat_v.is_none()
                || deadline_val.flatten() != flat_v.map(|f| f + request.cooldown_ms)));
    if !ok {
        bail!("invalid HSL decision envelope");
    }
    Ok(Checked::Decision(
        Some(action.to_string()),
        native_reasons()?,
    ))
}

/// One cycle's evaluated HSL permissions (`hsl_live.Wave`).
#[derive(Debug, Default)]
pub struct Wave {
    pub decisions: Vec<Decision>,
    pub unavailable: Vec<Unavailable>,
}

/// `Wave.permission(symbol, side)`.
#[derive(Debug, Clone, PartialEq)]
pub enum Permission {
    Unavailable,
    None,
    Action(String, String),
}

impl Wave {
    pub fn permission(&self, symbol: &str, side: &str) -> Result<Permission> {
        if self
            .unavailable
            .iter()
            .any(|u| u.scope.matches(symbol, side))
        {
            return Ok(Permission::Unavailable);
        }
        let mut matching = self
            .decisions
            .iter()
            .filter(|d| d.scope.matches(symbol, side));
        let first = matching.next();
        if matching.next().is_some() {
            bail!("overlapping HSL scopes");
        }
        Ok(match first {
            Some(Decision {
                action: Some(a),
                execution_type,
                ..
            }) => Permission::Action(a.clone(), execution_type.clone()),
            _ => Permission::None,
        })
    }

    /// The HSL block of `_calculate_prepared_ideal_orders`: panic or halted
    /// becomes `panic`; an unavailable scope becomes
    /// `tp_only_with_active_entry_cancellation` unless the mode is `manual`.
    /// Returns the mode-override reasons (`hsl_<reason>`) per (side, symbol).
    pub fn apply_mode_overrides(
        &self,
        symbols: &[String],
        modes: &mut [BTreeMap<String, String>; 2],
    ) -> Result<BTreeMap<(&'static str, String), String>> {
        let mut reasons = BTreeMap::new();
        for (i, side) in PSIDES.iter().enumerate() {
            for symbol in symbols {
                match self.permission(symbol, side)? {
                    Permission::Action(a, _) if a == "panic" || a == "halted" => {
                        modes[i].insert(symbol.clone(), "panic".into());
                    }
                    Permission::Unavailable
                        if modes[i].get(symbol).map(String::as_str) != Some("manual") =>
                    {
                        modes[i].insert(
                            symbol.clone(),
                            "tp_only_with_active_entry_cancellation".into(),
                        );
                        let reason = self
                            .unavailable
                            .iter()
                            .find(|u| u.scope.matches(symbol, side))
                            .map_or("unavailable", |u| u.reason.as_str());
                        let cleaned: String = reason
                            .chars()
                            .map(|c| {
                                if c.is_ascii_alphanumeric() || c == '_' {
                                    c
                                } else {
                                    '_'
                                }
                            })
                            .take(64)
                            .collect();
                        reasons.insert((*side, symbol.clone()), format!("hsl_{cleaned}"));
                    }
                    _ => {}
                }
            }
        }
        Ok(reasons)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn minute_closes_project_as_the_full_candles_do() {
        // Gaps, unusable closes (zero, negative, NaN, infinite) and a
        // window edge that cuts rows on both sides.
        let mut seed = 7u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 33) as f64 / (1u64 << 31) as f64
        };
        let base = 1_765_000_000_000u64 / 60_000 * 60_000;
        let candles: Vec<Candle> = (0..5_000u64)
            .filter(|i| i % 37 != 5 && i % 101 != 9)
            .map(|i| {
                let close = match i % 211 {
                    3 => 0.0,
                    17 => -1.0,
                    41 => f64::NAN,
                    97 => f64::INFINITY,
                    _ => 0.1 + next(),
                };
                let (o, h, l) = (0.1 + next(), 2.0 + next(), next() * 0.1);
                Candle::new([(base + i * 60_000) as f64, o, h, l, close, next()])
            })
            .collect();
        let full: Vec<CandleRow> = candles
            .iter()
            .map(|c| {
                let ts = c.ts as i64;
                let v = |x: f32| Some(f64::from(x)).filter(|x| x.is_finite());
                (ts, 1, v(c.o), v(c.h), v(c.l), v(c.c), Some(ts + 60_000))
            })
            .collect();
        let closes: Vec<MinuteClose> = candles.iter().map(MinuteClose::from).collect();
        let full = CandleSources::new(full, BTreeSet::new());
        let compact = CandleSources::minutes(&closes);
        for (start, end, expect) in [
            (
                base as i64,
                (base + 5_000 * 60_000) as i64,
                &["unusable_historical_candle", "forward_filled_price"][..],
            ),
            (
                (base + 123_456) as i64,
                (base + 4_000 * 60_000 + 789) as i64,
                &["forward_filled_price"][..],
            ),
            (
                (base - 600_000) as i64,
                (base + 30 * 60_000) as i64,
                &["unusable_historical_candle", "backfilled_price"][..],
            ),
        ] {
            let (g1, last1, why1) = full.project(start, end).unwrap();
            let (g2, last2, why2) = compact.project(start, end).unwrap();
            let bits = |g: &HslPriceGrid| -> Vec<(String, u64)> {
                g.values()
                    .into_iter()
                    .map(|(t, p)| (t, p.to_bits()))
                    .collect()
            };
            assert!(!g1.values().is_empty());
            assert_eq!(bits(&g1), bits(&g2));
            assert_eq!(
                last1.map(|(p, t)| (p.to_bits(), t)),
                last2.map(|(p, t)| (p.to_bits(), t))
            );
            assert_eq!(why1, why2);
            for reason in expect {
                assert!(why1.iter().any(|r| r == reason), "{reason} not exercised");
            }
        }
    }

    fn cfg(name: &str, edit: impl FnOnce(&mut Value)) -> ConfigV9 {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/configs/fake_v9")
            .join(name);
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        edit(&mut v);
        let mut c = ConfigV9::new(v).unwrap();
        c.resolve_coin_overrides(|c| Some(format!("{c}/USDT:USDT")))
            .unwrap();
        c
    }

    #[test]
    fn half_up_minutes() {
        assert_eq!(minutes_to_ms_half_up(30.0), 1_800_000);
        assert_eq!(minutes_to_ms_half_up(1.0 / 120_000.0), 1);
        assert_eq!(minutes_to_ms_half_up(0.4 / 60_000.0), 0);
    }

    #[test]
    fn coin_policy_and_support() {
        let c = cfg("tm_hslcoin.json", |_| {});
        assert_eq!(scope_mode(&c).unwrap(), Mode::Coin);
        assert!(enabled(&c).unwrap());
        assert_eq!(live_runtime_support(&c).unwrap(), 30.0);
        check_supported(&c, &[Mode::Coin]).unwrap();
        let pairs: BTreeSet<(String, &'static str)> = [
            ("B/USDT:USDT".to_string(), "long"),
            ("A/USDT:USDT".to_string(), "long"),
            ("A/USDT:USDT".to_string(), "short"),
        ]
        .into();
        let p = policies(&c, &pairs).unwrap();
        assert_eq!(p.len(), 2, "short HSL is off");
        assert_eq!(p[0].0.symbol.as_deref(), Some("A/USDT:USDT"));
        assert_eq!(p[0].2, 10);
        assert_eq!(p[0].1.drawdown_threshold_fraction, 0.02);
        let portfolio = cfg("tm_hslcoin.json", |v| {
            v["bot"]["portfolio"]["risk"]["hsl"]["scope"] = json!("portfolio");
            v["bot"]["portfolio"]["risk"]["hsl"]["enabled"] = json!(true);
        });
        assert!(check_supported(&portfolio, &[Mode::Coin]).is_err());
        let long_cooldown = cfg("tm_hslcoin.json", |v| {
            v["bot"]["long"]["risk"]["hsl"]["cooldown_after_red_minutes"] = json!(200_000.0);
        });
        assert!(live_runtime_support(&long_cooldown).is_err());
        let off = cfg("tm.json", |_| {});
        assert!(!enabled(&off).unwrap());
    }

    fn fill(id: &str, ts: i64) -> LedgerFill {
        LedgerFill {
            symbol: "A/USDT:USDT".into(),
            position_side: "long".into(),
            id: id.into(),
            timestamp_ms: ts,
            side: "buy".into(),
            qty: 2.0,
            c_mult: 1.0,
            price: 10.0,
            pnl: 0.0,
            fee_paid: -0.01,
            current_contract: true,
            pnl_state: PnlState::Authoritative,
            fee_exact: true,
            aggregate: false,
        }
    }

    #[test]
    fn fill_tape_discloses_defects() {
        let mults = BTreeMap::from([("A/USDT:USDT".to_string(), 1.0)]);
        let mut bad_side = fill("2", 2);
        bad_side.side = "sell".into();
        let mut pending = fill("3", 3);
        pending.pnl_state = PnlState::Pending;
        let mut orphan = fill("4", 4);
        orphan.position_side = "both".into();
        let mut undated = fill("5", 0);
        undated.fee_exact = false;
        let tape = capture_fills(&[fill("1", 1), bad_side, pending, orphan, undated], &mults);
        assert_eq!(
            tape.reasons,
            BTreeSet::from(["unattributed_fill".to_string()])
        );
        let pair = &tape.pairs[0];
        assert_eq!(pair.fills.len(), 3);
        assert_eq!(pair.fills[0].delta, Some(2.0));
        assert_eq!(pair.fills[1].delta, None);
        assert_eq!(pair.fills[2].realized, None);
        let want: BTreeSet<String> = [
            "invalid_fill_quantity",
            "missing_realized_pnl",
            "pending_realized_pnl",
            "unidentified_or_undated_fill",
        ]
        .map(String::from)
        .into();
        assert_eq!(pair.reasons, want);
        let tape = capture_fills(&[fill("1", 1)], &BTreeMap::new());
        assert_eq!(tape.pairs[0].fills[0].delta, None);
    }

    #[test]
    fn budget_rows_follow_balance_changes() {
        let scope = Scope {
            mode: Mode::Coin,
            pside: Some("long"),
            symbol: Some("A/USDT:USDT".into()),
        };
        let mut b = BudgetObservations::default();
        let rows = b
            .capture_rows(&scope, 0, 100, 1000.0, 10, false, &Value::Null, 100)
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["order"], json!(-1));
        assert!(rows[0].get("observed_at").is_none());
        assert_eq!(rows[1]["order"], json!(i64::MAX));
        let rows = b
            .capture_rows(&scope, 0, 200, 1000.0, 10, false, &Value::Null, 200)
            .unwrap();
        assert_eq!(rows.len(), 2, "unchanged budget adds no row");
        let rows = b
            .capture_rows(&scope, 150, 300, 900.0, 10, false, &Value::Null, 300)
            .unwrap();
        assert_eq!(rows.len(), 2, "rows before the window start are dropped");
        assert_eq!(rows[1]["balance"], json!(900.0));
        assert!(b
            .capture_rows(&scope, 150, 250, 900.0, 10, false, &Value::Null, 250)
            .is_err());
    }

    #[test]
    fn continuity_envelope() {
        let ok = json!({"continuity": {"initialized": true, "bootstrap_origin_ms": 0,
            "bootstrap_observed_ms": 10, "retained_from_ms": 0, "boundary_at_ms": null,
            "retention_horizon_ms": 60000, "reconstruction": "bounded_bootstrap"}});
        assert_eq!(continuity_status(&ok, 10).unwrap(), (true, Some(0)));
        let mut bad = ok.clone();
        bad["continuity"]["retained_from_ms"] = json!(5);
        assert!(continuity_status(&bad, 10).is_err());
        let mut bad = ok.clone();
        bad["continuity"]["reconstruction"] = json!("other");
        assert!(continuity_status(&bad, 10).is_err());
        let fresh = json!({"continuity": {"initialized": false, "bootstrap_origin_ms": null,
            "bootstrap_observed_ms": null, "retained_from_ms": null, "boundary_at_ms": null,
            "retention_horizon_ms": 60000, "reconstruction": "not_initialized"}});
        assert_eq!(continuity_status(&fresh, 10).unwrap(), (false, None));
    }

    #[test]
    fn an_incomplete_source_makes_its_pairs_unavailable() {
        let c = cfg("tm_hslcoin.json", |_| {});
        let now = 1_765_000_000_000i64;
        let a = "A/USDT:USDT".to_string();
        let held = BTreeMap::from([((a.clone(), "long"), (10.0, 1.0))]);
        let flat = BTreeMap::new();
        let eligible = [BTreeSet::from([a.clone()]), BTreeSet::new()];
        let quotes = BTreeMap::from([(
            a.clone(),
            Quote {
                last: 1.0,
                fetched_ms: now,
                valid: true,
            },
        )]);
        let rows = [MinuteClose {
            ts: (now - 30 * 86_400_000) as u64,
            close: 1.0,
        }];
        let c_mults = BTreeMap::from([(a.clone(), 1.0)]);
        let qty_steps = BTreeMap::from([(a.clone(), 1.0)]);
        let (orders, fills) = (BTreeSet::new(), Vec::new());
        for (positions, current, problem) in [
            (&held, false, true),
            (&held, true, false),
            (&flat, false, false),
        ] {
            let sources =
                BTreeMap::from([(a.clone(), CandleSources::minutes_failed(&rows, current))]);
            let input = CaptureInput {
                now_ms: now,
                max_current_age_ms: 10_000,
                balance: 1000.0,
                balance_observed_ms: now,
                balance_invalidated: false,
                positions,
                positions_observed_ms: now,
                positions_revision: 1,
                positions_invalidated: false,
                open_order_pairs: &orders,
                eligible: &eligible,
                fills: &fills,
                fill_interval: Some((now - 1, now)),
                quotes: &quotes,
                sources: &sources,
                c_mults: &c_mults,
                qty_steps: &qty_steps,
                target: None,
            };
            let (_, unavailable) = HslState::default().capture(&c, &input).unwrap();
            let reasons: Vec<&str> = unavailable.iter().map(|u| u.reason.as_str()).collect();
            assert_eq!(
                reasons.contains(&"candle_source_incomplete"),
                problem,
                "held={} current={current}: {reasons:?}",
                !positions.is_empty()
            );
        }
    }

    #[test]
    fn only_calm_normal_scopes_are_rebuilt() {
        let request = |exposed: bool| Request {
            scope: Scope {
                mode: Mode::Coin,
                pside: Some("long"),
                symbol: Some("A".into()),
            },
            metadata: String::new(),
            execution_type: "market".into(),
            reasons: BTreeSet::new(),
            grids: Vec::new(),
            now_ms: 1_000,
            slots: 1,
            exposed,
            drawdown_threshold_fraction: 0.1,
            cooldown_ms: 0,
        };
        let output = |until: Value| json!({"risk": {"cooldown_until": until}});
        let held = |raw: f64, ema: f64| {
            json!({"risk": {"cooldown_until": null,
                "signal_raw_fraction": raw, "signal_ema_fraction": ema}})
        };
        let normal = Some("normal".to_string());
        assert!(recyclable(&request(false), &normal, &output(Value::Null)));
        assert!(recyclable(&request(false), &normal, &output(json!(1_000))));
        assert!(!recyclable(&request(true), &normal, &output(Value::Null)));
        assert!(recyclable(&request(true), &normal, &held(0.0, 0.049)));
        assert!(!recyclable(&request(true), &normal, &held(0.05, 0.0)));
        assert!(!recyclable(&request(true), &normal, &held(0.0, 0.05)));
        let cooling = json!({"risk": {"cooldown_until": 2_000,
            "signal_raw_fraction": 0.0, "signal_ema_fraction": 0.0}});
        assert!(!recyclable(&request(true), &normal, &cooling));
        for action in [Some("panic".to_string()), Some("halted".to_string()), None] {
            assert!(!recyclable(&request(false), &action, &output(Value::Null)));
            assert!(!recyclable(&request(true), &action, &held(0.0, 0.0)));
        }
    }

    #[test]
    fn wave_modes() {
        let scope = |s: &str| Scope {
            mode: Mode::Coin,
            pside: Some("long"),
            symbol: Some(s.into()),
        };
        let decision = |s: &str, a: &str| Decision {
            scope: scope(s),
            drawdown_threshold_fraction: 0.1,
            action: Some(a.into()),
            execution_type: "market".into(),
            output: Value::Null,
            reasons: BTreeSet::new(),
        };
        let wave = Wave {
            decisions: vec![
                decision("A", "panic"),
                decision("B", "halted"),
                decision("C", "normal"),
            ],
            unavailable: vec![
                Unavailable {
                    scope: scope("D"),
                    reason: "current_mark_unavailable".into(),
                },
                Unavailable {
                    scope: scope("E"),
                    reason: "x-y".into(),
                },
            ],
        };
        let symbols: Vec<String> = ["A", "B", "C", "D", "E"].map(String::from).into();
        let mut modes = [BTreeMap::new(), BTreeMap::new()];
        modes[0].insert("E".to_string(), "manual".to_string());
        let reasons = wave.apply_mode_overrides(&symbols, &mut modes).unwrap();
        assert_eq!(modes[0]["A"], "panic");
        assert_eq!(modes[0]["B"], "panic");
        assert!(!modes[0].contains_key("C"));
        assert_eq!(modes[0]["D"], "tp_only_with_active_entry_cancellation");
        assert_eq!(modes[0]["E"], "manual");
        assert!(modes[1].is_empty());
        assert_eq!(
            reasons,
            BTreeMap::from([(
                ("long", "D".to_string()),
                "hsl_current_mark_unavailable".to_string()
            )])
        );
        let overlap = Wave {
            decisions: vec![decision("A", "panic"), decision("A", "normal")],
            unavailable: vec![],
        };
        assert!(overlap.permission("A", "long").is_err());
    }
}
