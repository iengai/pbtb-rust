//! Line-9 config -> engine parameter mapping (D29).
//!
//! Input is a passivbot v9 config in its canonical shape (`bot.portfolio`,
//! `bot.global`, `bot.long`, `bot.short`, `coin_overrides`), as
//! `passivbot tool migrate-config-v9` and `clean-config` write it. Output is,
//! as JSON values with Python's int/float typing, what passivbot v9.0.0 builds
//! for the orchestrator:
//!
//! - side resolution (`config/bot_inheritance.py` `BotPolicy.resolve`): each
//!   catalog leaf is `bot.<side>.<leaf>` if authored, else `bot.global.<leaf>`,
//!   else the schema default. The catalog is generated from the pinned tag
//!   (`bot_catalog.json`, `tools/gen_v9_bot_catalog.py`).
//! - `Passivbot.bot_value` / `bp` / `config_get`: flat keys resolved through
//!   `FLAT_BOT_KEY_TO_GROUP_PATH` (`config/shared_bot.py`), the symbol's coin
//!   override first.
//! - `live/planner_inputs.py` `bot_params_to_rust_dict` and
//!   `strategy_params_to_rust_dict`; `live/hsl_live.py` `policy`.
//! - `wallet_exposure_limit_ratio` = `round(twel / n_positions, 8)` or the
//!   override's value (`Passivbot.get_wallet_exposure_limit_ratio`).

// The line-9 live loop is the consumer; the binary only runs `--check-only`.
#![allow(dead_code)]

use anyhow::{anyhow, bail, Context, Result};
use passivbot_rust::strategies::registry::{strategy_kind_from_name, strategy_spec};
use passivbot_rust::strategies::StrategyKind;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::OnceLock;

pub const PSIDES: [&str; 2] = ["long", "short"];

/// `config.activation.GLOBAL_ACTIVATION_ERROR`, raised for `bot.global.enabled`.
const GLOBAL_ACTIVATION_ERROR: &str = "bot.global.enabled is unsupported; enable position sides \
explicitly with bot.long.enabled and/or bot.short.enabled (each defaults to false)";

#[derive(Debug, Deserialize)]
struct Catalog {
    side: Vec<SideField>,
    portfolio: Vec<PortfolioField>,
    /// `LIVE_OPERATIONAL_PATHS`: internal field id -> canonical `live.*` path.
    live_paths: BTreeMap<String, Vec<String>>,
    /// The schema template's `live` section.
    live_defaults: Value,
}

#[derive(Debug, Deserialize)]
struct SideField {
    path: Vec<String>,
    /// False for `enabled`: a side's own leaf or the default, never `bot.global`.
    inheritable: bool,
    default: Value,
}

#[derive(Debug, Deserialize)]
struct PortfolioField {
    path: Vec<String>,
    default: Option<Value>,
}

fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!("bot_catalog.json"))
            .expect("bot_catalog.json is generated and committed")
    })
}

/// `FLAT_BOT_KEY_TO_GROUP_PATH` from `config/shared_bot.py`.
fn group_path(flat_key: &str) -> Option<&'static [&'static str]> {
    Some(match flat_key {
        "risk_entry_cooldown_minutes" => &["entry_cooldown", "base_duration_minutes"],
        "entry_cooldown_min_duration_minutes" => &["entry_cooldown", "min_duration_minutes"],
        "entry_cooldown_max_duration_minutes" => &["entry_cooldown", "max_duration_minutes"],
        "entry_cooldown_weights_minutes" => &["entry_cooldown", "weights_minutes"],
        "n_positions" => &["risk", "max_positions"],
        "total_wallet_exposure_limit_ratio" => &["risk", "total_wallet_exposure_limit_ratio"],
        "risk_twel_enforcer_enabled" => &["risk", "total_exposure_enforcer", "enabled"],
        "risk_twel_enforcer_policy" => &["risk", "total_exposure_enforcer", "policy"],
        "risk_twel_enforcer_threshold_ratio" => {
            &["risk", "total_exposure_enforcer", "threshold_ratio"]
        }
        "risk_we_excess_allowance_fraction" => &["risk", "we_excess_allowance_fraction"],
        "risk_wel_enforcer_enabled" => &["risk", "position_exposure_enforcer", "enabled"],
        "risk_wel_enforcer_threshold_ratio" => {
            &["risk", "position_exposure_enforcer", "threshold_ratio"]
        }
        "forager_score_weights" => &["forager", "score_weights"],
        "rms_directionality_ema_span_minutes" => {
            &["forager", "rms_directionality_ema_span_minutes"]
        }
        "forager_log_range_ema_span_minutes" => &["forager", "log_range_ema_span_minutes"],
        "forager_volume_ema_span_minutes" => &["forager", "volume_ema_span_minutes"],
        "hsl_cooldown_minutes_after_red" => &["risk", "hsl", "cooldown_after_red_minutes"],
        "hsl_drawdown_fraction_ema_span_minutes" => {
            &["risk", "hsl", "drawdown_fraction_ema_span_minutes"]
        }
        "hsl_memory_ema_span_minutes" => &["risk", "hsl", "memory_ema_span_minutes"],
        "hsl_enabled" => &["risk", "hsl", "enabled"],
        "hsl_scale_budget_with_excess_allowance" => {
            &["risk", "hsl", "scale_budget_with_excess_allowance"]
        }
        "hsl_panic_close_order_type" => &["risk", "hsl", "panic_close_order_type"],
        "hsl_drawdown_threshold_fraction" => &["risk", "hsl", "drawdown_threshold_fraction"],
        "unstuck_ema_distance_fraction" => &["risk", "unstuck", "ema_distance_fraction"],
        "unstuck_ema_span_0_minutes" => &["risk", "unstuck", "ema_span_0_minutes"],
        "unstuck_ema_span_1_minutes" => &["risk", "unstuck", "ema_span_1_minutes"],
        "unstuck_ema_gating_enabled" => &["risk", "unstuck", "ema_gating_enabled"],
        "unstuck_enabled" => &["risk", "unstuck", "enabled"],
        "unstuck_loss_allowance_fraction" => &["risk", "unstuck", "loss_allowance_fraction"],
        "unstuck_exposure_trigger_ratio" => &["risk", "unstuck", "exposure_trigger_ratio"],
        _ => return None,
    })
}

