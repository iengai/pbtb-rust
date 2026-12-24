//! Line-9 orchestrator input: the `input_dict` passivbot v9 hands to
//! `compute_ideal_orders_json` (`Passivbot._calculate_prepared_ideal_orders`
//! with `_prepare_orchestrator_inputs` / `_collect_orchestrator_ema_bundle`).
//!
//! Config-derived fields come from [`ConfigV9`]; EMA, RMS and min-cost fields
//! are computed here from the candle windows (D30); exchange, account and
//! fill-manager state (positions, trailing extrema, modes, balances, realized
//! memory, ranking readiness) is supplied by the caller.

use super::bot_params::{ConfigV9, PSIDES};
use super::emas::{signed_rms_directionality, Candle, EmaCache, EmaKey, Fold, Metric};
use anyhow::{anyhow, bail, Result};
use passivbot_rust::age_admission::eligible_checked;
use passivbot_rust::entries::calc_min_entry_qty;
use passivbot_rust::types::ExchangeParams;
use passivbot_rust::utils::qty_to_cost;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const ONE_MIN_MS: u64 = 60_000;
pub const ONE_HOUR_MS: u64 = 3_600_000;

/// Market specs of one symbol (`_orchestrator_exchange_params`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExchangeSpec {
    pub qty_step: f64,
    pub price_step: f64,
    pub min_qty: f64,
    pub min_cost: f64,
    pub c_mult: f64,
    pub maker_fee_fraction: f64,
    pub taker_fee_fraction: f64,
}

impl ExchangeSpec {
    fn to_value(self) -> Value {
        json!({
            "qty_step": self.qty_step,
            "price_step": self.price_step,
            "min_qty": self.min_qty,
            "min_cost": self.min_cost,
            "c_mult": self.c_mult,
            "maker_fee_fraction": self.maker_fee_fraction,
            "taker_fee_fraction": self.taker_fee_fraction,
        })
    }

    /// `_calc_effective_min_cost_at_price`: the cost of the smallest
    /// executable entry at `price`.
    pub fn effective_min_cost(&self, price: f64) -> f64 {
        let min_qty = if self.min_qty <= 0.0 && self.qty_step > 0.0 {
            self.qty_step
        } else {
            self.min_qty
        };
        let params = ExchangeParams {
            qty_step: self.qty_step,
            price_step: 0.0,
            min_qty,
            min_cost: self.min_cost,
            c_mult: self.c_mult,
            ..Default::default()
        };
        qty_to_cost(calc_min_entry_qty(price, &params), price, self.c_mult)
    }
}

/// One position side of one symbol as the account and fill manager see it.
#[derive(Debug, Clone, PartialEq)]
pub struct SideState {
    /// The mode override sent to the engine (`normal`, `tp_only`, ...) or
    /// `None`, after the HSL wave's overrides.
    pub mode: Option<String>,
    /// The mode override the EMA bundle was prepared with (before the HSL
    /// wave); it decides whether unstuck EMAs are loaded.
    pub prepared_mode: Option<String>,
    /// Signed: a short is negative.
    pub size: f64,
    pub price: f64,
    /// `_orchestrator_trailing_input`'s bundle.
    pub trailing: Value,
    pub trailing_available: bool,
    pub last_increase_fill_timestamp_ms: Option<i64>,
    /// A resting entry order on a flat side (a forager incumbent).
    pub resting_entry: bool,
}

/// One symbol of the live universe.
#[derive(Debug, Clone)]
pub struct SymbolState<'a> {
    pub symbol: String,
    pub inception_timestamp_ms: Option<i64>,
    pub bid: f64,
    pub ask: f64,
    /// The planning snapshot's last price (`last_prices[symbol]`).
    pub last_price: f64,
    pub exchange: ExchangeSpec,
    /// `markets_dict[symbol]["active"]`.
    pub active: bool,
    /// `_exchange_symbol_cooldown_blocks_tradability`.
    pub exchange_cooldown_blocked: bool,
    /// The EMA bundle was not loaded this cycle (`_orchestrator_ema_unavailable_symbols`).
    pub ema_unavailable: bool,
    pub allow_missing_strategy_inputs: bool,
    /// Completed 1m candles, ascending, up to the last completed minute. A
    /// window that ends earlier is stale: its EMAs and current-scope RMS are
    /// missing (passivbot requires the expected tail candle).
    pub m1: &'a [Candle],
    /// Completed 1h candles, ascending, up to the last completed hour; a
    /// window that ends earlier gives no 1h EMA.
    pub h1: &'a [Candle],
    /// How old the ranking-scope RMS may be (`forager_cached_metric_max_age`;
    /// 0 outside forager mode).
    pub ranking_max_age_ms: u64,
    pub long: SideState,
    pub short: SideState,
}

impl SymbolState<'_> {
    fn side(&self, pside: &str) -> &SideState {
        if pside == "long" {
            &self.long
        } else {
            &self.short
        }
    }
}

/// Account-level state of one cycle.
#[derive(Debug, Clone)]
pub struct AccountState {
    pub timestamp_ms: i64,
    pub balance: f64,
    pub balance_raw: f64,
    /// `forager_ranking_ready` per side (long, short).
    pub forager_ranking_ready: [bool; 2],
    /// The realized-loss memory's drawdown, `None` while no memory is exposed.
    pub realized_pnl_drawdown: Option<f64>,
    /// `_auto_unstuck_configured_live()`.
    pub auto_unstuck_configured: bool,
    /// The exchange's own hedge-mode capability.
    pub exchange_hedge_mode: bool,
    /// `approved_coins_minus_ignored_coins` per side (long, short), as symbols.
    pub approved: [BTreeSet<String>; 2],
    /// Size of the prepared universe (`preparation.symbols`); symbols without
    /// a quote are left out of the input but still count for RMS scoring.
    pub prepared_symbols: usize,
}

fn side_idx(pside: &str) -> usize {
    usize::from(pside != "long")
}

fn num(v: &Value, what: &str) -> Result<f64> {
    match v {
        Value::Number(n) => n.as_f64().ok_or_else(|| anyhow!("{what} is not a number")),
        Value::Bool(b) => Ok(f64::from(u8::from(*b))),
        _ => bail!("{what} must be a number, got {v}"),
    }
}

/// `positive_finite_warmup_value`: a finite number, clamped to 0 when not positive.
fn warmup_value(v: &Value, what: &str) -> Result<f64> {
    let x = num(v, what)?;
    if !x.is_finite() {
        bail!("invalid live warmup value for {what}: {v}");
    }
    Ok(if x > 0.0 { x } else { 0.0 })
}

fn path_get<'a>(root: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(root, |node, k| node.get(*k))
}

/// The largest positive value among `paths` (absent paths are skipped).
fn max_warmup(params: &Value, paths: &[&[&str]], what: &str) -> Result<f64> {
    let mut best = 0.0f64;
    for path in paths {
        if let Some(v) = path_get(params, path) {
            best = best.max(warmup_value(v, &format!("{what}.{}", path.join(".")))?);
        }
    }
    Ok(best)
}

/// `strategy_warmup_requirements(...).max_m1_log_range_span_minutes`.
fn max_m1_log_range_span(params: &Value, what: &str) -> Result<f64> {
    max_warmup(
        params,
        &[
            &["log_range_ema_span_minutes"],
            &["entry_log_range_ema_span_minutes"],
            &["offset_log_range_ema_span_minutes"],
        ],
        what,
    )
}

