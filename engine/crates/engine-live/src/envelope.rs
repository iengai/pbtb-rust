//! The platform's bot config envelope and API-key file, as the pbtb-rust
//! control plane writes them to S3 (`docs/data-model.md` there).
//!
//! The envelope is the platform's: `engine` names the line, `pbtb` holds the
//! platform's metadata, `live.user` names the entry in `api-keys.json`, and
//! `paper` tunes the simulated account. `strategy` is the engine's own
//! [`StrategyConfig`], read as is.

use engine_core::domain::strategy::StrategyConfig;
use serde::Deserialize;
use serde_json::Value;

/// The line this build runs.
pub const ENGINE_NAME: &str = "pbtb";
pub const ENGINE_MAJOR: u64 = 1;

/// The API key that marks a paper account; its secret is the start balance.
pub const PAPER_API_KEY: &str = "paper";
pub const DEFAULT_PAPER_BALANCE: f64 = 1000.0;

#[derive(Debug, thiserror::Error)]
pub enum EnvelopeError {
    #[error("config: {0}")]
    Config(String),
    #[error("api keys: {0}")]
    Keys(String),
}

/// Simulated-account parameters. The defaults are the backtester's, so a
/// paper run and a backtest of the same period price fills alike.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PaperParams {
    pub maker_fee: f64,
    pub taker_fee: f64,
    /// Adverse price impact on market and stop fills, as a fraction.
    pub slippage: f64,
    /// Opening orders below this notional are skipped.
    pub min_notional: f64,
    /// A held symbol with no 1h bar for this long is closed at its last price.
    pub stale_close_hours: f64,
    /// Completed 1h bars fed to the indicators before the first decision.
    pub warmup_hours: u32,
    /// Maintenance margin as a fraction of notional; the account is
    /// liquidated when equity falls to it.
    pub maintenance_margin_rate: f64,
}

impl Default for PaperParams {
    fn default() -> Self {
        Self {
            maker_fee: 0.0002,
            taker_fee: 0.00055,
            slippage: 0.0,
            min_notional: 0.0,
            stale_close_hours: 24.0,
            warmup_hours: 2000,
            maintenance_margin_rate: 0.01,
        }
    }
}

/// `live.real_money`: the config's own consent to trade a real exchange key.
/// A config without it runs on a paper key only, so a paper template put on
/// a real bot refuses to start.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RealMoney {
    /// Cross leverage set on every symbol, capped at the exchange's maximum.
    /// It decides the margin the resting ladder locks up, not the exposure.
    pub leverage: u32,
}

/// What the runner reads out of the bot's config.
#[derive(Clone, Debug)]
pub struct BotConfig {
    pub user: String,
    pub strategy: StrategyConfig,
    pub paper: PaperParams,
    pub real_money: Option<RealMoney>,
}

/// How the bot trades, from its API-key entry.
#[derive(Clone, PartialEq)]
pub enum Mode {
    Paper { balance: f64 },
    Live { key: String, secret: String },
}

pub fn parse_config(text: &str) -> Result<BotConfig, EnvelopeError> {
    let doc: Value =
        serde_json::from_str(text).map_err(|e| EnvelopeError::Config(format!("not JSON: {e}")))?;
    let engine = doc.get("engine").ok_or_else(|| {
        EnvelopeError::Config("no `engine` object: not a pbtb engine config".into())
    })?;
    let name = engine.get("name").and_then(Value::as_str);
    let major = engine.get("major").and_then(Value::as_u64);
    if name != Some(ENGINE_NAME) || major != Some(ENGINE_MAJOR) {
        return Err(EnvelopeError::Config(format!(
            "engine {engine} is not {ENGINE_NAME} line {ENGINE_MAJOR}, the line this build runs"
        )));
    }
    let user = doc
        .pointer("/live/user")
        .and_then(Value::as_str)
        .filter(|u| !u.trim().is_empty())
        .ok_or_else(|| EnvelopeError::Config("live.user is missing".into()))?
        .to_string();
    let strategy_doc = doc
        .get("strategy")
        .ok_or_else(|| EnvelopeError::Config("no `strategy` object".into()))?;
    let strategy: StrategyConfig = serde_json::from_value(strategy_doc.clone())
        .map_err(|e| EnvelopeError::Config(format!("strategy: {e}")))?;
    strategy
        .validate()
        .map_err(|e| EnvelopeError::Config(format!("strategy: {}", e.0)))?;
    let paper = match doc.get("paper") {
        None | Some(Value::Null) => PaperParams::default(),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| EnvelopeError::Config(format!("paper: {e}")))?,
    };
    let real_money = match doc.pointer("/live/real_money") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let r: RealMoney = serde_json::from_value(v.clone())
                .map_err(|e| EnvelopeError::Config(format!("live.real_money: {e}")))?;
            if r.leverage == 0 {
                return Err(EnvelopeError::Config(
                    "live.real_money.leverage must be > 0".into(),
                ));
            }
            Some(r)
        }
    };
    Ok(BotConfig {
        user,
        strategy,
        paper,
        real_money,
    })
}