fn get_path<'a, S: AsRef<str>>(root: &'a Value, path: &[S]) -> Option<&'a Value> {
    path.iter()
        .try_fold(root, |node, part| node.as_object()?.get(part.as_ref()))
}

fn set_path<S: AsRef<str>>(root: &mut Map<String, Value>, path: &[S], value: Value) {
    let (last, parents) = path.split_last().expect("non-empty path");
    let mut node = root;
    for part in parents {
        let entry = node
            .entry(part.as_ref().to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        node = entry.as_object_mut().expect("object");
    }
    node.insert(last.as_ref().to_string(), value);
}

/// `get_grouped_bot_value(bot_side, flat_key)`: the standalone public key,
/// then the group path, then the flat key.
fn grouped_value<'a>(bot_side: &'a Value, flat_key: &str) -> Option<&'a Value> {
    let side = bot_side.as_object()?;
    if flat_key == "wallet_exposure_limit_ratio" {
        if let Some(v) = side.get(flat_key) {
            return Some(v);
        }
    }
    if let Some(path) = group_path(flat_key) {
        if let Some(v) = get_path(bot_side, path) {
            return Some(v);
        }
    }
    side.get(flat_key)
}

/// `float(val)` for numbers and bools; anything else is a config error.
fn as_f64(v: &Value, what: &str) -> Result<f64> {
    match v {
        Value::Number(n) => n.as_f64().ok_or_else(|| anyhow!("{what}: not a float")),
        Value::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
        other => bail!("{what}: expected a number, got {other}"),
    }
}

fn finite_nonneg(v: Option<&Value>, what: &str) -> Result<f64> {
    match v {
        Some(Value::Number(n)) => n
            .as_f64()
            .filter(|x| x.is_finite() && *x >= 0.0)
            .ok_or_else(|| anyhow!("{what} must be finite and non-negative")),
        _ => bail!("{what} must be a number"),
    }
}

fn as_bool(v: &Value, what: &str) -> Result<bool> {
    match v {
        Value::Bool(b) => Ok(*b),
        Value::Number(n) => Ok(n.as_f64().is_some_and(|x| x != 0.0)),
        other => bail!("{what}: expected a bool, got {other}"),
    }
}

fn f(x: f64) -> Value {
    Value::from(x)
}

/// `round(x, 8)`: both CPython and Rust's `{:.8}` round the exact binary value
/// correctly, ties (exactly representable, e.g. 1/512) to even.
fn round8(x: f64) -> f64 {
    format!("{x:.8}").parse().unwrap_or(x)
}

/// Resolved view over one canonical v9 config.
#[derive(Debug, Clone)]
pub struct ConfigV9 {
    config: Value,
    /// Resolved `bot.long` / `bot.short` (every catalog leaf present).
    sides: BTreeMap<&'static str, Value>,
    /// `bot.portfolio` with schema defaults under the authored values.
    portfolio: Value,
    /// `live` with the template's values under the authored ones.
    live: Value,
    /// coin -> override object (`{"bot": {"long": {...}}}`), keyed by coin as in
    /// the file.
    overrides: BTreeMap<String, Value>,
    /// symbol -> override object, set by `resolve_coin_overrides`
    /// (`Passivbot.init_coin_overrides`); overrides apply only once resolved.
    symbol_overrides: Option<BTreeMap<String, Value>>,
    pub strategy_kind_name: String,
    pub strategy_kind: StrategyKind,
}