/// `strategy_warmup_requirements(...).max_h1_span_hours`.
fn max_h1_span(params: &Value, what: &str) -> Result<f64> {
    max_warmup(
        params,
        &[
            &["log_range_ema_span_1h_candles"],
            &["offset_log_range_ema_span_1h_candles"],
            &["entry_log_range_ema_span_1h_candles"],
            &["entry", "volatility_ema_span_hours"],
        ],
        what,
    )
}

/// `Passivbot._required_log_range_span`: `span` when some entry or close
/// log-range slope of `horizon` is nonzero, else 0. Each leg must author at
/// least one of its slope paths.
fn required_log_range_span(params: &Value, span: f64, horizon: &str, what: &str) -> Result<f64> {
    if span <= 0.0 {
        return Ok(0.0);
    }
    let mut weight = 0.0f64;
    for leg in ["entry", "close"] {
        let threshold = format!("threshold_log_range_{horizon}_slope");
        let retracement = format!("retracement_log_range_{horizon}_slope");
        let flat = format!("{leg}_log_range_{horizon}_slope");
        let offset = format!("offset_log_range_{horizon}_slope");
        let paths: [Vec<&str>; 4] = [
            vec![leg, threshold.as_str()],
            vec![leg, retracement.as_str()],
            vec![flat.as_str()],
            vec![offset.as_str()],
        ];
        let mut found = false;
        for path in &paths {
            if let Some(v) = path_get(params, path) {
                found = true;
                let x = num(v, what)?;
                if !x.is_finite() {
                    bail!(
                        "invalid live warmup value for {what}.{}: {v}",
                        path.join(".")
                    );
                }
                weight = weight.max(x.abs());
            }
        }
        if !found {
            bail!("{what}: missing required {leg} {horizon} log-range slope");
        }
    }
    Ok(if weight > 0.0 { span } else { 0.0 })
}

fn insert_span(set: &mut Vec<f64>, span: f64) {
    if span > 0.0 && span.is_finite() && !set.contains(&span) {
        set.push(span);
    }
}

fn sorted(mut v: Vec<f64>) -> Vec<f64> {
    v.sort_by(f64::total_cmp);
    v
}

/// The spans one symbol's bundle requests (`_orchestrator_ema_span_requirements`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SymbolSpans {
    /// Strategy close spans.
    pub close: Vec<f64>,
    /// Unstuck close spans of a held side that gates unstuck on EMAs; each is
    /// kept on its own when available (`load_unstuck_close_map`).
    pub unstuck_close: Vec<f64>,
    /// Strategy 1m log-range spans (bias-corrected).
    pub m1_log_range: Vec<f64>,
    /// Strategy 1h log-range spans (bias-corrected).
    pub h1_log_range: Vec<f64>,
}

/// The forager spans every symbol carries (`m1_volume_spans`, `m1_lr_spans`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ForagerSpans {
    pub volume: Vec<f64>,
    pub log_range: Vec<f64>,
    /// Spans a foraging side scores with a nonzero weight
    /// (`required_forager_volume_spans`, `required_forager_m1_lr_spans`).
    pub required_volume: Vec<f64>,
    pub required_log_range: Vec<f64>,
    /// `is_forager_mode()` for either side.
    pub forager_mode: bool,
}

fn orchestrator_mode(mode: Option<&str>) -> Option<&'static str> {
    let m = mode?.trim().to_ascii_lowercase();
    Some(match m.as_str() {
        "tp_only_with_active_entry_cancellation" | "tp_only" => "tp_only",
        "normal" => "normal",
        "panic" => "panic",
        "graceful_stop" => "graceful_stop",
        _ => "manual",
    })
}

fn bp_f64(cfg: &ConfigV9, pside: &str, key: &str, symbol: Option<&str>) -> Result<f64> {
    num(&cfg.bp(pside, key, symbol)?, &format!("bot.{pside}.{key}"))
}

fn bp_bool(cfg: &ConfigV9, pside: &str, key: &str, symbol: Option<&str>) -> Result<bool> {
    match cfg.bp(pside, key, symbol)? {
        Value::Bool(b) => Ok(b),
        v => bail!("bot.{pside}.{key} must be a boolean, got {v}"),
    }
}

/// `side_enabled(config, pside)`.
fn side_enabled(cfg: &ConfigV9, pside: &str) -> Result<bool> {
    match cfg.side(pside)?.get("enabled") {
        Some(Value::Bool(b)) => Ok(*b),
        _ => bail!("bot.{pside}.enabled must be a boolean"),
    }
}

fn forced_mode(cfg: &ConfigV9, pside: &str) -> Result<bool> {
    Ok(match cfg.live_value(&format!("forced_mode_{pside}"))? {
        Value::Null => false,
        Value::String(s) => !s.is_empty(),
        Value::Bool(b) => *b,
        _ => true,
    })
}

/// `Passivbot.is_forager_mode(pside)`.
pub fn is_forager_mode(cfg: &ConfigV9, pside: &str, approved: &BTreeSet<String>) -> Result<bool> {
    if num(
        &cfg.bot_value(pside, "total_wallet_exposure_limit_ratio")?,
        "total_wallet_exposure_limit_ratio",
    )? <= 0.0
    {
        return Ok(false);
    }
    if forced_mode(cfg, pside)? {
        return Ok(false);
    }
    let n = num(&cfg.bot_value(pside, "n_positions")?, "n_positions")?;
    let max_n = n.min(approved.len() as f64).round_ties_even().max(0.0) as usize;
    Ok(max_n != 0 && max_n < approved.len())
}

/// `Passivbot.is_pside_enabled(pside)`.
pub fn is_pside_enabled(cfg: &ConfigV9, pside: &str) -> Result<bool> {
    Ok(side_enabled(cfg, pside)?
        && num(
            &cfg.bot_value(pside, "total_wallet_exposure_limit_ratio")?,
            "total_wallet_exposure_limit_ratio",
        )? > 0.0
        && num(&cfg.bot_value(pside, "n_positions")?, "n_positions")? > 0.0)
}

/// `Passivbot._unstuck_ema_required`.
fn unstuck_ema_required(
    cfg: &ConfigV9,
    pside: &str,
    symbol: &str,
    side: &SideState,
) -> Result<bool> {
    let s = Some(symbol);
    if !(bp_bool(cfg, pside, "unstuck_enabled", s)?
        && bp_bool(cfg, pside, "unstuck_ema_gating_enabled", s)?)
    {
        return Ok(false);
    }
    if matches!(
        orchestrator_mode(side.prepared_mode.as_deref()),
        Some("manual" | "panic")
    ) {
        return Ok(false);
    }
    for key in [
        "unstuck_loss_allowance_fraction",
        "unstuck_exposure_trigger_ratio",
        "total_wallet_exposure_limit_ratio",
    ] {
        if bp_f64(cfg, pside, key, s)? <= 0.0 {
            return Ok(false);
        }
    }
    Ok(side.size != 0.0)
}