/// The mode the `user` entry of `api-keys.json` stands for. A key typed
/// `Paper` is still one; a secret that is not a positive number starts the
/// account at [`DEFAULT_PAPER_BALANCE`], as the rs runner does.
pub fn parse_mode(keys_text: &str, user: &str) -> Result<Mode, EnvelopeError> {
    let doc: Value = serde_json::from_str(keys_text)
        .map_err(|e| EnvelopeError::Keys(format!("not JSON: {e}")))?;
    let entry = doc
        .get(user)
        .ok_or_else(|| EnvelopeError::Keys(format!("no entry for {user:?}")))?;
    let key = entry.get("key").and_then(Value::as_str).unwrap_or_default();
    let secret = entry
        .get("secret")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if !key.trim().eq_ignore_ascii_case(PAPER_API_KEY) {
        if key.trim().is_empty() || secret.is_empty() {
            return Err(EnvelopeError::Keys(format!(
                "{user:?} has no key or no secret"
            )));
        }
        let exchange = entry.get("exchange").and_then(Value::as_str);
        if exchange.is_some_and(|e| e != "bybit") {
            return Err(EnvelopeError::Keys(format!(
                "{user:?} is not a bybit account"
            )));
        }
        return Ok(Mode::Live {
            key: key.trim().to_string(),
            secret: secret.to_string(),
        });
    }
    let balance = secret
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(DEFAULT_PAPER_BALANCE);
    Ok(Mode::Paper { balance })
}

/// Why a config cannot trade a real key: a rule written only for paper
/// accounts.
pub fn paper_only(cfg: &StrategyConfig) -> Option<&'static str> {
    let spike = cfg.entry.spike.as_ref()?;
    spike
        .squeeze_guard
        .and_then(|g| g.release)
        .map(|_| "entry.spike.squeeze_guard.release is for paper accounts only")
}

#[cfg(test)]
mod paper_only_tests {
    use super::*;