impl ConfigV9 {
    pub fn new(config: Value) -> Result<Self> {
        let version = config
            .get("config_version")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !version.starts_with("v9.") {
            bail!(
                "config_version {version:?} is not a v9 config (run passivbot's migrate-config-v9)"
            );
        }
        let bot = config
            .get("bot")
            .and_then(Value::as_object)
            .ok_or_else(|| anyhow!("config has no bot section"))?;
        if let Some(k) = bot
            .keys()
            .find(|k| !matches!(k.as_str(), "portfolio" | "global" | "long" | "short"))
        {
            bail!("bot.{k}: bot policy accepts only portfolio/global/long/short scopes");
        }
        let empty = Value::Object(Map::new());
        let global = bot.get("global").unwrap_or(&empty);
        for field in catalog().side.iter().filter(|f| !f.inheritable) {
            if get_path(global, &field.path).is_some() {
                bail!("{GLOBAL_ACTIVATION_ERROR}");
            }
        }
        let mut sides = BTreeMap::new();
        for pside in PSIDES {
            let side = bot.get(pside).unwrap_or(&empty);
            let mut resolved = Map::new();
            for field in &catalog().side {
                let path = &field.path;
                let is_approved =
                    path.len() == 2 && path[0] == "universe" && path[1] == "approved_coins";
                let is_ignored =
                    path.len() == 2 && path[0] == "universe" && path[1] == "ignored_coins";
                let own = get_path(side, path).filter(|v| !(is_approved && v.is_null()));
                let inherited = if field.inheritable {
                    get_path(global, path)
                } else {
                    None
                };
                let value = match own {
                    Some(v) => v.clone(),
                    None => inherited.cloned().unwrap_or_else(|| field.default.clone()),
                };
                let value = if is_ignored && value.is_null() {
                    Value::Array(Vec::new())
                } else {
                    value
                };
                set_path(&mut resolved, path, value);
            }
            sides.insert(pside, Value::Object(resolved));
        }
        let mut portfolio = Map::new();
        for field in &catalog().portfolio {
            if let Some(d) = &field.default {
                set_path(&mut portfolio, &field.path, d.clone());
            }
        }
        let mut portfolio = Value::Object(portfolio);
        if let Some(authored) = bot.get("portfolio") {
            overlay(&mut portfolio, authored);
        }
        let mut live = catalog().live_defaults.clone();
        if let Some(authored) = config.get("live") {
            overlay(&mut live, authored);
        }
        let kind_name = get_path(&portfolio, &["strategy_kind"])
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .ok_or_else(|| anyhow!("bot.portfolio.strategy_kind must be a string"))?;
        let strategy_kind = strategy_kind_from_name(&kind_name).ok_or_else(|| {
            anyhow!("bot.portfolio.strategy_kind {kind_name:?} is not a known strategy kind")
        })?;
        let overrides: BTreeMap<String, Value> = config
            .get("coin_overrides")
            .and_then(Value::as_object)
            .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        for (key, value) in &overrides {
            check_override_key(key)?;
            if value.get("override_config_path").is_some() {
                bail!("coin_overrides.{key}.override_config_path: inline the override (line 9 reads no override files)");
            }
        }
        Ok(Self {
            config,
            sides,
            portfolio,
            live,
            overrides,
            symbol_overrides: None,
            strategy_kind_name: kind_name,
            strategy_kind,
        })
    }

    pub fn config(&self) -> &Value {
        &self.config
    }

    pub fn portfolio(&self) -> &Value {
        &self.portfolio
    }

    /// `require_live_value(config, key)` for an internal field id
    /// (`time_in_force` -> `live.execution.time_in_force`).
    pub fn live_value(&self, key: &str) -> Result<&Value> {
        let path = catalog()
            .live_paths
            .get(key)
            .ok_or_else(|| anyhow!("unknown live field {key:?}"))?;
        get_path(&self.live, &path[1..]).ok_or_else(|| anyhow!("{} missing", path.join(".")))
    }

