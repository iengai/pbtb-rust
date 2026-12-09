//! Line-9 symbol universe and mode overrides: passivbot v9's
//! `refresh_approved_ignored_coins_lists`, `is_approved`,
//! `_build_live_symbol_universe`, `_orchestrator_mode_override` and
//! `_restrict_uncovered_entry_cooldowns`.
//!
//! Coin lists are explicit coin identifiers; `"all"` and coin-list files are
//! refused (line 9 reads no list files). Coins map to market symbols through
//! the caller's `coin_to_symbol` (the exchange's market list).

use super::bot_params::{ConfigV9, PSIDES};
use anyhow::{anyhow, bail, Result};
use passivbot_rust::age_admission::eligible_checked;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const STOPPING_MODES: [&str; 5] = [
    "manual",
    "panic",
    "graceful_stop",
    "tp_only",
    "tp_only_with_active_entry_cancellation",
];

fn side_idx(pside: &str) -> usize {
    usize::from(pside != "long")
}

/// `expand_PB_mode`.
pub fn expand_mode(mode: &str) -> Result<&'static str> {
    Ok(match mode.to_ascii_lowercase().as_str() {
        "gs" | "graceful_stop" | "graceful-stop" => "graceful_stop",
        "m" | "manual" => "manual",
        "n" | "normal" => "normal",
        "p" | "panic" => "panic",
        "t" | "tp" | "tp_only" | "tp-only" => "tp_only",
        _ => bail!("unknown passivbot mode {mode}"),
    })
}

/// A configured mode value: a non-empty string is a forced mode, null or an
/// empty string none.
fn forced(v: &Value, what: &str) -> Result<Option<&'static str>> {
    match v {
        Value::Null => Ok(None),
        Value::String(s) if s.is_empty() => Ok(None),
        Value::String(s) => expand_mode(s).map(Some),
        _ => bail!("{what} must be a mode string or null"),
    }
}

/// What the exchange's market list says about one symbol. The default is an
/// active, eligible market of unknown age.
#[derive(Debug, Clone, PartialEq)]
pub struct MarketInfo {
    /// `markets_dict[symbol]["active"]`.
    pub active: bool,
    /// `ineligible_symbols[symbol]` (`not swap`, `not linear`, `wrong quote`,
    /// `not active`, ...).
    pub ineligible: Option<String>,
    /// First candle / listing time (`inception_timestamp_ms`).
    pub inception_ms: Option<i64>,
}

impl Default for MarketInfo {
    fn default() -> Self {
        Self {
            active: true,
            ineligible: None,
            inception_ms: None,
        }
    }
}

/// The approved and ignored symbols of both sides.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Universe {
    pub approved: [BTreeSet<String>; 2],
    pub ignored: [BTreeSet<String>; 2],
    /// `approved_coins_minus_ignored_coins`.
    pub approved_minus_ignored: [BTreeSet<String>; 2],
    /// `bot.<side>.forager.always_include`, as symbols.
    pub always_include: [BTreeSet<String>; 2],
    /// Listed coins without a market, skipped.
    pub unmapped: Vec<String>,
}

fn coin_list<'a>(cfg: &'a ConfigV9, pside: &str, field: &str) -> Result<Vec<&'a str>> {
    let what = format!("bot.{pside}.universe.{field}");
    let v = cfg
        .side(pside)?
        .get("universe")
        .and_then(|u| u.get(field))
        .ok_or_else(|| anyhow!("{what} missing"))?;
    let items = match v {
        Value::Null => return Ok(Vec::new()),
        Value::Array(a) => a,
        Value::String(_) => {
            bail!("{what}: coin-list files and \"all\" are not supported on line 9")
        }
        _ => bail!("{what} must be a list of coins"),
    };
    let mut out = Vec::with_capacity(items.len());
    // `normalize_coins_source`: each item may hold several comma-separated
    // coins; blanks are skipped.
    for item in items {
        let text = item
            .as_str()
            .ok_or_else(|| anyhow!("{what} must hold coin strings, got {item}"))?;
        for coin in text.split(',').map(str::trim).filter(|c| !c.is_empty()) {
            let lower = coin.to_ascii_lowercase();
            if lower == "all"
                || lower.ends_with(".json")
                || lower.ends_with(".hjson")
                || lower.ends_with(".txt")
                || coin.starts_with(['.', '/', '~'])
            {
                bail!("{what}: coin-list files and \"all\" are not supported on line 9 ({coin})");
            }
            out.push(coin);
        }
    }
    Ok(out)
}