    #[test]
    fn a_real_key_refuses_a_squeeze_release() {
        let cfg = |guard: serde_json::Value| {
            let v = serde_json::json!({
                "version": 1, "name": "t", "side": "short",
                "features": {}, "universe": {}, "score": { "terms": [] },
                "entry": { "top_n": 1, "spike": {
                    "rise": 0.12, "window_seconds": 540, "check_seconds": 2, "delay_seconds": 4,
                    "squeeze_guard": guard } },
                "ladder": { "initial": { "balance_fraction": 0.15 }, "max_legs": 1 },
                "exit": { "scale_out": { "step": 0.025, "parts": 2, "readd": 0.015 } },
                "risk": { "max_positions": 6 }
            });
            StrategyConfig::from_json(&v.to_string()).unwrap()
        };
        let plain = cfg(serde_json::json!({ "max_index_discount": 0.01 }));
        assert_eq!(paper_only(&plain), None);
        let release = cfg(serde_json::json!({ "max_index_discount": 0.01,
            "release": { "min_funding": -0.0001, "max_wait_hours": 168 } }));
        assert!(paper_only(&release).is_some_and(|e| e.contains("release")));
        for bad in [
            serde_json::json!({ "min_funding": -0.0001, "max_wait_hours": 0 }),
            serde_json::json!({ "min_funding": -0.0001 }),
            serde_json::json!({ "min_funding": -0.0001, "max_wait_hours": 1, "x": 1 }),
        ] {
            let v = serde_json::json!({
                "version": 1, "name": "t", "side": "short",
                "features": {}, "universe": {}, "score": { "terms": [] },
                "entry": { "top_n": 1, "spike": {
                    "rise": 0.12, "window_seconds": 540, "check_seconds": 2, "delay_seconds": 4,
                    "squeeze_guard": { "max_index_discount": 0.01, "release": bad } } },
                "ladder": { "initial": { "balance_fraction": 0.15 }, "max_legs": 1 },
                "exit": { "scale_out": { "step": 0.025, "parts": 2, "readd": 0.015 } },
                "risk": { "max_positions": 6 }
            });
            assert!(StrategyConfig::from_json(&v.to_string()).is_err());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strategy() -> Value {
        serde_json::from_str(include_str!("../../../configs/example_short_ladder.json")).unwrap()
    }

    fn envelope(strategy: Value) -> String {
        serde_json::json!({
            "engine": {"name": "pbtb", "major": 1},
            "pbtb": {"name": "example_short_ladder", "exchange": "bybit"},
            "live": {"user": "bot1"},
            "strategy": strategy,
        })
        .to_string()
    }

    #[test]
    fn reads_the_envelope_with_backtest_defaults() {
        let cfg = parse_config(&envelope(strategy())).unwrap();
        assert_eq!(cfg.user, "bot1");
        assert_eq!(cfg.strategy.name, "example_short_ladder");
        assert_eq!(cfg.paper, PaperParams::default());
    }

    #[test]
    fn refuses_another_line_or_a_passivbot_config() {
        let other = envelope(strategy()).replace("\"major\":1", "\"major\":2");
        assert!(parse_config(&other).is_err());
        assert!(parse_config(r#"{"config_version":"v9.0.0","live":{"user":"b"}}"#).is_err());
    }

    #[test]
    fn refuses_an_invalid_strategy() {
        let mut s = strategy();
        s["version"] = 99.into();
        let err = parse_config(&envelope(s)).unwrap_err();
        assert!(err.to_string().contains("strategy"), "{err}");
    }

    #[test]
    fn paper_key_and_balance() {
        let keys = r#"{"bot1": {"exchange": "bybit", "key": " Paper ", "secret": "300"}}"#;
        assert!(parse_mode(keys, "bot1").unwrap() == Mode::Paper { balance: 300.0 });
        let keys = r#"{"bot1": {"key": "paper", "secret": "x"}}"#;
        let default = Mode::Paper {
            balance: DEFAULT_PAPER_BALANCE,
        };
        assert!(parse_mode(keys, "bot1").unwrap() == default);
        let keys = r#"{"bot1": {"key": "abc", "secret": "def"}}"#;
        let live = Mode::Live {
            key: "abc".into(),
            secret: "def".into(),
        };
        assert!(parse_mode(keys, "bot1").unwrap() == live);
        assert!(parse_mode(keys, "other").is_err());
        for bad in [
            r#"{"b": {"key": "abc", "secret": ""}}"#,
            r#"{"b": {"key": "", "secret": "def"}}"#,
            r#"{"b": {"exchange": "hyperliquid", "key": "abc", "secret": "def"}}"#,
        ] {
            assert!(parse_mode(bad, "b").is_err(), "{bad}");
        }
    }

    #[test]
    fn real_money_is_off_unless_the_config_says_so() {
        assert_eq!(
            parse_config(&envelope(strategy())).unwrap().real_money,
            None
        );
        let with = |v: Value| {
            let mut doc: Value = serde_json::from_str(&envelope(strategy())).unwrap();
            doc["live"]["real_money"] = v;
            parse_config(&doc.to_string())
        };
        let on = with(serde_json::json!({"leverage": 25})).unwrap();
        assert_eq!(on.real_money, Some(RealMoney { leverage: 25 }));
        assert!(with(serde_json::json!({"leverage": 0})).is_err());
        assert!(with(serde_json::json!(true)).is_err());
    }
}