    /// The config-derived part of the orchestrator's `global` section, as
    /// `Passivbot._build_orchestrator_input` assembles it: `side_activation`,
    /// `forager_score_hysteresis`, `filter_by_min_effective_cost`,
    /// `market_orders_allowed`, `market_order_near_touch_fraction`,
    /// `loss_gate_enabled`, `loss_gate_max_drawdown_fraction` (before the
    /// missing-memory override), `limit_orders_post_only` (the base
    /// connector's `time_in_force == "post_only"`, which Bybit uses; KuCoin
    /// overrides it) and `strategy_kind`.
    pub fn global_policy(&self) -> Result<Map<String, Value>> {
        let mut activation = Map::new();
        let mut hysteresis = Map::new();
        let mut min_cost = Map::new();
        for pside in PSIDES {
            let side = self.side(pside)?;
            let enabled = get_path(side, &["enabled"]);
            let Some(Value::Bool(enabled)) = enabled else {
                bail!("bot.{pside}.enabled must be a boolean");
            };
            activation.insert(pside.into(), Value::Bool(*enabled));
            let margin = finite_nonneg(
                get_path(side, &["forager", "score_hysteresis_margin"]),
                &format!("forager_score_hysteresis.{pside}"),
            )?;
            hysteresis.insert(pside.into(), f(margin));
            let Some(Value::Bool(filter)) =
                get_path(side, &["universe", "filter_by_min_effective_cost"])
            else {
                bail!("config.bot.{pside}.universe.filter_by_min_effective_cost must be a boolean");
            };
            min_cost.insert(pside.into(), Value::Bool(*filter));
        }
        let port = |path: &[&str]| -> Result<&Value> {
            get_path(&self.portfolio, path)
                .ok_or_else(|| anyhow!("bot.portfolio.{} missing", path.join(".")))
        };
        let gate = port(&["risk", "loss_realization", "loss_gate"])?;
        let Some(Value::Bool(gate_enabled)) = gate.get("enabled") else {
            bail!(
                "bot.portfolio.risk.loss_realization.loss_gate.enabled must be an explicit boolean"
            );
        };
        let cap = match gate.get("max_realized_drawdown_fraction") {
            Some(v) => {
                let cap = match v {
                    Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
                    _ => f64::NAN,
                };
                if !(0.0..1.0).contains(&cap) {
                    bail!("bot.portfolio.risk.loss_realization.loss_gate.max_realized_drawdown_fraction must be in [0, 1)");
                }
                f(cap)
            }
            None if *gate_enabled => bail!(
                "bot.portfolio.risk.loss_realization.loss_gate.max_realized_drawdown_fraction is required when the loss gate is enabled"
            ),
            None => Value::Null,
        };
        let mut out = Map::new();
        out.insert("side_activation".into(), Value::Object(activation));
        out.insert("forager_score_hysteresis".into(), Value::Object(hysteresis));
        out.insert(
            "filter_by_min_effective_cost".into(),
            Value::Object(min_cost),
        );
        out.insert(
            "market_orders_allowed".into(),
            Value::Bool(as_bool(
                port(&["execution", "market_orders_allowed"])?,
                "market_orders_allowed",
            )?),
        );
        out.insert(
            "market_order_near_touch_fraction".into(),
            f(as_f64(
                port(&["execution", "market_order_near_touch_fraction"])?,
                "market_order_near_touch_fraction",
            )?),
        );
        out.insert("loss_gate_enabled".into(), Value::Bool(*gate_enabled));
        out.insert("loss_gate_max_drawdown_fraction".into(), cap);
        out.insert(
            "limit_orders_post_only".into(),
            Value::Bool(self.live_value("time_in_force")? == "post_only"),
        );
        out.insert(
            "strategy_kind".into(),
            Value::String(self.strategy_kind_name.clone()),
        );
        Ok(out)
    }

    /// `bot.portfolio.hedge_mode` (default true); a non-boolean is refused as
    /// `validate_shared_bot_policy` does.
    pub fn config_hedge_mode(&self) -> Result<bool> {
        match get_path(&self.portfolio, &["hedge_mode"]) {
            None => Ok(true),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => bail!("config.bot.portfolio.hedge_mode must be a boolean"),
        }
    }

    /// `minimum_coin_age_days(config, pside)`.
    pub fn minimum_coin_age_days(&self, pside: &str) -> Result<f64> {
        let path = format!("bot.{pside}.universe.minimum_coin_age_days");
        match get_path(self.side(pside)?, &["universe", "minimum_coin_age_days"]) {
            Some(Value::Number(n)) => n
                .as_f64()
                .filter(|d| d.is_finite() && *d >= 0.0)
                .ok_or_else(|| anyhow!("config.{path} must be a finite nonnegative number")),
            _ => bail!("config.{path} must be a finite nonnegative number"),
        }
    }

    /// The resolved `bot.<pside>` tree.
    pub fn side(&self, pside: &str) -> Result<&Value> {
        self.sides
            .get(pside)
            .ok_or_else(|| anyhow!("unknown position side {pside:?}"))
    }

    /// `Passivbot.init_coin_overrides`: key each override by the market symbol
    /// `coin_to_symbol` resolves its coin to; coins without a market are
    /// skipped, two coins on one symbol are refused.
    pub fn resolve_coin_overrides(
        &mut self,
        coin_to_symbol: impl Fn(&str) -> Option<String>,
    ) -> Result<Vec<String>> {
        let mut resolved: BTreeMap<String, Value> = BTreeMap::new();
        let mut first_key: BTreeMap<String, &str> = BTreeMap::new();
        let mut unavailable = Vec::new();
        for (coin, value) in &self.overrides {
            let Some(symbol) = coin_to_symbol(coin) else {
                unavailable.push(coin.clone());
                continue;
            };
            if let Some(prior) = resolved.get(&symbol) {
                if prior != value {
                    bail!(
                        "conflicting coin_overrides keys resolve to {symbol}: {:?} and {coin:?}",
                        first_key[&symbol]
                    );
                }
            }
            first_key.entry(symbol.clone()).or_insert(coin);
            resolved.insert(symbol, value.clone());
        }
        self.symbol_overrides = Some(resolved);
        Ok(unavailable)
    }