impl Universe {
    /// `refresh_approved_ignored_coins_lists` over explicit coin lists.
    /// `coin_to_symbol` must return `None` for a coin whose market fails
    /// passivbot's eligibility filter (`filter_markets`: swap, linear, the
    /// configured quote, active), as `add_to_coins_lists` drops those.
    pub fn resolve(
        cfg: &ConfigV9,
        coin_to_symbol: impl Fn(&str) -> Option<String>,
    ) -> Result<Self> {
        let mut out = Self::default();
        for pside in PSIDES {
            let i = side_idx(pside);
            for (field, set) in [
                ("approved_coins", &mut out.approved[i]),
                ("ignored_coins", &mut out.ignored[i]),
            ] {
                for coin in coin_list(cfg, pside, field)? {
                    match coin_to_symbol(coin) {
                        Some(symbol) => {
                            set.insert(symbol);
                        }
                        None => {
                            if !out.unmapped.iter().any(|c| c == coin) {
                                out.unmapped.push(coin.to_string());
                            }
                        }
                    }
                }
            }
            let what = format!("bot.{pside}.forager.always_include");
            let listed = cfg
                .side(pside)?
                .get("forager")
                .and_then(|f| f.get("always_include"))
                .and_then(Value::as_array)
                .ok_or_else(|| anyhow!("{what} must be a list"))?;
            for item in listed {
                let id = item
                    .as_str()
                    .map(str::trim)
                    .ok_or_else(|| anyhow!("{what} must hold strings, got {item}"))?;
                if id.is_empty() {
                    bail!("{what} must not hold empty identifiers");
                }
                // An exact market symbol is kept as given; a coin maps through
                // the market list (`always_include_matches`).
                if let Some(symbol) = coin_to_symbol(id) {
                    out.always_include[i].insert(symbol);
                }
                out.always_include[i].insert(id.to_string());
            }
            out.approved_minus_ignored[i] = out.approved[i]
                .difference(&out.ignored[i])
                .cloned()
                .collect();
        }
        Ok(out)
    }
}

/// Account facts the universe and the modes depend on.
#[derive(Debug, Clone, Default)]
pub struct AccountView {
    pub now_ms: u64,
    /// Symbols with a nonzero position per side (long, short).
    pub held: [BTreeSet<String>; 2],
    /// The keys of passivbot's `positions` and `open_orders`: every symbol
    /// the process has planned, held or had an order on. They only grow, so a
    /// symbol stays in the universe once it was in it.
    pub tracked: BTreeSet<String>,
    pub markets: BTreeMap<String, MarketInfo>,
}

impl AccountView {
    fn is_held(&self, pside: &str, symbol: &str) -> bool {
        self.held[side_idx(pside)].contains(symbol)
    }
}

/// Mode planning over one universe (`Passivbot` mode helpers).
pub struct Modes<'a> {
    pub cfg: &'a ConfigV9,
    pub universe: &'a Universe,
    pub account: &'a AccountView,
}