/// `_orchestrator_ema_span_requirements` for one symbol.
pub fn symbol_spans(cfg: &ConfigV9, sym: &SymbolState) -> Result<SymbolSpans> {
    let mut out = SymbolSpans::default();
    let symbol = sym.symbol.as_str();
    for pside in PSIDES {
        let what = format!("strategy {pside} {symbol}");
        let params = cfg.strategy_params(pside, Some(symbol))?;
        let price = if cfg.strategy_kind_name == "trailing_martingale" {
            params
                .get("entry")
                .ok_or_else(|| anyhow!("{what}: no entry section"))?
        } else {
            &params
        };
        let span = |key: &str| -> Result<f64> {
            warmup_value(
                price
                    .get(key)
                    .ok_or_else(|| anyhow!("{what}: missing {key}"))?,
                &format!("{what}.{key}"),
            )
        };
        let (span0, span1) = (span("ema_span_0_minutes")?, span("ema_span_1_minutes")?);
        let span2 = if span0 > 0.0 && span1 > 0.0 {
            (span0 * span1).sqrt()
        } else {
            0.0
        };
        for s in [span0, span1, span2] {
            insert_span(&mut out.close, s);
        }
        if unstuck_ema_required(cfg, pside, symbol, sym.side(pside))? {
            let u0 = bp_f64(cfg, pside, "unstuck_ema_span_0_minutes", Some(symbol))?;
            let u1 = bp_f64(cfg, pside, "unstuck_ema_span_1_minutes", Some(symbol))?;
            if [u0, u1].iter().any(|s| !s.is_finite() || *s <= 0.0) {
                bail!("invalid unstuck EMA spans for {symbol} {pside}: [{u0}, {u1}]");
            }
            for s in [u0, u1, (u0 * u1).sqrt()] {
                insert_span(&mut out.unstuck_close, s);
            }
        }
        let m1 = max_m1_log_range_span(&params, &what)?;
        insert_span(
            &mut out.m1_log_range,
            required_log_range_span(&params, m1, "1m", &what)?,
        );
        let h1 = max_h1_span(&params, &what)?;
        insert_span(
            &mut out.h1_log_range,
            required_log_range_span(&params, h1, "1h", &what)?,
        );
    }
    out.close = sorted(out.close);
    out.unstuck_close = sorted(out.unstuck_close);
    out.m1_log_range = sorted(out.m1_log_range);
    out.h1_log_range = sorted(out.h1_log_range);
    Ok(out)
}

/// The 1m candle rows `symbol` can need on either side (an EMA folds
/// `ceil(2 * span)` rows of its strategy, unstuck and forager spans; RMS
/// directionality reads `warmup_returns(span) + 1` closes) and its longest
/// 1h span in hours.
pub fn candle_needs(cfg: &ConfigV9, symbol: &str) -> Result<(usize, f64)> {
    let (mut m1, mut h1) = (0.0f64, 0.0f64);
    let mut rms_rows = 0usize;
    for pside in PSIDES {
        let what = format!("strategy {pside} {symbol}");
        let params = cfg.strategy_params(pside, Some(symbol))?;
        let price = if cfg.strategy_kind_name == "trailing_martingale" {
            params
                .get("entry")
                .ok_or_else(|| anyhow!("{what}: no entry section"))?
        } else {
            &params
        };
        for key in ["ema_span_0_minutes", "ema_span_1_minutes"] {
            if let Some(v) = price.get(key) {
                m1 = m1.max(warmup_value(v, &format!("{what}.{key}"))?);
            }
        }
        m1 = m1.max(max_m1_log_range_span(&params, &what)?);
        h1 = h1.max(max_h1_span(&params, &what)?);
        for key in ["unstuck_ema_span_0_minutes", "unstuck_ema_span_1_minutes"] {
            let v = bp_f64(cfg, pside, key, Some(symbol))?;
            if v.is_finite() && v > 0.0 {
                m1 = m1.max(v);
            }
        }
        for key in [
            "forager_volume_ema_span_minutes",
            "forager_log_range_ema_span_minutes",
        ] {
            m1 = m1.max(warmup_value(&cfg.bot_value(pside, key)?, key)?);
        }
        let rms = warmup_value(
            &cfg.bot_value(pside, "rms_directionality_ema_span_minutes")?,
            "rms_directionality_ema_span_minutes",
        )?;
        if rms > 0.0 {
            let n = passivbot_rust::rms_directionality::warmup_returns(rms)
                .map_err(|e| anyhow!("rms_directionality_ema_span_minutes: {e}"))?;
            rms_rows = rms_rows.max(n + 1);
        }
    }
    Ok((((2.0 * m1).ceil() as usize).max(rms_rows), h1))
}

/// The forager spans of both sides and whether either side forages.
pub fn forager_spans(cfg: &ConfigV9, approved: &[BTreeSet<String>; 2]) -> Result<ForagerSpans> {
    let mut out = ForagerSpans::default();
    for pside in PSIDES {
        let v = |key: &str| -> Result<f64> {
            warmup_value(
                &cfg.bot_value(pside, key)?,
                &format!("forager {pside}.{key}"),
            )
        };
        let volume = v("forager_volume_ema_span_minutes")?;
        let log_range = v("forager_log_range_ema_span_minutes")?;
        insert_span(&mut out.volume, volume);
        insert_span(&mut out.log_range, log_range);
        if is_forager_mode(cfg, pside, &approved[side_idx(pside)])? {
            out.forager_mode = true;
            let weights = cfg.bot_value(pside, "forager_score_weights")?;
            let weight = |key: &str| -> Result<f64> {
                warmup_value(
                    weights.get(key).ok_or_else(|| {
                        anyhow!("missing bot.{pside}.forager_score_weights.{key}")
                    })?,
                    &format!("forager {pside}.score_weights.{key}"),
                )
            };
            if weight("volume")? != 0.0 {
                insert_span(&mut out.required_volume, volume);
            }
            if weight("log_range")? != 0.0 {
                insert_span(&mut out.required_log_range, log_range);
            }
        }
    }
    out.volume = sorted(out.volume);
    out.log_range = sorted(out.log_range);
    out.required_volume = sorted(out.required_volume);
    out.required_log_range = sorted(out.required_log_range);
    Ok(out)
}

/// Whether the entry cooldown duration varies with its inputs: no maximum,
/// or a floor below it (passivbot: `constant_duration(params)` is `None`).
fn cooldown_is_input_dependent(cfg: &ConfigV9, pside: &str, symbol: &str) -> Result<bool> {
    let s = Some(symbol);
    let maximum = cfg.bp(pside, "entry_cooldown_max_duration_minutes", s)?;
    if maximum.is_null() {
        return Ok(true);
    }
    let maximum = num(&maximum, "entry_cooldown_max_duration_minutes")?;
    let floor = bp_f64(cfg, pside, "risk_entry_cooldown_minutes", s)?.max(bp_f64(
        cfg,
        pside,
        "entry_cooldown_min_duration_minutes",
        s,
    )?);
    Ok(floor < maximum)
}

/// `rms_directionality.adverse_enabled`.
fn rms_adverse_enabled(
    cfg: &ConfigV9,
    pside: &str,
    sym: &SymbolState,
    approved: &BTreeSet<String>,
    now_ms: u64,
) -> Result<bool> {
    let symbol = sym.symbol.as_str();
    let weights = cfg.bp(pside, "entry_cooldown_weights_minutes", Some(symbol))?;
    let adverse = num(
        weights.get("adverse_directionality").ok_or_else(|| {
            anyhow!("entry_cooldown_weights_minutes has no adverse_directionality")
        })?,
        "adverse_directionality",
    )?;
    if adverse <= 0.0 {
        return Ok(false);
    }
    let held = sym.side(pside).size != 0.0;
    if !held && !is_approved(cfg, pside, sym, approved, now_ms)? {
        return Ok(false);
    }
    cooldown_is_input_dependent(cfg, pside, symbol)
}