    /// The resolved `coin_overrides` entry of `symbol`, if any.
    pub fn symbol_override(&self, symbol: &str) -> Option<&Value> {
        self.symbol_overrides.as_ref()?.get(symbol)
    }

    /// Symbols that have a resolved `coin_overrides` entry.
    pub fn override_symbols(&self) -> impl Iterator<Item = &str> {
        self.symbol_overrides
            .iter()
            .flat_map(|m| m.keys().map(String::as_str))
    }

    fn override_side(&self, symbol: &str, pside: &str) -> Option<&Value> {
        self.symbol_overrides
            .as_ref()?
            .get(symbol)?
            .get("bot")?
            .get(pside)
    }

    /// `Passivbot.bot_value(pside, key)`.
    pub fn bot_value(&self, pside: &str, key: &str) -> Result<Value> {
        let side = self.side(pside)?;
        grouped_value(side, key)
            .cloned()
            .ok_or_else(|| anyhow!("bot.{pside}.{key} missing from config"))
    }

    /// `Passivbot.bp(pside, key, symbol)` = `config_get(["bot", pside, key], symbol)`.
    pub fn bp(&self, pside: &str, key: &str, symbol: Option<&str>) -> Result<Value> {
        if let Some(side) = symbol.and_then(|s| self.override_side(s, pside)) {
            if let Some(v) = grouped_value(side, key) {
                if key == "entry_cooldown_weights_minutes" {
                    let mut merged = self.bot_value(pside, key)?;
                    overlay_shallow(&mut merged, v);
                    return Ok(merged);
                }
                return Ok(v.clone());
            }
        }
        self.bot_value(pside, key)
    }

    /// `Passivbot.get_wallet_exposure_limit_ratio(pside, symbol)`.
    pub fn wallet_exposure_limit_ratio(&self, pside: &str, symbol: Option<&str>) -> Result<Value> {
        if let Some(v) = symbol
            .and_then(|s| self.override_side(s, pside))
            .and_then(|o| o.get("wallet_exposure_limit_ratio"))
            .filter(|v| !v.is_null())
        {
            return Ok(v.clone());
        }
        let twel = as_f64(
            &self.bot_value(pside, "total_wallet_exposure_limit_ratio")?,
            "total_wallet_exposure_limit_ratio",
        )?;
        if twel <= 0.0 {
            return Ok(f(0.0));
        }
        let n = self.n_positions(pside)?;
        if n <= 0 {
            return Ok(f(0.0));
        }
        Ok(f(round8(twel / n as f64)))
    }

    /// `int(round(bot_value(pside, "n_positions")))`.
    pub fn n_positions(&self, pside: &str) -> Result<i64> {
        let v = self.bot_value(pside, "n_positions")?;
        Ok(as_f64(&v, "n_positions")?.round_ties_even() as i64)
    }

    /// `live/hsl_live.py` `policy(bot, side, symbol)`.
    pub fn hsl_policy(&self, pside: &str, symbol: Option<&str>) -> Result<Map<String, Value>> {
        let scope = get_path(&self.portfolio, &["risk", "hsl", "scope"])
            .and_then(Value::as_str)
            .unwrap_or_default();
        let as_map = |v: Option<&Value>, what: &str| -> Result<Map<String, Value>> {
            v.and_then(Value::as_object)
                .cloned()
                .ok_or_else(|| anyhow!("{what} must be an object"))
        };
        if scope == "portfolio" {
            return as_map(
                get_path(&self.portfolio, &["risk", "hsl"]),
                "bot.portfolio.risk.hsl",
            );
        }
        let mut out = as_map(
            get_path(self.side(pside)?, &["risk", "hsl"]),
            &format!("bot.{pside}.risk.hsl"),
        )?;
        if scope == "coin" {
            if let Some(o) = symbol
                .and_then(|s| self.override_side(s, pside))
                .and_then(|o| get_path(o, &["risk", "hsl"]))
                .and_then(Value::as_object)
            {
                for (k, v) in o {
                    out.insert(k.clone(), v.clone());
                }
            }
        }
        Ok(out)
    }