impl Modes<'_> {
    /// `get_forced_PB_mode(pside)` without a symbol: `live.modes.<pside>`.
    fn global_forced(&self, pside: &str) -> Result<Option<&'static str>> {
        let key = format!("forced_mode_{pside}");
        forced(self.cfg.live_value(&key)?, &format!("live.modes.{pside}"))
    }

    /// `config_get(["live", "modes", pside], symbol)`, expanded: a coin
    /// override that authors the key (even as null) wins.
    fn configured_mode(&self, pside: &str, symbol: &str) -> Result<Option<&'static str>> {
        if let Some(modes) = self
            .cfg
            .symbol_override(symbol)
            .and_then(|o| o.get("live"))
            .and_then(|l| l.get("modes"))
        {
            if let Some(v) = modes.get(pside) {
                return forced(v, &format!("coin_overrides.{symbol}.live.modes.{pside}"));
            }
        }
        self.global_forced(pside)
    }

    /// `side_enabled(config, pside)`.
    fn side_enabled(&self, pside: &str) -> Result<bool> {
        match self.cfg.side(pside)?.get("enabled") {
            Some(Value::Bool(b)) => Ok(*b),
            _ => bail!("bot.{pside}.enabled must be a boolean"),
        }
    }

    /// `_pside_blocks_new_entries`.
    pub fn side_blocks_new_entries(&self, pside: &str) -> Result<bool> {
        Ok(!self.side_enabled(pside)?
            || self
                .global_forced(pside)?
                .is_some_and(|m| STOPPING_MODES.contains(&m)))
    }

    /// `is_approved(pside, symbol)`: approved, not ignored, and (held or old
    /// enough by the engine's coin-age predicate).
    pub fn is_approved(&self, pside: &str, symbol: &str) -> Result<bool> {
        let i = side_idx(pside);
        if !self.universe.approved_minus_ignored[i].contains(symbol)
            || self.universe.ignored[i].contains(symbol)
        {
            return Ok(false);
        }
        if self.account.is_held(pside, symbol) {
            return Ok(true);
        }
        let inception = self
            .account
            .markets
            .get(symbol)
            .and_then(|m| m.inception_ms)
            .and_then(|t| u64::try_from(t).ok());
        eligible_checked(
            self.account.now_ms,
            inception,
            self.cfg.minimum_coin_age_days(pside)?,
        )
        .map_err(|e| anyhow!("bot.{pside}.universe.minimum_coin_age_days: {e}"))
    }

    /// `_build_live_symbol_universe`, sorted.
    pub fn live_symbols(&self) -> Result<Vec<String>> {
        let mut out: BTreeSet<String> = BTreeSet::new();
        for held in &self.account.held {
            out.extend(held.iter().cloned());
        }
        out.extend(self.account.tracked.iter().cloned());
        out.extend(self.cfg.override_symbols().map(str::to_string));
        for pside in PSIDES {
            if self.side_blocks_new_entries(pside)? {
                continue;
            }
            for symbol in &self.universe.approved_minus_ignored[side_idx(pside)] {
                if self.is_approved(pside, symbol)? {
                    out.insert(symbol.clone());
                }
            }
        }
        Ok(out.into_iter().collect())
    }

    /// `_apply_entry_eligibility_mode`: a symbol outside the entry universe
    /// gets `live.modes.disapproved_position` unless already stopping.
    fn entry_eligibility(
        &self,
        pside: &str,
        symbol: &str,
        mode: Option<&'static str>,
    ) -> Result<Option<String>> {
        if self.is_approved(pside, symbol)? {
            return Ok(mode.map(str::to_string));
        }
        if mode.is_some_and(|m| STOPPING_MODES.contains(&m)) {
            return Ok(mode.map(str::to_string));
        }
        match self.cfg.live_value("disapproved_position_mode")? {
            Value::String(s) => Ok(Some(s.clone())),
            v => bail!("live.modes.disapproved_position must be a mode string, got {v}"),
        }
    }

    /// `_orchestrator_mode_override(pside, symbol)` (no runtime-forced modes).
    pub fn mode_override(&self, pside: &str, symbol: &str) -> Result<Option<String>> {
        if let Some(mode) = self.configured_mode(pside, symbol)? {
            return self.entry_eligibility(pside, symbol, Some(mode));
        }
        let market = self.account.markets.get(symbol);
        if !market.is_none_or(|m| m.active) {
            return Ok(Some("tp_only".into()));
        }
        if let Some(reason) = market.and_then(|m| m.ineligible.as_deref()) {
            if matches!(reason, "not swap" | "not linear" | "wrong quote") {
                return Ok(Some("manual".into()));
            }
            if reason == "not active" || self.account.is_held(pside, symbol) {
                return Ok(Some("tp_only".into()));
            }
            return Ok(Some("manual".into()));
        }
        if self.universe.always_include[side_idx(pside)].contains(symbol) {
            return self.entry_eligibility(pside, symbol, Some("normal"));
        }
        self.entry_eligibility(pside, symbol, None)
    }

    /// `_build_orchestrator_mode_overrides` for `symbols`: per side, symbol ->
    /// mode override.
    pub fn mode_overrides(
        &self,
        symbols: &[String],
    ) -> Result<[BTreeMap<String, Option<String>>; 2]> {
        let mut out: [BTreeMap<String, Option<String>>; 2] = Default::default();
        for pside in PSIDES {
            for symbol in symbols {
                out[side_idx(pside)].insert(symbol.clone(), self.mode_override(pside, symbol)?);
            }
        }
        Ok(out)
    }

    /// `_entry_cooldown_fill_lookback_minutes(_entry_cooldown_horizon(...))`.
    pub fn cooldown_lookback_minutes(&self, pside: &str, symbol: &str) -> Result<u64> {
        let s = Some(symbol);
        let num = |key: &str| -> Result<Option<f64>> {
            let v = self.cfg.bp(pside, key, s)?;
            if v.is_null() {
                return Ok(None);
            }
            v.as_f64()
                .map(Some)
                .ok_or_else(|| anyhow!("bot.{pside}.{key} must be a number"))
        };
        let base = num("risk_entry_cooldown_minutes")?.unwrap_or(0.0);
        let min = num("entry_cooldown_min_duration_minutes")?.unwrap_or(0.0);
        let max = num("entry_cooldown_max_duration_minutes")?;
        let weights = self.cfg.bp(pside, "entry_cooldown_weights_minutes", s)?;
        let any_weight = weights
            .as_object()
            .ok_or_else(|| anyhow!("bot.{pside}.entry_cooldown_weights_minutes must be an object"))?
            .values()
            .any(|w| w.as_f64().is_some_and(|w| w != 0.0));
        // `maximum_duration`.
        let horizon = if any_weight {
            max.ok_or_else(|| anyhow!("bot.{pside}.entry_cooldown_max_duration_minutes must be finite when modifiers are enabled"))?
        } else {
            base.max(min).min(max.unwrap_or(f64::INFINITY))
        };
        Ok(if horizon <= 0.0 {
            0
        } else if horizon < 1.0 {
            1
        } else {
            horizon.ceil() as u64 + 1
        })
    }

    /// `_restrict_uncovered_entry_cooldowns`: a side whose entry cooldown
    /// looks back further than the confirmed fill history may not open new
    /// entries (`tp_only`). `history_ready(minutes)` says whether the fill
    /// history covers the last `minutes`.
    pub fn restrict_uncovered_entry_cooldowns(
        &self,
        symbols: &[String],
        modes: &mut [BTreeMap<String, Option<String>>; 2],
        mut history_ready: impl FnMut(u64) -> bool,
    ) -> Result<Vec<(String, &'static str)>> {
        let mut readiness: BTreeMap<u64, bool> = BTreeMap::new();
        let mut blocked = Vec::new();
        for symbol in symbols {
            for pside in PSIDES {
                let i = side_idx(pside);
                let mode = modes[i].get(symbol).cloned().flatten();
                if mode.as_deref().is_some_and(|m| {
                    matches!(
                        m,
                        "panic" | "manual" | "tp_only" | "tp_only_with_active_entry_cancellation"
                    )
                }) {
                    continue;
                }
                let minutes = self.cooldown_lookback_minutes(pside, symbol)?;
                if minutes == 0 {
                    continue;
                }
                let ready = *readiness
                    .entry(minutes)
                    .or_insert_with(|| history_ready(minutes));
                if !ready {
                    modes[i].insert(symbol.clone(), Some("tp_only".into()));
                    blocked.push((symbol.clone(), pside));
                }
            }
        }
        Ok(blocked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn tm_value() -> Value {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/configs/fake_v9/tm.json");
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn to_symbol(c: &str) -> Option<String> {
        match c {
            "PEPE" => Some("1000PEPE/USDT:USDT".into()),
            "NOPE" => None,
            c => Some(format!("{c}/USDT:USDT")),
        }
    }

    fn cfg(edit: impl FnOnce(&mut Value)) -> ConfigV9 {
        let mut v = tm_value();
        edit(&mut v);
        let mut cfg = ConfigV9::new(v).unwrap();
        cfg.resolve_coin_overrides(to_symbol).unwrap();
        cfg
    }

    fn view(markets: &[(&str, MarketInfo)]) -> AccountView {
        AccountView {
            now_ms: 1_761_264_000_000,
            markets: markets
                .iter()
                .map(|(s, m)| (s.to_string(), m.clone()))
                .collect(),
            ..Default::default()
        }
    }

    fn active() -> MarketInfo {
        MarketInfo::default()
    }

    #[test]
    fn coin_lists_are_explicit() {
        let c = cfg(|v| {
            v["bot"]["global"]["universe"]["approved_coins"] =
                json!(["ADA, PEPE", " NOPE", "BTC", ""]);
            v["bot"]["global"]["universe"]["ignored_coins"] = json!(["BTC"]);
            v["bot"]["global"]["forager"]["always_include"] = json!([" PEPE"]);
        });
        let u = Universe::resolve(&c, to_symbol).unwrap();
        let want: BTreeSet<String> = ["ADA/USDT:USDT", "1000PEPE/USDT:USDT"]
            .map(String::from)
            .into();
        assert_eq!(u.approved_minus_ignored[0], want);
        assert_eq!(u.unmapped, ["NOPE"]);
        assert!(u.always_include[0].contains("1000PEPE/USDT:USDT"));
        for bad in [
            json!("all"),
            json!(["all"]),
            json!(["coins.json"]),
            json!("./list.txt"),
        ] {
            let c = cfg(|v| v["bot"]["global"]["universe"]["approved_coins"] = bad.clone());
            assert!(Universe::resolve(&c, to_symbol).is_err(), "{bad}");
        }
    }

    #[test]
    fn modes_follow_passivbot() {
        let c = cfg(|v| {
            v["bot"]["global"]["universe"]["approved_coins"] = json!(["ADA", "BTC"]);
            v["bot"]["global"]["universe"]["minimum_coin_age_days"] = json!(30);
            v["coin_overrides"] = json!({"BTC": {"live": {"modes": {"long": "tp"}}}});
        });
        let u = Universe::resolve(&c, to_symbol).unwrap();
        let old = MarketInfo {
            inception_ms: Some(1_700_000_000_000),
            ..active()
        };
        let mut a = view(&[
            ("ADA/USDT:USDT", old.clone()),
            ("BTC/USDT:USDT", old.clone()),
            ("ETH/USDT:USDT", old.clone()),
            (
                "SOL/USDT:USDT",
                MarketInfo {
                    active: false,
                    ..old.clone()
                },
            ),
            (
                "XRP/USDT:USDT",
                MarketInfo {
                    ineligible: Some("wrong quote".into()),
                    ..old
                },
            ),
            ("DOGE/USDT:USDT", active()),
        ]);
        a.held[0].insert("ETH/USDT:USDT".into());
        let m = Modes {
            cfg: &c,
            universe: &u,
            account: &a,
        };
        let mode = |s: &str| m.mode_override("long", &format!("{s}/USDT:USDT")).unwrap();
        assert_eq!(mode("ADA"), None);
        assert_eq!(mode("BTC").as_deref(), Some("tp_only"));
        // Held but not approved: the disapproved-position mode.
        assert_eq!(mode("ETH").as_deref(), Some("graceful_stop"));
        assert_eq!(mode("SOL").as_deref(), Some("tp_only"));
        assert_eq!(mode("XRP").as_deref(), Some("manual"));
        // DOGE has no inception: too young for a 30-day minimum and flat.
        assert!(!m.is_approved("long", "DOGE/USDT:USDT").unwrap());
        // Held ETH, override BTC, approved ADA; short is disabled in tm.
        assert_eq!(
            m.live_symbols().unwrap(),
            ["ADA/USDT:USDT", "BTC/USDT:USDT", "ETH/USDT:USDT"]
        );
        // ETH closes: it stays in the universe on the disapproved mode.
        let mut closed = a.clone();
        closed.held[0].clear();
        closed.tracked.insert("ETH/USDT:USDT".into());
        let m = Modes {
            cfg: &c,
            universe: &u,
            account: &closed,
        };
        assert!(m
            .live_symbols()
            .unwrap()
            .contains(&"ETH/USDT:USDT".to_string()));
        assert_eq!(
            m.mode_override("long", "ETH/USDT:USDT").unwrap().as_deref(),
            Some("graceful_stop")
        );
    }

    #[test]
    fn a_global_forced_mode_blocks_new_entries() {
        let c = cfg(|v| v["live"]["modes"]["long"] = json!("gs"));
        let u = Universe::resolve(&c, to_symbol).unwrap();
        let a = view(&[("ADA/USDT:USDT", active())]);
        let m = Modes {
            cfg: &c,
            universe: &u,
            account: &a,
        };
        assert!(m.side_blocks_new_entries("long").unwrap());
        assert!(m.live_symbols().unwrap().is_empty());
        assert_eq!(
            m.mode_override("long", "ADA/USDT:USDT").unwrap().as_deref(),
            Some("graceful_stop")
        );
    }

    #[test]
    fn uncovered_cooldowns_stop_open_sides() {
        let c = cfg(|_| {});
        let u = Universe::resolve(&c, to_symbol).unwrap();
        let a = view(&[("ADA/USDT:USDT", active())]);
        let m = Modes {
            cfg: &c,
            universe: &u,
            account: &a,
        };
        // tm: weights set, max 360 minutes -> 361 minutes of history.
        assert_eq!(
            m.cooldown_lookback_minutes("long", "ADA/USDT:USDT")
                .unwrap(),
            361
        );
        let symbols = vec!["ADA/USDT:USDT".to_string()];
        let mut modes = m.mode_overrides(&symbols).unwrap();
        modes[1].insert(symbols[0].clone(), Some("manual".into()));
        let mut asked = Vec::new();
        let blocked = m
            .restrict_uncovered_entry_cooldowns(&symbols, &mut modes, |mins| {
                asked.push(mins);
                false
            })
            .unwrap();
        assert_eq!(blocked, [(symbols[0].clone(), "long")]);
        assert_eq!(modes[0][&symbols[0]].as_deref(), Some("tp_only"));
        assert_eq!(modes[1][&symbols[0]].as_deref(), Some("manual"));
        assert_eq!(asked, [361]);
    }
}