/// `Passivbot.is_approved` for a flat side: approved and old enough
/// (`is_old_enough`, the engine's coin-age predicate).
fn is_approved(
    cfg: &ConfigV9,
    pside: &str,
    sym: &SymbolState,
    approved: &BTreeSet<String>,
    now_ms: u64,
) -> Result<bool> {
    if !approved.contains(&sym.symbol) {
        return Ok(false);
    }
    let inception = sym
        .inception_timestamp_ms
        .and_then(|t| u64::try_from(t).ok());
    eligible_checked(now_ms, inception, cfg.minimum_coin_age_days(pside)?)
        .map_err(|e| anyhow!("bot.{pside}.universe.minimum_coin_age_days: {e}"))
}

/// `rms_directionality.scoring_enabled`.
fn rms_scoring_enabled(
    cfg: &ConfigV9,
    pside: &str,
    symbols: &[SymbolState],
    prepared_symbols: usize,
    approved: &BTreeSet<String>,
) -> Result<bool> {
    let weights = cfg.bot_value(pside, "forager_score_weights")?;
    let w = num(
        weights
            .get("rms_directionality")
            .ok_or_else(|| anyhow!("forager_score_weights has no rms_directionality"))?,
        "rms_directionality",
    )?;
    if w <= 0.0 {
        return Ok(false);
    }
    if is_forager_mode(cfg, pside, approved)? {
        return Ok(true);
    }
    let held: Vec<&SymbolState> = symbols
        .iter()
        .filter(|s| s.side(pside).size != 0.0)
        .collect();
    if held.is_empty() || prepared_symbols - held.len() <= 1 {
        return Ok(false);
    }
    for s in held {
        if !approved.contains(&s.symbol)
            || num(
                &cfg.wallet_exposure_limit_ratio(pside, Some(&s.symbol))?,
                "wallet_exposure_limit_ratio",
            )? == 0.0
            || !s.active
            || s.ema_unavailable
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Only finite values reach the engine; a span without one is left out, as
/// passivbot's `fetch_map` does.
fn insert_finite(map: &mut BTreeMap<u64, f64>, span: f64, value: f64) {
    if value.is_finite() {
        map.insert(span.to_bits(), value);
    }
}

fn pairs(map: &BTreeMap<u64, f64>) -> Value {
    Value::Array(
        map.iter()
            .map(|(span, v)| json!([f64::from_bits(*span), v]))
            .collect(),
    )
}

/// Required spans a symbol's bundle could not fill (no finite value). A gap
/// in the strategy close, 1m or 1h log-range family sends that family empty;
/// unstuck and forager spans keep the values they have. The caller applies passivbot's
/// rule (`load_symbol_bundle`): mark the symbol EMA-unavailable or allow
/// missing strategy inputs, then build again.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MissingInputs {
    pub close: Vec<f64>,
    /// Unstuck close spans without a value: always "allow missing strategy
    /// inputs", never EMA-unavailable (`load_unstuck_close_map`).
    pub unstuck_close: Vec<f64>,
    pub m1_log_range: Vec<f64>,
    pub h1_log_range: Vec<f64>,
    pub forager_volume: Vec<f64>,
    pub forager_log_range: Vec<f64>,
}

impl MissingInputs {
    pub fn is_empty(&self) -> bool {
        self.close.is_empty()
            && self.unstuck_close.is_empty()
            && self.m1_log_range.is_empty()
            && self.h1_log_range.is_empty()
            && self.forager_volume.is_empty()
            && self.forager_log_range.is_empty()
    }
}

/// A required family is all or nothing (`fetch_close_map` /
/// `fetch_required_map` raise when any span is missing): empty `map` when a
/// span of `required` is absent and return the absent spans.
fn require_all(map: &mut BTreeMap<u64, f64>, required: &[f64]) -> Vec<f64> {
    let missing = absent(required, map);
    if !missing.is_empty() {
        map.clear();
    }
    missing
}

fn absent(spans: &[f64], map: &BTreeMap<u64, f64>) -> Vec<f64> {
    spans
        .iter()
        .copied()
        .filter(|s| !map.contains_key(&s.to_bits()))
        .collect()
}

/// `Passivbot._close_ema_fallback_max_age_ms`: how long a close EMA
/// (strategy or unstuck span) may be carried forward:
/// `live.candles.max_forager_candle_staleness_minutes`, or
/// `inactive_coin_candle_ttl_minutes` only when that key is absent; a value
/// that is not a positive finite number (the schema's `null` default
/// included) counts as 10; at least one minute.
pub fn close_ema_fallback_max_age_ms(cfg: &ConfigV9) -> u64 {
    let raw = cfg
        .live_value("max_forager_candle_staleness_minutes")
        .or_else(|_| cfg.live_value("inactive_coin_candle_ttl_minutes"))
        .ok();
    let parsed = match raw {
        None => Some(10.0),
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(t)) => t.trim().parse::<f64>().ok(),
        Some(Value::Bool(b)) => Some(if *b { 1.0 } else { 0.0 }),
        Some(_) => None,
    };
    let minutes = match parsed {
        Some(m) if m.is_finite() && m > 0.0 => m,
        _ => 10.0,
    };
    ((minutes * ONE_MIN_MS as f64) as u64).max(ONE_MIN_MS)
}

/// Builds `input_dict` cycle by cycle, keeping one EMA cache per symbol.
#[derive(Debug, Default)]
pub struct InputBuilder {
    caches: BTreeMap<String, EmaCache>,
    missing: BTreeMap<String, MissingInputs>,
    /// Last finite close EMA (strategy and unstuck spans) per symbol and
    /// span (bits), with the cycle time it was computed at
    /// (`_orchestrator_prev_close_ema`).
    prev_close: BTreeMap<String, BTreeMap<u64, (f64, u64)>>,
}