    /// `bot_params_to_rust_dict(pside, symbol)` as a JSON object.
    pub fn bot_params(&self, pside: &str, symbol: Option<&str>) -> Result<Value> {
        const GLOBAL_KEYS: [&str; 5] = [
            "n_positions",
            "total_wallet_exposure_limit_ratio",
            "risk_twel_enforcer_enabled",
            "risk_twel_enforcer_policy",
            "risk_twel_enforcer_threshold_ratio",
        ];
        const BOOL_KEYS: [&str; 4] = [
            "risk_wel_enforcer_enabled",
            "risk_twel_enforcer_enabled",
            "unstuck_enabled",
            "unstuck_ema_gating_enabled",
        ];
        const FIELDS: [&str; 24] = [
            "forager_log_range_ema_span_minutes",
            "forager_volume_ema_span_minutes",
            "forager_score_weights",
            "risk_entry_cooldown_minutes",
            "entry_cooldown_min_duration_minutes",
            "entry_cooldown_max_duration_minutes",
            "entry_cooldown_weights_minutes",
            "rms_directionality_ema_span_minutes",
            "n_positions",
            "total_wallet_exposure_limit_ratio",
            "wallet_exposure_limit_ratio",
            "risk_wel_enforcer_enabled",
            "risk_wel_enforcer_threshold_ratio",
            "risk_twel_enforcer_enabled",
            "risk_twel_enforcer_policy",
            "risk_twel_enforcer_threshold_ratio",
            "risk_we_excess_allowance_fraction",
            "unstuck_enabled",
            "unstuck_ema_gating_enabled",
            "unstuck_ema_distance_fraction",
            "unstuck_ema_span_0_minutes",
            "unstuck_ema_span_1_minutes",
            "unstuck_loss_allowance_fraction",
            "unstuck_exposure_trigger_ratio",
        ];
        let mut out = Map::new();
        for key in FIELDS {
            let val = if key == "wallet_exposure_limit_ratio" {
                // Python writes the computed value into the config every cycle
                // (`set_wallet_exposure_limit_ratios`) and reads it back via bp.
                self.wallet_exposure_limit_ratio(pside, symbol)?
            } else if GLOBAL_KEYS.contains(&key) {
                self.bot_value(pside, key)?
            } else {
                self.bp(pside, key, symbol)?
            };
            let what = format!("bot.{pside}.{key}");
            let v = match key {
                "forager_score_weights" => weights(
                    &val,
                    &what,
                    &["volume", "ema_readiness", "log_range", "rms_directionality"],
                )?,
                "entry_cooldown_weights_minutes" => {
                    weights(&val, &what, &["exposure_ratio", "adverse_directionality"])?
                }
                "entry_cooldown_max_duration_minutes" if val.is_null() => Value::Null,
                "n_positions" => Value::from(as_f64(&val, &what)?.round_ties_even() as i64),
                k if BOOL_KEYS.contains(&k) => Value::Bool(as_bool(&val, &what)?),
                "risk_twel_enforcer_policy" => Value::String(twel_policy(&val, pside)?),
                _ => f(as_f64(&val, &what)?),
            };
            out.insert(key.to_string(), v);
        }
        let hsl = self.hsl_policy(pside, symbol)?;
        let enabled = hsl
            .get("enabled")
            .ok_or_else(|| anyhow!("hsl policy for {pside} has no enabled"))?;
        let order_type = hsl
            .get("panic_close_order_type")
            .ok_or_else(|| anyhow!("hsl policy for {pside} has no panic_close_order_type"))?;
        out.insert("hsl_enabled".into(), enabled.clone());
        out.insert("hsl_panic_close_order_type".into(), order_type.clone());
        Ok(Value::Object(out))
    }

    /// `strategy_params_to_rust_dict(pside, symbol)`: engine spec defaults,
    /// overlaid with the side's values, overlaid with the coin override's.
    pub fn strategy_params(&self, pside: &str, symbol: Option<&str>) -> Result<Value> {
        let kind = &self.strategy_kind_name;
        let active = |side: &Value| -> Value {
            get_path(side, &["strategy", kind.as_str()])
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| Value::Object(Map::new()))
        };
        let side_cfg = active(self.side(pside)?);
        let override_cfg = symbol
            .and_then(|s| self.override_side(s, pside))
            .map(|o| {
                if o.get("strategy").is_some() {
                    active(o)
                } else {
                    o.clone()
                }
            })
            .unwrap_or(Value::Null);
        let spec = strategy_spec(self.strategy_kind);
        let mut result = Map::new();
        let mut keys: Vec<Vec<&str>> = Vec::new();
        for p in &spec.parameters {
            if p.side != pside || p.config_path.len() < 3 {
                continue;
            }
            let path: Vec<&str> = p.config_path[2..].to_vec();
            set_path(&mut result, &path, f(p.default));
            if !keys.contains(&path) {
                keys.push(path);
            }
        }
        for p in &spec.fixed_parameters {
            if p.side != pside || p.config_path.len() < 3 {
                continue;
            }
            let path: Vec<&str> = p.config_path[2..].to_vec();
            set_path(&mut result, &path, Value::String(p.default.to_string()));
            if !keys.contains(&path) {
                keys.push(path);
            }
        }
        for path in &keys {
            if let Some(v) = get_path(&override_cfg, path).or_else(|| get_path(&side_cfg, path)) {
                set_path(
                    &mut result,
                    path,
                    normalize_strategy_value(kind, path, pside, v.clone())?,
                );
            }
        }
        Ok(Value::Object(result))
    }
}

/// Override keys line 9 can match to a market: a bare, already normalized
/// coin. passivbot keeps exact market identifiers
/// (`looks_like_exact_market_identifier`) and maps the rest through its
/// symbol-to-coin map; both need the exchange's market list, which the runner
/// does not consult for keys, so such keys are refused.
fn check_override_key(key: &str) -> Result<()> {
    let exact = key.contains('/')
        || key.contains('-')
        || key.chars().all(|c| c.is_ascii_digit())
        || key
            .split_once(':')
            .is_some_and(|(a, b)| !a.is_empty() && !b.is_empty())
        || ["USDT", "USDC", "BUSD", "USD"].iter().any(|q| {
            key.find(q).is_some_and(|i| {
                i >= 1
                    && key[i + q.len()..].chars().all(|c| {
                        c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_' || c == '-'
                    })
            })
        });
    let bare = !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
    // passivbot's coin heuristic strips a `1000` denomination anywhere in the
    // key (`1000PEPE` -> `PEPE`) and a leading quote token (`USDE` -> `E`).
    let denominated = (key.len() > 4 && key.contains("1000"))
        || ["USDT", "USDC", "BUSD", "USD"]
            .iter()
            .any(|q| key.starts_with(q));
    if exact || !bare || denominated {
        bail!("coin_overrides.{key}: line 9 accepts only bare coin keys (e.g. \"BTC\", \"PEPE\")");
    }
    Ok(())
}

/// Deep overlay as `BotPolicy._portfolio_view` does it.
fn overlay(target: &mut Value, values: &Value) {
    let (Some(t), Some(v)) = (target.as_object_mut(), values.as_object()) else {
        return;
    };
    for (k, val) in v {
        match (t.get_mut(k), val) {
            (Some(existing), Value::Object(_)) if existing.is_object() => overlay(existing, val),
            _ => {
                t.insert(k.clone(), val.clone());
            }
        }
    }
}

/// `{**base, **patch}`.
fn overlay_shallow(base: &mut Value, patch: &Value) {
    if let (Some(b), Some(p)) = (base.as_object_mut(), patch.as_object()) {
        for (k, v) in p {
            b.insert(k.clone(), v.clone());
        }
    } else {
        *base = patch.clone();
    }
}

fn weights(val: &Value, what: &str, names: &[&str]) -> Result<Value> {
    let w = val
        .as_object()
        .ok_or_else(|| anyhow!("{what} must be a dict, got {val}"))?;
    let mut out = Map::new();
    for name in names {
        let v = w
            .get(*name)
            .ok_or_else(|| anyhow!("{what}.{name} missing"))?;
        out.insert(
            (*name).to_string(),
            f(as_f64(v, &format!("{what}.{name}"))?),
        );
    }
    Ok(Value::Object(out))
}

/// `config.bot.normalize_twel_enforcer_policy`.
fn twel_policy(v: &Value, pside: &str) -> Result<String> {
    let what = format!("bot.{pside}.risk.total_exposure_enforcer.policy");
    let s = v
        .as_str()
        .with_context(|| format!("{what} must be a string"))?;
    let n = s.trim().to_ascii_lowercase();
    if n != "reduce_overweight" && n != "reduce_portfolio" {
        bail!("{what} must be one of: reduce_overweight, reduce_portfolio");
    }
    Ok(n)
}