impl InputBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget every cached EMA (each value is then folded afresh). The
    /// close values remembered for carry-forward are kept.
    pub fn clear_caches(&mut self) {
        self.caches.clear();
    }

    /// The required spans the last `build` could not fill, by symbol (only
    /// symbols with a bundle and something missing).
    pub fn missing_required(&self) -> &BTreeMap<String, MissingInputs> {
        &self.missing
    }

    fn ema(&mut self, symbol: &str, key: EmaKey, rows: &[Candle], end_ts: u64) -> f64 {
        self.caches
            .entry(symbol.to_string())
            .or_default()
            .value(&key, rows, end_ts)
    }

    /// `fetch_close_map`'s carry-forward (strategy and unstuck close spans
    /// both go through it): a span with a fresh value is remembered at `now`;
    /// one without takes the remembered value while it is at most
    /// `max_age_ms` old. The remembered time is never renewed by a carried
    /// value, so a gap longer than the limit blocks. passivbot first prefers
    /// an open-tail projection of the candles, which the runner does not
    /// build; the carried value stands in for it.
    fn carry_close_forward(
        &mut self,
        symbol: &str,
        spans: &[f64],
        close: &mut BTreeMap<u64, f64>,
        now: u64,
        max_age_ms: u64,
    ) {
        let prev = self.prev_close.entry(symbol.to_string()).or_default();
        for &s in spans {
            let key = s.to_bits();
            if let Some(v) = close.get(&key) {
                prev.insert(key, (*v, now));
            } else if let Some(&(v, at)) = prev.get(&key) {
                let age = now.saturating_sub(at);
                if age <= max_age_ms && v.is_finite() {
                    close.insert(key, v);
                    tracing::debug!(
                        symbol,
                        span = s,
                        ema = v,
                        age_ms = age,
                        "[ema] close EMA fallback"
                    );
                }
            }
        }
    }

    /// One symbol's `emas` and `forager_m1` sections plus its
    /// `rms_directionality_unavailable` map.
    fn symbol_emas<'s>(
        &mut self,
        spans: &SymbolSpans,
        forager: &ForagerSpans,
        rms: (&[f64], &[f64]),
        sym: &SymbolState<'s>,
        (end_m1, end_h1): (u64, u64),
        (now, fallback_max_age_ms): (u64, u64),
    ) -> (Value, Value, Value) {
        let symbol = sym.symbol.as_str();
        let ends_at = |rows: &'s [Candle], end: u64| -> &'s [Candle] {
            if rows.last().map(|c| c.ts) == Some(end) {
                rows
            } else {
                &[]
            }
        };
        let m1_rows = ends_at(sym.m1, end_m1);
        let h1_rows = ends_at(sym.h1, end_h1);
        let mut close = BTreeMap::new();
        let mut volume = BTreeMap::new();
        let mut lr1m = BTreeMap::new();
        let mut h1 = BTreeMap::new();
        let mut forager_lr1m = BTreeMap::new();
        let mut missing = MissingInputs::default();
        if !sym.ema_unavailable {
            let m1_key = |metric, fold, span| EmaKey::new(metric, fold, span, ONE_MIN_MS);
            for &s in &spans.close {
                let v = self.ema(
                    symbol,
                    m1_key(Metric::Close, Fold::Last, s),
                    m1_rows,
                    end_m1,
                );
                insert_finite(&mut close, s, v);
            }
            self.carry_close_forward(symbol, &spans.close, &mut close, now, fallback_max_age_ms);
            missing.close = require_all(&mut close, &spans.close);
            // Only the spans the strategy family did not fill are read (and
            // remembered) here: `load_unstuck_close_map` skips the others.
            let unstuck = absent(&spans.unstuck_close, &close);
            for &s in &unstuck {
                let v = self.ema(
                    symbol,
                    m1_key(Metric::Close, Fold::Last, s),
                    m1_rows,
                    end_m1,
                );
                insert_finite(&mut close, s, v);
            }
            self.carry_close_forward(symbol, &unstuck, &mut close, now, fallback_max_age_ms);
            missing.unstuck_close = absent(&spans.unstuck_close, &close);
            for &s in &forager.volume {
                let v = self.ema(
                    symbol,
                    m1_key(Metric::QuoteVolume, Fold::Last, s),
                    m1_rows,
                    end_m1,
                );
                insert_finite(&mut volume, s, v);
            }
            // Forager-only spans use the forager fold; a strategy span wins
            // over a forager span of the same length.
            for &s in forager
                .log_range
                .iter()
                .filter(|s| !spans.m1_log_range.contains(s))
            {
                let v = self.ema(
                    symbol,
                    m1_key(Metric::LogRange, Fold::Last, s),
                    m1_rows,
                    end_m1,
                );
                insert_finite(&mut lr1m, s, v);
            }
            for &s in &spans.m1_log_range {
                let v = self.ema(
                    symbol,
                    m1_key(Metric::LogRange, Fold::BiasCorrected, s),
                    m1_rows,
                    end_m1,
                );
                insert_finite(&mut lr1m, s, v);
            }
            missing.m1_log_range = require_all(&mut lr1m, &spans.m1_log_range);
            for &s in &spans.h1_log_range {
                let key = EmaKey::new(Metric::LogRange, Fold::BiasCorrected, s, ONE_HOUR_MS);
                let v = self.ema(symbol, key, h1_rows, end_h1);
                insert_finite(&mut h1, s, v);
            }
            missing.h1_log_range = require_all(&mut h1, &spans.h1_log_range);
            for &s in &forager.log_range {
                let v = if forager.forager_mode {
                    self.ema(
                        symbol,
                        m1_key(Metric::LogRange, Fold::Last, s),
                        m1_rows,
                        end_m1,
                    )
                } else {
                    lr1m.get(&s.to_bits()).copied().unwrap_or(f64::NAN)
                };
                insert_finite(&mut forager_lr1m, s, v);
            }
        }
        if !sym.ema_unavailable {
            missing.forager_volume = absent(&forager.required_volume, &volume);
            missing.forager_log_range = absent(&forager.required_log_range, &forager_lr1m);
            if !missing.is_empty() {
                self.missing.insert(symbol.to_string(), missing);
            }
        }
        let (current_spans, ranking_spans) = rms;
        // The current scope takes only a value ending at the last completed
        // minute; the ranking scope one at most `ranking_max_age_ms` older.
        let ranking_rows = match sym.m1.last() {
            Some(c)
                if end_m1
                    .checked_sub(c.ts)
                    .is_some_and(|age| age <= sym.ranking_max_age_ms) =>
            {
                sym.m1
            }
            _ => &[],
        };
        let mut current = BTreeMap::new();
        let mut ranking = BTreeMap::new();
        let mut missing = (Vec::new(), Vec::new());
        for (rows, spans, out, miss) in [
            (m1_rows, current_spans, &mut current, &mut missing.0),
            (ranking_rows, ranking_spans, &mut ranking, &mut missing.1),
        ] {
            for &s in spans {
                match signed_rms_directionality(rows, s).filter(|v| v.is_finite()) {
                    Some(v) => {
                        out.insert(s.to_bits(), v);
                    }
                    None => miss.push(s),
                }
            }
        }
        let unavailable = if missing.0.is_empty() && missing.1.is_empty() {
            json!({})
        } else {
            json!({ "current": missing.0, "forager": missing.1 })
        };
        let emas = json!({
            "m1": {
                "signed_rms_directionality": pairs(&current),
                "close": pairs(&close),
                "log_range": pairs(&lr1m),
                "volume": pairs(&volume),
            },
            "h1": { "close": [], "log_range": pairs(&h1), "volume": [] },
        });
        let forager_m1 = json!({
            "signed_rms_directionality": pairs(&ranking),
            "close": [],
            "log_range": pairs(&forager_lr1m),
            "volume": pairs(&volume),
        });
        (emas, forager_m1, unavailable)
    }

    /// The orchestrator input of one cycle; `symbols` in the planner's order
    /// (`symbol_idx` is the position in it).
    pub fn build(
        &mut self,
        cfg: &ConfigV9,
        account: &AccountState,
        symbols: &[SymbolState],
    ) -> Result<Value> {
        let now = u64::try_from(account.timestamp_ms)
            .map_err(|_| anyhow!("negative timestamp_ms {}", account.timestamp_ms))?;
        let end_m1 = (now / ONE_MIN_MS) * ONE_MIN_MS - ONE_MIN_MS;
        let end_h1 = (now / ONE_HOUR_MS) * ONE_HOUR_MS - ONE_HOUR_MS;
        let forager = forager_spans(cfg, &account.approved)?;
        let fallback_max_age_ms = close_ema_fallback_max_age_ms(cfg);
        self.missing.clear();
        if account.prepared_symbols < symbols.len() {
            bail!(
                "prepared universe ({}) is smaller than the input ({})",
                account.prepared_symbols,
                symbols.len()
            );
        }

        let mut rms_span = BTreeMap::new();
        let mut ranking_spans = Vec::new();
        for pside in PSIDES {
            if !is_pside_enabled(cfg, pside)? {
                continue;
            }
            let span = num(
                &cfg.bot_value(pside, "rms_directionality_ema_span_minutes")?,
                "rms_directionality_ema_span_minutes",
            )?;
            rms_span.insert(pside, span);
            if rms_scoring_enabled(
                cfg,
                pside,
                symbols,
                account.prepared_symbols,
                &account.approved[side_idx(pside)],
            )? {
                insert_span(&mut ranking_spans, span);
            }
        }
        let ranking_spans = sorted(ranking_spans);

        let mut global = cfg.global_policy()?;
        let memory = account.realized_pnl_drawdown;
        if global.get("loss_gate_enabled") == Some(&Value::Bool(true)) && memory.is_none() {
            global.insert("loss_gate_max_drawdown_fraction".into(), json!(0.0));
        }
        global.insert("panic_close_market".into(), Value::Bool(false));
        global.insert(
            "auto_unstuck_allowed".into(),
            Value::Bool(memory.is_some() && account.auto_unstuck_configured),
        );
        global.insert("realized_pnl_drawdown".into(), json!(memory.unwrap_or(0.0)));
        global.insert("sort_global".into(), Value::Bool(true));
        global.insert(
            "global_bot_params".into(),
            json!({
                "long": cfg.bot_params("long", None)?,
                "short": cfg.bot_params("short", None)?,
            }),
        );
        global.insert(
            "hedge_mode".into(),
            Value::Bool(cfg.config_hedge_mode()? && account.exchange_hedge_mode),
        );

        let mut hints: [[Vec<usize>; 2]; 2] = Default::default();
        let mut out_symbols = Vec::with_capacity(symbols.len());
        for (idx, sym) in symbols.iter().enumerate() {
            let symbol = sym.symbol.as_str();
            if !(sym.last_price.is_finite() && sym.last_price > 0.0) {
                bail!("invalid market price for {symbol}: {}", sym.last_price);
            }
            let spans = symbol_spans(cfg, sym)?;
            let mut current = Vec::new();
            for (pside, span) in &rms_span {
                if rms_adverse_enabled(cfg, pside, sym, &account.approved[side_idx(pside)], now)? {
                    insert_span(&mut current, *span);
                }
            }
            let current = sorted(current);
            let (emas, forager_m1, rms_unavailable) = self.symbol_emas(
                &spans,
                &forager,
                (&current, &ranking_spans),
                sym,
                (end_m1, end_h1),
                (now, fallback_max_age_ms),
            );
            let mut side_values = Map::new();
            for pside in PSIDES {
                let side = sym.side(pside);
                let i = side_idx(pside);
                if side.size != 0.0 {
                    hints[0][i].push(idx);
                } else if side.resting_entry {
                    hints[1][i].push(idx);
                }
                side_values.insert(
                    pside.to_string(),
                    json!({
                        "minimum_coin_age_days": cfg.minimum_coin_age_days(pside)?,
                        "mode": orchestrator_mode(side.mode.as_deref()),
                        "position": { "size": side.size, "price": side.price },
                        "trailing": side.trailing,
                        "trailing_available": side.trailing_available,
                        "last_increase_fill_timestamp_ms": side.last_increase_fill_timestamp_ms,
                        "bot_params": cfg.bot_params(pside, Some(symbol))?,
                        "strategy_params": cfg.strategy_params(pside, Some(symbol))?,
                    }),
                );
            }
            let mut entry = json!({
                "symbol_idx": idx,
                "symbol": symbol,
                "inception_timestamp_ms": sym.inception_timestamp_ms,
                "order_book": { "bid": sym.bid, "ask": sym.ask },
                "exchange": sym.exchange.to_value(),
                "tradable": sym.active && !sym.ema_unavailable && !sym.exchange_cooldown_blocked,
                "allow_missing_strategy_inputs": sym.allow_missing_strategy_inputs,
                "rms_directionality_unavailable": rms_unavailable,
                "next_candle": null,
                "effective_min_cost": sym.exchange.effective_min_cost(sym.last_price),
                "emas": emas,
                "forager_m1": forager_m1,
            });
            let obj = entry.as_object_mut().expect("symbol entry is an object");
            obj.extend(side_values);
            out_symbols.push(entry);
        }

        let [[grid_long, grid_short], [incumbent_long, incumbent_short]] = hints;
        Ok(json!({
            "timestamp_ms": account.timestamp_ms,
            "forager_ranking_ready": {
                "long": account.forager_ranking_ready[0],
                "short": account.forager_ranking_ready[1],
            },
            "balance": account.balance,
            "balance_raw": account.balance_raw,
            "global": Value::Object(global),
            "symbols": out_symbols,
            "peek_hints": {
                "expand_grid_long": grid_long.clone(),
                "expand_grid_short": grid_short.clone(),
                "expand_close_long": grid_long.clone(),
                "expand_close_short": grid_short.clone(),
            },
            "forager_hysteresis": {
                "incumbent_long": incumbent_long,
                "incumbent_short": incumbent_short,
            },
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tm() -> ConfigV9 {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/configs/fake_v9/tm.json");
        let text = std::fs::read_to_string(&path).unwrap();
        let mut cfg = ConfigV9::new(serde_json::from_str(&text).unwrap()).unwrap();
        cfg.resolve_coin_overrides(|c| Some(format!("{c}/USDT:USDT")))
            .unwrap();
        cfg
    }

    fn flat_side(size: f64) -> SideState {
        SideState {
            mode: None,
            prepared_mode: None,
            size,
            price: 0.0,
            trailing: Value::Null,
            trailing_available: true,
            last_increase_fill_timestamp_ms: None,
            resting_entry: false,
        }
    }

    fn spec(qty_step: f64) -> ExchangeSpec {
        ExchangeSpec {
            qty_step,
            price_step: 0.0001,
            min_qty: qty_step,
            min_cost: 5.0,
            c_mult: 1.0,
            maker_fee_fraction: 0.0001,
            taker_fee_fraction: 0.0006,
        }
    }

    fn symbol(long_size: f64) -> SymbolState<'static> {
        SymbolState {
            symbol: "ADA/USDT:USDT".into(),
            inception_timestamp_ms: None,
            bid: 0.6428,
            ask: 0.6428,
            last_price: 0.6428,
            exchange: spec(1.0),
            active: true,
            exchange_cooldown_blocked: false,
            ema_unavailable: false,
            allow_missing_strategy_inputs: false,
            m1: &[],
            h1: &[],
            ranking_max_age_ms: 0,
            long: flat_side(long_size),
            short: flat_side(0.0),
        }
    }

    /// Values recorded by passivbot v9 on the fake exchange (`fake_v9/tm`).
    #[test]
    fn effective_min_cost_matches_recordings() {
        assert_eq!(spec(1.0).effective_min_cost(0.6428), 5.1424);
        assert_eq!(spec(0.1).effective_min_cost(2.3929), 5.0250900000000005);
    }

    /// A held long that gates unstuck on EMAs adds the unstuck spans.
    #[test]
    fn spans_follow_the_tm_config() {
        let cfg = tm();
        let flat = symbol_spans(&cfg, &symbol(0.0)).unwrap();
        assert_eq!(flat.close, [844.90759, 986.4847398821875, 1151.7853]);
        assert_eq!(flat.m1_log_range, [543.84367]);
        assert_eq!(flat.h1_log_range, [954.84237]);
        assert!(flat.unstuck_close.is_empty());
        let held = symbol_spans(&cfg, &symbol(10.0)).unwrap();
        assert_eq!(held.close, flat.close);
        assert_eq!(
            held.unstuck_close,
            [431.30526, 1030.0788291764459, 2460.1193]
        );
        let mut panic = symbol(10.0);
        panic.long.prepared_mode = Some("panic".into());
        assert!(symbol_spans(&cfg, &panic).unwrap().unstuck_close.is_empty());

        let coins: BTreeSet<String> = (0..12).map(|i| format!("C{i}/USDT:USDT")).collect();
        let forager = forager_spans(&cfg, &[coins.clone(), coins]).unwrap();
        assert_eq!(forager.volume, [479.49336]);
        assert_eq!(forager.log_range, [1856.2118]);
        assert!(forager.forager_mode);
        let few: BTreeSet<String> = (0..10).map(|i| format!("C{i}/USDT:USDT")).collect();
        assert!(
            !forager_spans(&cfg, &[few.clone(), few])
                .unwrap()
                .forager_mode
        );
    }

    #[test]
    fn log_range_span_needs_a_slope_per_leg() {
        let both = json!({"entry": {"threshold_log_range_1m_slope": 0.0},
                          "close": {"retracement_log_range_1m_slope": -0.5}});
        assert_eq!(
            required_log_range_span(&both, 60.0, "1m", "t").unwrap(),
            60.0
        );
        let zero = json!({"entry": {"threshold_log_range_1m_slope": 0.0},
                          "close": {"threshold_log_range_1m_slope": 0.0}});
        assert_eq!(
            required_log_range_span(&zero, 60.0, "1m", "t").unwrap(),
            0.0
        );
        let no_close = json!({"entry": {"threshold_log_range_1m_slope": 1.0}});
        assert!(required_log_range_span(&no_close, 60.0, "1m", "t").is_err());
        assert_eq!(
            required_log_range_span(&no_close, 0.0, "1m", "t").unwrap(),
            0.0
        );
    }

    fn account(approved: BTreeSet<String>) -> AccountState {
        AccountState {
            timestamp_ms: 1_761_264_000_000,
            balance: 10_000.0,
            balance_raw: 10_000.0,
            forager_ranking_ready: [true, true],
            realized_pnl_drawdown: Some(0.0),
            auto_unstuck_configured: true,
            exchange_hedge_mode: true,
            approved: [approved.clone(), approved],
            prepared_symbols: 1,
        }
    }

    /// With no candle history every EMA and RMS value is missing: the spans
    /// are left out (never `null`) and RMS is reported unavailable.
    #[test]
    fn missing_history_leaves_spans_out() {
        let cfg = tm();
        let approved: BTreeSet<String> = ["ADA/USDT:USDT".to_string()].into();
        let mut builder = InputBuilder::new();
        let input = builder
            .build(&cfg, &account(approved), &[symbol(0.0)])
            .unwrap();
        let missing = &builder.missing_required()["ADA/USDT:USDT"];
        assert_eq!(missing.close.len(), 3);
        assert_eq!(missing.m1_log_range, [543.84367]);
        assert_eq!(missing.h1_log_range, [954.84237]);
        let sym = &input["symbols"][0];
        for section in ["/emas/m1", "/emas/h1", "/forager_m1"] {
            for metric in ["close", "log_range", "volume", "signed_rms_directionality"] {
                if let Some(v) = sym.pointer(&format!("{section}/{metric}")) {
                    assert_eq!(v, &json!([]), "{section}/{metric}");
                }
            }
        }
        assert_eq!(
            sym["rms_directionality_unavailable"],
            json!({"current": [2179.8856], "forager": []})
        );

        // A window that stops a minute short counts as no history.
        let rows: Vec<Candle> = (0..3000u64)
            .map(|i| {
                Candle::new([
                    (1_761_264_000_000 - 120_000 - (2999 - i) * 60_000) as f64,
                    1.0,
                    1.1,
                    0.9,
                    1.0,
                    5.0,
                ])
            })
            .collect();
        let mut stale = symbol(0.0);
        stale.m1 = &rows;
        let approved: BTreeSet<String> = ["ADA/USDT:USDT".to_string()].into();
        let input = builder
            .build(&cfg, &account(approved.clone()), &[stale.clone()])
            .unwrap();
        assert_eq!(input["symbols"][0]["emas"]["m1"]["close"], json!([]));
        assert_eq!(builder.missing_required()["ADA/USDT:USDT"].close.len(), 3);
        let fresh_rows: Vec<Candle> = rows
            .iter()
            .map(|c| Candle {
                ts: c.ts + 60_000,
                ..*c
            })
            .collect();
        stale.m1 = &fresh_rows;
        let input = builder.build(&cfg, &account(approved), &[stale]).unwrap();
        assert_eq!(
            input["symbols"][0]["emas"]["m1"]["close"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        assert_eq!(
            builder.missing_required()["ADA/USDT:USDT"].close,
            Vec::<f64>::new()
        );
    }

    /// A close EMA that goes missing is carried forward from the last cycle
    /// that had it, for at most the fallback age; the log-range families are
    /// not carried.
    #[test]
    fn close_ema_is_carried_forward_within_the_fallback_age() {
        let cfg = tm();
        assert_eq!(close_ema_fallback_max_age_ms(&cfg), 10 * 60_000);
        let t0 = 1_761_264_000_000u64;
        let rows_ending = |end: u64| -> Vec<Candle> {
            (0..3000u64)
                .map(|i| {
                    let x = 1.0 + (i % 7) as f64 * 0.01;
                    Candle::new([
                        (end - (2999 - i) * 60_000) as f64,
                        x,
                        x * 1.01,
                        x * 0.99,
                        x,
                        5.0,
                    ])
                })
                .collect()
        };
        let approved: BTreeSet<String> = ["ADA/USDT:USDT".to_string()].into();
        let at = |now: u64| AccountState {
            timestamp_ms: now as i64,
            ..account(approved.clone())
        };
        let mut builder = InputBuilder::new();
        let fresh = rows_ending(t0 - 60_000);
        let mut sym = symbol(0.0);
        sym.m1 = &fresh;
        let input = builder.build(&cfg, &at(t0), &[sym.clone()]).unwrap();
        let close = input["symbols"][0]["emas"]["m1"]["close"].clone();
        assert_eq!(close.as_array().unwrap().len(), 3);

        // Ten minutes on with the same rows: the window no longer reaches
        // the last completed minute, so the close spans are carried.
        let input = builder
            .build(&cfg, &at(t0 + 10 * 60_000), &[sym.clone()])
            .unwrap();
        assert_eq!(input["symbols"][0]["emas"]["m1"]["close"], close);
        let missing = &builder.missing_required()["ADA/USDT:USDT"];
        assert!(missing.close.is_empty());
        assert_eq!(missing.m1_log_range, [543.84367]);

        // A carried value does not renew its time: past the age it blocks.
        builder
            .build(&cfg, &at(t0 + 10 * 60_000 + 1), &[sym.clone()])
            .unwrap();
        assert_eq!(builder.missing_required()["ADA/USDT:USDT"].close.len(), 3);

        // clear_caches keeps the remembered values.
        builder.clear_caches();
        builder.build(&cfg, &at(t0 + 5 * 60_000), &[sym]).unwrap();
        assert!(builder.missing_required()["ADA/USDT:USDT"].close.is_empty());
    }

    /// Unstuck spans equal to the strategy spans are read by the strategy
    /// family only, so carrying them does not renew their time.
    #[test]
    fn an_overlapping_unstuck_span_does_not_renew_a_carried_close() {
        let mut v = tm().config().clone();
        v["bot"]["global"]["risk"]["unstuck"]["ema_span_0_minutes"] = json!(844.90759);
        v["bot"]["global"]["risk"]["unstuck"]["ema_span_1_minutes"] = json!(1151.7853);
        let mut cfg = ConfigV9::new(v).unwrap();
        cfg.resolve_coin_overrides(|c| Some(format!("{c}/USDT:USDT")))
            .unwrap();
        let t0 = 1_761_264_000_000u64;
        let rows: Vec<Candle> = (0..3000u64)
            .map(|i| {
                let x = 1.0 + (i % 5) as f64 * 0.01;
                Candle::new([
                    (t0 - 60_000 - (2999 - i) * 60_000) as f64,
                    x,
                    x * 1.01,
                    x * 0.99,
                    x,
                    5.0,
                ])
            })
            .collect();
        let approved: BTreeSet<String> = ["ADA/USDT:USDT".to_string()].into();
        let at = |now: u64| AccountState {
            timestamp_ms: now as i64,
            ..account(approved.clone())
        };
        let mut sym = symbol(10.0);
        sym.m1 = &rows;
        let spans = symbol_spans(&cfg, &sym).unwrap();
        assert_eq!(spans.unstuck_close, spans.close);
        let mut builder = InputBuilder::new();
        builder.build(&cfg, &at(t0), &[sym.clone()]).unwrap();
        builder
            .build(&cfg, &at(t0 + 5 * 60_000), &[sym.clone()])
            .unwrap();
        let missing = &builder.missing_required()["ADA/USDT:USDT"];
        assert!(missing.close.is_empty() && missing.unstuck_close.is_empty());
        builder
            .build(&cfg, &at(t0 + 10 * 60_000 + 1), &[sym])
            .unwrap();
        let missing = &builder.missing_required()["ADA/USDT:USDT"];
        assert_eq!(missing.close.len(), 3);
        assert_eq!(missing.unstuck_close.len(), 3);
    }

    #[test]
    fn close_ema_fallback_age_follows_passivbot() {
        let with = |minutes: Value| {
            let mut v = tm().config().clone();
            v["live"]["candles"]["max_forager_candle_staleness_minutes"] = minutes;
            let mut cfg = ConfigV9::new(v).unwrap();
            cfg.resolve_coin_overrides(|c| Some(format!("{c}/USDT:USDT")))
                .unwrap();
            close_ema_fallback_max_age_ms(&cfg)
        };
        assert_eq!(with(json!(2.5)), 150_000);
        assert_eq!(with(json!(0.1)), 60_000);
        assert_eq!(with(json!(0.0)), 600_000);
        // An explicit null is the key's value, not its absence.
        let mut v = tm().config().clone();
        v["live"]["candles"]["max_forager_candle_staleness_minutes"] = Value::Null;
        v["live"]["candles"]["inactive_coin_candle_ttl_minutes"] = json!(60.0);
        let mut cfg = ConfigV9::new(v).unwrap();
        cfg.resolve_coin_overrides(|c| Some(format!("{c}/USDT:USDT")))
            .unwrap();
        assert_eq!(close_ema_fallback_max_age_ms(&cfg), 600_000);
    }

    /// A flat side requests current RMS only for an approved coin that is old
    /// enough; a held side always does.
    #[test]
    fn adverse_rms_needs_an_old_enough_coin_when_flat() {
        let mut cfg_value = tm().config().clone();
        cfg_value["bot"]["global"]["universe"]["minimum_coin_age_days"] = json!(30.0);
        let mut cfg = ConfigV9::new(cfg_value).unwrap();
        cfg.resolve_coin_overrides(|c| Some(format!("{c}/USDT:USDT")))
            .unwrap();
        let approved: BTreeSet<String> = ["ADA/USDT:USDT".to_string()].into();
        let now = 1_761_264_000_000u64;
        let mut young = symbol(0.0);
        young.inception_timestamp_ms = Some(now as i64 - 86_400_000);
        assert!(!rms_adverse_enabled(&cfg, "long", &young, &approved, now).unwrap());
        young.long.size = 10.0;
        assert!(rms_adverse_enabled(&cfg, "long", &young, &approved, now).unwrap());
        let mut old = symbol(0.0);
        old.inception_timestamp_ms = Some(now as i64 - 40 * 86_400_000);
        assert!(rms_adverse_enabled(&cfg, "long", &old, &approved, now).unwrap());
        assert!(!rms_adverse_enabled(&cfg, "long", &old, &BTreeSet::new(), now).unwrap());
    }

    #[test]
    fn a_required_family_is_all_or_nothing() {
        let mut map: BTreeMap<u64, f64> = [(1.0f64.to_bits(), 0.5), (3.0f64.to_bits(), 0.7)].into();
        assert_eq!(require_all(&mut map, &[1.0, 3.0]), Vec::<f64>::new());
        assert_eq!(map.len(), 2);
        assert_eq!(require_all(&mut map, &[1.0, 2.0, 3.0]), [2.0]);
        assert!(map.is_empty());
    }

    /// Fresh 1m history with no completed 1h candle: the 1h family is empty
    /// and reported, the 1m families are sent.
    #[test]
    fn missing_h1_empties_only_the_h1_family() {
        let cfg = tm();
        let now = 1_761_264_000_000u64;
        let rows: Vec<Candle> = (0..3000u64)
            .map(|i| {
                Candle::new([
                    (now - 60_000 - (2999 - i) * 60_000) as f64,
                    1.0,
                    1.1,
                    0.9,
                    1.0,
                    5.0,
                ])
            })
            .collect();
        let mut sym = symbol(10.0);
        sym.m1 = &rows;
        let approved: BTreeSet<String> = ["ADA/USDT:USDT".to_string()].into();
        let mut builder = InputBuilder::new();
        let input = builder.build(&cfg, &account(approved), &[sym]).unwrap();
        let s = &input["symbols"][0];
        assert_eq!(s["emas"]["h1"]["log_range"], json!([]));
        assert_eq!(s["emas"]["m1"]["close"].as_array().unwrap().len(), 6);
        assert_eq!(s["emas"]["m1"]["log_range"].as_array().unwrap().len(), 2);
        let missing = &builder.missing_required()["ADA/USDT:USDT"];
        assert_eq!(missing.h1_log_range, [954.84237]);
        assert!(missing.close.is_empty() && missing.m1_log_range.is_empty());
        assert!(missing.unstuck_close.is_empty());

        // A held side without history reports its unstuck spans apart.
        let approved: BTreeSet<String> = ["ADA/USDT:USDT".to_string()].into();
        let mut builder = InputBuilder::new();
        builder
            .build(&cfg, &account(approved), &[symbol(10.0)])
            .unwrap();
        let missing = &builder.missing_required()["ADA/USDT:USDT"];
        assert_eq!(missing.close.len(), 3);
        assert_eq!(
            missing.unstuck_close,
            [431.30526, 1030.0788291764459, 2460.1193]
        );
    }
}