/// `_normalize_strategy_side_value`: `entry.ema_gate_mode` is trimmed and
/// lower-cased for `trailing_martingale`.
fn normalize_strategy_value(kind: &str, path: &[&str], pside: &str, v: Value) -> Result<Value> {
    if kind == "trailing_martingale" && path == ["entry", "ema_gate_mode"] {
        let what = format!("bot.{pside}.strategy.{kind}.entry.ema_gate_mode");
        let s = v
            .as_str()
            .with_context(|| format!("{what} must be a string"))?;
        let n = s.trim().to_ascii_lowercase();
        if !matches!(n.as_str(), "all" | "disabled" | "initial" | "reentry") {
            bail!("{what} must be one of: all, disabled, initial, reentry");
        }
        return Ok(Value::String(n));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/configs/v9")
    }

    fn read(name: &str) -> Value {
        let path = fixture_dir().join(name);
        let text =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        serde_json::from_str(&text).unwrap()
    }

    /// The stub market map the fixture generator gives passivbot.
    fn coin_to_symbol(coin: &str) -> Option<String> {
        match coin {
            "PEPE" => Some("1000PEPE/USDT:USDT".into()),
            "NOPE" => None,
            c => Some(format!("{c}/USDT:USDT")),
        }
    }

    /// `bot.global.enabled` is refused with passivbot's message, and a side
    /// without its own `enabled` falls to the schema default (false), never
    /// to `bot.global`.
    #[test]
    fn activation_is_never_inherited() {
        let mut config = read("example.json");
        config["bot"]["global"]["enabled"] = Value::Bool(true);
        let err = ConfigV9::new(config.clone()).unwrap_err().to_string();
        assert_eq!(err, GLOBAL_ACTIVATION_ERROR);
        config["bot"]["global"]
            .as_object_mut()
            .unwrap()
            .remove("enabled");
        config["bot"]["short"]
            .as_object_mut()
            .unwrap()
            .remove("enabled");
        let cfg = ConfigV9::new(config).unwrap();
        assert_eq!(
            cfg.global_policy().unwrap()["side_activation"]["short"],
            false
        );
    }

    #[test]
    fn hedge_mode_must_be_boolean() {
        let mut config = read("example.json");
        config["bot"]["portfolio"]["hedge_mode"] = Value::from(0);
        let cfg = ConfigV9::new(config).unwrap();
        assert!(cfg.config_hedge_mode().is_err());
    }

    /// Every case in `tests/fixtures/configs/v9`: the runner's mapping equals
    /// what passivbot v9 derived (`tools/v9_bot_params_fixtures.py`), value and
    /// JSON number type, for each side globally and per symbol.
    #[test]
    fn matches_passivbot_v9() {
        let mut cases = 0;
        for entry in std::fs::read_dir(fixture_dir()).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            let Some(case) = name.strip_suffix(".expected.json") else {
                continue;
            };
            let expected = read(&name);
            assert!(
                expected.get("error").is_none(),
                "{case}: oracle failed: {}",
                expected["error"]
            );
            let mut cfg = ConfigV9::new(read(&format!("{case}.json"))).unwrap();
            cfg.resolve_coin_overrides(coin_to_symbol).unwrap();
            assert_eq!(
                Value::Object(cfg.global_policy().unwrap()),
                expected["global_policy"],
                "{case} global_policy"
            );
            assert_eq!(
                Value::Bool(cfg.config_hedge_mode().unwrap()),
                expected["config_hedge_mode"],
                "{case} hedge_mode"
            );
            for pside in PSIDES {
                assert_eq!(
                    f(cfg.minimum_coin_age_days(pside).unwrap()),
                    expected["minimum_coin_age_days"][pside],
                    "{case} {pside} minimum_coin_age_days"
                );
            }
            for pside in PSIDES {
                for (symbol, exp) in expected[pside].as_object().unwrap() {
                    let sym = (!symbol.is_empty()).then_some(symbol.as_str());
                    let got = cfg.bot_params(pside, sym).unwrap();
                    assert_eq!(
                        got, exp["bot_params"],
                        "{case} {pside} {symbol:?} bot_params"
                    );
                    let got = cfg.strategy_params(pside, sym).unwrap();
                    assert_eq!(
                        got, exp["strategy_params"],
                        "{case} {pside} {symbol:?} strategy_params"
                    );
                }
            }
            cases += 1;
        }
        assert!(cases >= 4, "only {cases} cases found");
    }

    #[test]
    fn refuses_non_v9_and_unknown_scopes() {
        let mut c = read("example.json");
        c["config_version"] = Value::from("v8.1.0");
        assert!(ConfigV9::new(c)
            .unwrap_err()
            .to_string()
            .contains("not a v9 config"));
        let mut c = read("example.json");
        c["bot"]["extra"] = Value::Object(Map::new());
        assert!(ConfigV9::new(c)
            .unwrap_err()
            .to_string()
            .contains("bot.extra"));
    }

    #[test]
    fn round8_matches_python() {
        assert_eq!(round8(1.5 / 10.0), 0.15);
        assert_eq!(round8(1.0 / 3.0), 0.33333333);
        assert_eq!(round8(2.0 / 7.0), 0.28571429);
        assert_eq!(round8(1.0 / 512.0), 0.00195312);
        assert_eq!(round8(3.0 / 512.0), 0.00585938);
    }

    #[test]
    fn refuses_override_keys_it_cannot_match() {
        for key in [
            "BTC/USDT:USDT",
            "ETHUSDT",
            "btc",
            "1000PEPE",
            "X1000",
            "USDE",
            "BTC-PERP",
            "123",
        ] {
            let mut c = read("example.json");
            c["coin_overrides"] = serde_json::json!({key: {"bot": {}}});
            let err = ConfigV9::new(c).unwrap_err().to_string();
            assert!(err.contains("bare coin keys"), "{key}: {err}");
        }
        let mut c = read("example.json");
        c["coin_overrides"] =
            serde_json::json!({"1INCH": {"bot": {}}, "BTC": {"override_config_path": "x.json"}});
        assert!(ConfigV9::new(c)
            .unwrap_err()
            .to_string()
            .contains("override_config_path"));
    }
}
