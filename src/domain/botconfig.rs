use crate::domain::ConfigTemplate;
use crate::domain::configlineage;
use crate::domain::engine::{EngineLine, EngineVersion};
use crate::domain::engineladder::{self, FullSize};
use crate::domain::error::DomainError;
use crate::domain::exchange::{Exchange, declared_exchange};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Bot type enumeration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum BotType {
    #[default]
    Passivbot,
}

/// Risk level value object containing long and short exposure limits.
/// Once constructed it is always within range [0.0, 10.0].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RiskLevel {
    pub long: f64,
    pub short: f64,
}

impl RiskLevel {
    /// Construct-validate: both long and short must be in [0.0, 10.0].
    pub fn new(long: f64, short: f64) -> Result<Self, DomainError> {
        Self::check(long)?;
        Self::check(short)?;
        Ok(Self { long, short })
    }

    fn check(value: f64) -> Result<(), DomainError> {
        // NaN / non-finite values fall outside the inclusive range and are rejected.
        if !(0.0..=10.0).contains(&value) {
            return Err(DomainError::RiskOutOfRange {
                value,
                min: 0.0,
                max: 10.0,
            });
        }
        Ok(())
    }
}

/// The most a config lets one side hold, all of its coins together: position
/// value over balance on passivbot, over equity on a self-built engine.
#[derive(Debug, Clone, PartialEq)]
pub struct ExposureCap {
    pub side: &'static str,
    pub limit: ExposureLimit,
}

/// Where the figure of an [`ExposureCap`] comes from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ExposureLimit {
    /// The config states it: a multiple of the account.
    Set(f64),
    /// The config states none; this is what its positions cost with every slot
    /// open and every add filled, as a multiple of the account.
    Implied(f64),
    /// As `Implied`, in USDT: orders are sized in USDT and the account's size
    /// is not known.
    ImpliedUsdt(f64),
    /// None stated and none worked out: the ladder is not readable, needs funds
    /// that are not known, or adds up to more than any account can hold.
    Unknown,
}

/// Leverage value object containing long and short leverage values.
/// Once constructed it is always within range [1.0, 125.0].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Leverage {
    pub long: f64,
    pub short: f64,
}

impl Leverage {
    /// Construct-validate: both long and short must be in [1.0, 125.0].
    pub fn new(long: f64, short: f64) -> Result<Self, DomainError> {
        Self::check(long)?;
        Self::check(short)?;
        Ok(Self { long, short })
    }

    /// Construct a leverage with long == short == v.
    pub fn uniform(v: f64) -> Result<Self, DomainError> {
        Self::new(v, v)
    }

    fn check(value: f64) -> Result<(), DomainError> {
        // NaN / non-finite values fall outside the inclusive range and are rejected.
        if !(1.0..=125.0).contains(&value) {
            return Err(DomainError::LeverageOutOfRange {
                value,
                min: 1.0,
                max: 125.0,
            });
        }
        Ok(())
    }
}

/// Coins value object containing approved coins for long and short positions
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Coins {
    pub long: Vec<String>,
    pub short: Vec<String>,
}

impl Coins {
    pub fn new(long: Vec<String>, short: Vec<String>) -> Self {
        Self { long, short }
    }

    /// Get all unique coins from both long and short
    pub fn all_coins(&self) -> Vec<String> {
        let mut all: Vec<String> = self
            .long
            .iter()
            .cloned()
            .chain(self.short.iter().cloned())
            .collect();
        all.sort();
        all.dedup();
        all
    }

    /// Check if a coin is approved for trading
    pub fn is_approved(&self, coin: &str) -> bool {
        self.long.contains(&coin.to_string()) || self.short.contains(&coin.to_string())
    }

    /// Check if empty (no coins approved)
    pub fn is_empty(&self) -> bool {
        self.long.is_empty() && self.short.is_empty()
    }
}

/// A strategy reference attached to a config: which predefined strategy
/// supplies a given side. A single-direction bot lists one; a combined bot
/// lists several (e.g. one strategy on `long`, another on `short`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyRef {
    pub name: String,
    pub side: String,
}

/// Bot configuration entity (user's bot-specific config)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotConfig {
    pub user_id: String,
    pub bot_id: String,

    /// Bot type (currently only passivbot)
    #[serde(rename = "type", default)]
    pub bot_type: BotType,

    /// Reference to the original template name
    pub template_name: String,

    /// Template version when applied
    pub template_version: Option<String>,

    /// Custom configuration data (can override template values)
    /// This contains the full passivbot configuration
    pub config_data: Value,

    pub created_at: i64,
    pub updated_at: i64,
}

/// Key of the per-side wallet-exposure limit in a passivbot config.
const EXPOSURE_KEY: &str = "total_wallet_exposure_limit";
/// Key of the v8 `risk` object under `bot.<side>`.
const RISK_KEY: &str = "risk";

/// Config paths of one side's wallet-exposure limit under both passivbot
/// schemas. v7 keeps it flat at `bot.<side>.total_wallet_exposure_limit`; v8
/// (`config_version` v8.x) nests it under `bot.<side>.risk`. A v7 config never
/// carries a `risk` object, so its presence is the schema discriminator, even
/// when a stale flat key sits beside it. Both shapes coexist in S3, so readers
/// and writers pick the path per config rather than per deployment.
struct ExposurePaths {
    side_key: &'static str,
    side: &'static str,
    flat: &'static str,
    risk: &'static str,
}

const LONG_EXPOSURE: ExposurePaths = ExposurePaths {
    side_key: "long",
    side: "bot.long",
    flat: "bot.long.total_wallet_exposure_limit",
    risk: "bot.long.risk.total_wallet_exposure_limit",
};

const SHORT_EXPOSURE: ExposurePaths = ExposurePaths {
    side_key: "short",
    side: "bot.short",
    flat: "bot.short.total_wallet_exposure_limit",
    risk: "bot.short.risk.total_wallet_exposure_limit",
};

/// A template's internal record, kept out of every bot built from it.
const LAB_KEY: &str = "lab";

/// Key of one side's wallet-exposure limit in the v9 schema, under
/// `bot.<side>.risk` (a side override) or `bot.global.risk` (the shared value).
const V9_EXPOSURE_KEY: &str = "total_wallet_exposure_limit_ratio";

/// Config paths of one side in the v9 schema: exposure is a ratio under
/// `bot.<side>.risk` that falls back to `bot.global.risk`, coins live under
/// `bot.<side>.universe` with the same fallback, and the account fields live
/// under `live.account`. v9 refuses unknown keys, so writing a v8 path into a
/// v9 config does not merely go unread, it stops the bot from starting.
struct V9Side {
    side: &'static str,
    exposure: &'static str,
    coins: &'static str,
}

const V9_LONG: V9Side = V9Side {
    side: "long",
    exposure: "bot.long.risk.total_wallet_exposure_limit_ratio",
    coins: "bot.long.universe.approved_coins",
};

const V9_SHORT: V9Side = V9Side {
    side: "short",
    exposure: "bot.short.risk.total_wallet_exposure_limit_ratio",
    coins: "bot.short.universe.approved_coins",
};

/// True for a config on engine line 9 or later. A config whose stamp does not
/// parse keeps the pre-v9 paths: launching it fails on the stamp anyway.
fn is_v9_schema(config_data: &Value) -> bool {
    EngineVersion::of_config(config_data).is_ok_and(|v| v.major() >= 9)
}

/// `config.<a>.<b>...`, or `None` where any step is missing.
fn at<'a>(config_data: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(config_data, |node, key| node.get(key))
}

/// The object at `path`, created (with every missing parent) when absent.
/// Errors when a step exists but is not an object.
fn object_at<'a>(
    config_data: &'a mut Value,
    path: &[&str],
) -> Result<&'a mut serde_json::Map<String, Value>, DomainError> {
    let mut node = config_data;
    for key in path {
        let obj = node.as_object_mut().ok_or_else(|| {
            DomainError::InvalidConfig(format!("config path before {key} is not an object"))
        })?;
        node = obj
            .entry(key.to_string())
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
    }
    node.as_object_mut().ok_or_else(|| {
        DomainError::InvalidConfig(format!("config.{} is not an object", path.join(".")))
    })
}

/// See [`BotConfig::spike_strategy`].
pub fn spike_strategy(config_data: &Value) -> Option<&Value> {
    let EngineLine::Pbtb(_) = EngineLine::of_config(config_data).ok()? else {
        return None;
    };
    let strategy = config_data.get("strategy")?;
    at(strategy, &["entry", "spike"])
        .is_some_and(Value::is_object)
        .then_some(strategy)
}

fn v9_side(side: &str) -> Result<&'static V9Side, DomainError> {
    match side {
        "long" => Ok(&V9_LONG),
        "short" => Ok(&V9_SHORT),
        other => Err(DomainError::InvalidConfig(format!("invalid side: {other}"))),
    }
}

/// A v9 `live.modes.<side>` value that leaves the side trading: unset, or
/// passivbot's `normal` (shorthand `n`), case and whitespace ignored.
fn v9_mode_is_normal(mode: Option<&Value>) -> bool {
    match mode {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => {
            let s = s.trim().to_ascii_lowercase();
            s.is_empty() || s == "n" || s == "normal"
        }
        Some(_) => false,
    }
}

impl BotConfig {
    /// Create a new BotConfig from a template.
    /// The live.user field is overridden with the bot_id so the running task
    /// reports under the correct identity.
    ///
    /// The template's `lab` block stays with the template: it is the operator's
    /// record of it (the tuning run, the internal name, the parent template),
    /// nothing a bot runs reads it, and a bot's stored config is handed back
    /// whole by `get_bot_config`.
    pub fn from_template(
        user_id: String,
        bot_id: String,
        template: &ConfigTemplate,
        timestamp: i64,
    ) -> Result<Self, DomainError> {
        let mut config_data = template.config_data.clone();
        if let Some(fields) = config_data.as_object_mut() {
            fields.remove(LAB_KEY);
        }
        let mut config = Self {
            user_id,
            bot_id: bot_id.clone(),
            bot_type: BotType::Passivbot,
            template_name: template.name.clone(),
            template_version: template.version.clone(),
            config_data,
            created_at: timestamp,
            updated_at: timestamp,
        };
        config.set_live_user(&bot_id)?;
        Ok(config)
    }

    /// This config as another bot of the same account runs it: every edit made
    /// on this bot is kept, and the config's live user (`live.user`, or
    /// `live.account.user` on v9) is the other bot.
    pub fn copy_for(&self, bot_id: &str, now: i64) -> Result<Self, DomainError> {
        let mut copy = Self {
            bot_id: bot_id.to_string(),
            created_at: now,
            updated_at: now,
            ..self.clone()
        };
        copy.set_live_user(bot_id)?;
        Ok(copy)
    }

    /// Settle the leverage this config trades a real key at. A self-built
    /// engine config needs one: it is written as `live.real_money`, without
    /// which the engine refuses a real key. A passivbot config carries its own,
    /// so one given for it is refused rather than dropped.
    pub fn consent_to_real_money(&mut self, leverage: Option<u32>) -> Result<(), DomainError> {
        let line = self.engine_line()?;
        match (line, leverage) {
            (EngineLine::Passivbot(_), None) => Ok(()),
            (EngineLine::Passivbot(_), Some(_)) => Err(DomainError::InvalidConfig(format!(
                "a config on engine {line} carries its own leverage"
            ))),
            (EngineLine::Pbtb(_), None) => Err(DomainError::InvalidConfig(format!(
                "engine {line} needs a leverage to trade a real account"
            ))),
            (EngineLine::Pbtb(_), Some(leverage)) => {
                Leverage::uniform(f64::from(leverage))?;
                object_at(&mut self.config_data, &["live"])?.insert(
                    "real_money".to_string(),
                    serde_json::json!({ "leverage": leverage }),
                );
                Ok(())
            }
        }
    }

    /// Refuse a self-built engine config without `live.real_money` for a bot
    /// on a real key: the engine would exit at every start.
    pub fn ensure_real_money_consent(&self) -> Result<(), DomainError> {
        let line = self.engine_line()?;
        let consent = at(&self.config_data, &["live", "real_money"]).filter(|v| !v.is_null());
        if line.has_runtimes() || consent.is_some() {
            return Ok(());
        }
        Err(DomainError::InvalidConfig(format!(
            "this config is set up for paper trading on engine {line}; run it on a paper bot \
             and move that bot to live"
        )))
    }

    /// Update config data while preserving template reference
    pub fn update_config_data(&mut self, new_data: Value, timestamp: i64) {
        self.config_data = new_data;
        self.updated_at = timestamp;
    }

    /// Get risk level from config data: the wallet-exposure limit of each side,
    /// read from whichever schema the config uses (see `ExposurePaths`).
    pub fn risk_level(&self) -> Result<RiskLevel, DomainError> {
        self.ensure_passivbot("risk level")?;
        if is_v9_schema(&self.config_data) {
            return RiskLevel::new(
                self.v9_side_exposure(&V9_LONG)?,
                self.v9_side_exposure(&V9_SHORT)?,
            );
        }
        let long = self.side_exposure(&LONG_EXPOSURE)?;
        let short = self.side_exposure(&SHORT_EXPOSURE)?;
        RiskLevel::new(long, short)
    }

    /// The exposure cap of each side the config trades: the risk level on
    /// passivbot, `strategy.risk.max_total_exposure` on a self-built engine,
    /// where it is optional and what the ladder adds up to stands in for it.
    /// `funds` is the account's size in USDT where it is known, for a ladder
    /// sized in USDT. A side that opens nothing new (switched off, or
    /// capped at zero) is left out.
    pub fn exposure_caps(&self, funds: Option<f64>) -> Result<Vec<ExposureCap>, DomainError> {
        let caps = if let EngineLine::Pbtb(_) = self.engine_line()? {
            const CAP: &str = "strategy.risk.max_total_exposure";
            let limit = at(
                &self.config_data,
                &["strategy", "risk", "max_total_exposure"],
            )
            .filter(|v| !v.is_null())
            .map(|v| v.as_f64().ok_or(DomainError::MissingConfigPath(CAP)))
            .transpose()?;
            let limit = match limit {
                Some(cap) => ExposureLimit::Set(cap),
                None => at(&self.config_data, &["strategy"])
                    .and_then(|s| engineladder::full_size(s, funds))
                    .map_or(ExposureLimit::Unknown, |full| match full {
                        FullSize::Times(t) => ExposureLimit::Implied(t),
                        FullSize::Usdt(u) => ExposureLimit::ImpliedUsdt(u),
                    }),
            };
            [("long", limit), ("short", limit)]
        } else {
            let risk = self.risk_level()?;
            [
                ("long", ExposureLimit::Set(risk.long)),
                ("short", ExposureLimit::Set(risk.short)),
            ]
        };
        Ok(caps
            .into_iter()
            .filter(|(side, limit)| self.side_enabled(side) && *limit != ExposureLimit::Set(0.0))
            .map(|(side, limit)| ExposureCap { side, limit })
            .collect())
    }

    /// See [`configlineage::fingerprint`]: equal to the template's for as
    /// long as nothing that trades was changed on the bot or in the template.
    pub fn fingerprint(&self) -> String {
        configlineage::fingerprint(&self.config_data)
    }

    /// The `strategy` block of a self-built engine config that opens by
    /// `entry.spike`; `None` on any other strategy. It is the strategy's
    /// parameters: for the operator alone.
    pub fn spike_strategy(&self) -> Option<&Value> {
        spike_strategy(&self.config_data)
    }

    /// Wallet-exposure limit of one side. A `risk` object under `bot.<side>`
    /// selects the v8 path; otherwise the flat v7 key is read. The error names
    /// the path that was actually looked up.
    fn side_exposure(&self, paths: &ExposurePaths) -> Result<f64, DomainError> {
        let side = self
            .config_data
            .get("bot")
            .and_then(|bot| bot.get(paths.side_key));
        let (holder, path) = match side.and_then(|s| s.get(RISK_KEY)).filter(|r| r.is_object()) {
            Some(risk) => (Some(risk), paths.risk),
            None => (side, paths.flat),
        };
        holder
            .and_then(|h| h.get(EXPOSURE_KEY))
            .and_then(|v| v.as_f64())
            .ok_or(DomainError::MissingConfigPath(path))
    }

    /// v9 exposure of one side: the side's own ratio when it sets one, else
    /// the shared `bot.global.risk` value it inherits.
    fn v9_side_exposure(&self, side: &V9Side) -> Result<f64, DomainError> {
        at(
            &self.config_data,
            &["bot", side.side, "risk", V9_EXPOSURE_KEY],
        )
        .and_then(Value::as_f64)
        .or_else(|| {
            at(
                &self.config_data,
                &["bot", "global", "risk", V9_EXPOSURE_KEY],
            )
            .and_then(Value::as_f64)
        })
        .ok_or(DomainError::MissingConfigPath(side.exposure))
    }

    /// Get leverage from config data: `live.leverage`, or
    /// `live.account.leverage` on v9. Uses the same value for both sides.
    pub fn leverage(&self) -> Result<Leverage, DomainError> {
        self.ensure_passivbot("leverage")?;
        if is_v9_schema(&self.config_data) {
            let value = at(&self.config_data, &["live", "account", "leverage"])
                .and_then(Value::as_f64)
                .ok_or(DomainError::MissingConfigPath("live.account.leverage"))?;
            return Leverage::uniform(value);
        }
        let leverage_value = self
            .config_data
            .get("live")
            .and_then(|live| live.get("leverage"))
            .and_then(|v| v.as_f64())
            .ok_or(DomainError::MissingConfigPath("live.leverage"))?;

        Leverage::uniform(leverage_value)
    }

    /// Get approved coins from config data
    /// Extracts from config["live"]["approved_coins"]["long"] and
    /// config["live"]["approved_coins"]["short"]
    pub fn coins(&self) -> Result<Coins, DomainError> {
        self.ensure_passivbot("the coin list")?;
        if is_v9_schema(&self.config_data) {
            return Ok(Coins::new(
                self.v9_side_coins(&V9_LONG)?,
                self.v9_side_coins(&V9_SHORT)?,
            ));
        }
        let long_coins = self
            .config_data
            .get("live")
            .and_then(|live| live.get("approved_coins"))
            .and_then(|approved| approved.get("long"))
            .and_then(|v| v.as_array())
            .ok_or(DomainError::MissingConfigPath("live.approved_coins.long"))?
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect::<Vec<String>>();

        let short_coins = self
            .config_data
            .get("live")
            .and_then(|live| live.get("approved_coins"))
            .and_then(|approved| approved.get("short"))
            .and_then(|v| v.as_array())
            .ok_or(DomainError::MissingConfigPath("live.approved_coins.short"))?
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect::<Vec<String>>();

        Ok(Coins::new(long_coins, short_coins))
    }

    /// v9 approved coins of one side: the side's own list when it sets one,
    /// else the `bot.global.universe` list. A source given as a file path
    /// (a string) is not a list this service can show or edit.
    fn v9_side_coins(&self, side: &V9Side) -> Result<Vec<String>, DomainError> {
        let own = at(
            &self.config_data,
            &["bot", side.side, "universe", "approved_coins"],
        )
        .filter(|v| !v.is_null());
        let source = own
            .or_else(|| {
                at(
                    &self.config_data,
                    &["bot", "global", "universe", "approved_coins"],
                )
            })
            .and_then(Value::as_array)
            .ok_or(DomainError::MissingConfigPath(side.coins))?;
        Ok(source
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect())
    }

    /// Update risk level in config data, writing each side's wallet-exposure
    /// limit at the path its schema uses (see `ExposurePaths`). On v9 each
    /// side gets its own `bot.<side>.risk` ratio, which overrides the shared
    /// one for that side only.
    pub fn set_risk_level(&mut self, risk_level: &RiskLevel) -> Result<(), DomainError> {
        self.ensure_passivbot("risk level")?;
        if is_v9_schema(&self.config_data) {
            for (side, value) in [(&V9_LONG, risk_level.long), (&V9_SHORT, risk_level.short)] {
                object_at(&mut self.config_data, &["bot", side.side, "risk"])?
                    .insert(V9_EXPOSURE_KEY.to_string(), serde_json::json!(value));
            }
            return Ok(());
        }
        let bot = self
            .config_data
            .get_mut("bot")
            .ok_or(DomainError::MissingConfigPath("bot"))?;
        Self::set_side_exposure(bot, &LONG_EXPOSURE, risk_level.long)?;
        Self::set_side_exposure(bot, &SHORT_EXPOSURE, risk_level.short)?;
        Ok(())
    }

    /// Write one side's wallet-exposure limit. With a `risk` object present
    /// (v8) the value goes under it and any flat copy is removed: the v8 engine
    /// still honours a flat key left beside `risk.*`, so keeping both would
    /// leave the effective limit ambiguous. Without one (v7) the flat key is
    /// written and no `risk` object is created, so a v7 config stays v7.
    fn set_side_exposure(
        bot: &mut Value,
        paths: &ExposurePaths,
        value: f64,
    ) -> Result<(), DomainError> {
        let side = bot
            .get_mut(paths.side_key)
            .and_then(|s| s.as_object_mut())
            .ok_or(DomainError::MissingConfigPath(paths.side))?;
        match side.get_mut(RISK_KEY).and_then(|r| r.as_object_mut()) {
            Some(risk) => {
                risk.insert(EXPOSURE_KEY.to_string(), serde_json::json!(value));
                side.remove(EXPOSURE_KEY);
            }
            None => {
                side.insert(EXPOSURE_KEY.to_string(), serde_json::json!(value));
            }
        }
        Ok(())
    }

    /// Update leverage in config data
    pub fn set_leverage(&mut self, leverage: &Leverage) -> Result<(), DomainError> {
        self.ensure_passivbot("leverage")?;
        if is_v9_schema(&self.config_data) {
            // v9 types leverage as an integer and rejects a float; round up so
            // the exchange never caps a position below the exposure limit.
            let whole = leverage.long.ceil() as u64;
            object_at(&mut self.config_data, &["live", "account"])?
                .insert("leverage".to_string(), serde_json::json!(whole));
            return Ok(());
        }
        // For passivbot, we typically use a single leverage value
        // We'll use the long value as the primary leverage
        let live = self
            .config_data
            .get_mut("live")
            .ok_or(DomainError::MissingConfigPath("live"))?;

        live["leverage"] = serde_json::json!(leverage.long);

        Ok(())
    }

    /// Apply a risk level and derive the leverage from it.
    ///
    /// This is the single place the "leverage = max(long, short) + 1" policy
    /// lives. It sets the risk level, derives a uniform leverage, sets it, and
    /// bumps `updated_at`.
    pub fn apply_risk_level(&mut self, risk: &RiskLevel, now: i64) -> Result<(), DomainError> {
        self.ensure_passivbot("risk level")?;
        self.set_risk_level(risk)?;
        // Derived leverage = max(long, short) + 1.0. For any valid RiskLevel
        // (both in [0.0, 10.0]) this lands in [1.0, 11.0], which is inside
        // Leverage's allowed [1.0, 125.0] range, so the `?` below cannot fail
        // today. This couples the two value objects' ranges implicitly: if the
        // RiskLevel range is widened, revisit whether this can overflow Leverage.
        let leverage = Leverage::uniform(risk.long.max(risk.short) + 1.0)?;
        self.set_leverage(&leverage)?;
        self.updated_at = now;
        Ok(())
    }

    /// Look up a bot-manager metadata field. These fields are ours, not
    /// passivbot's (passivbot's config loader drops unknown keys): current
    /// templates group them under the top-level `pbtb` object; legacy templates
    /// carry the same fields directly at the top level. The `pbtb` block wins
    /// when both are present.
    fn meta<'a>(config_data: &'a Value, field: &str) -> Option<&'a Value> {
        config_data
            .get("pbtb")
            .and_then(|m| m.get(field))
            .or_else(|| config_data.get(field))
    }

    /// Template name embedded in a config JSON: `pbtb.name`, or the legacy
    /// top-level `strategy_name` / `name`. `None` when absent. Exposed on the
    /// raw value so repositories can recover the template name from a stored
    /// config before constructing a `BotConfig`.
    pub fn embedded_template_name(config_data: &Value) -> Option<&str> {
        Self::meta(config_data, "name")
            .or_else(|| Self::meta(config_data, "strategy_name"))
            .and_then(|v| v.as_str())
    }

    /// Strategy name the config derives from (the `predefined/` template stem).
    pub fn strategy_name(&self) -> Option<&str> {
        Self::embedded_template_name(&self.config_data)
    }

    /// A `pbtb` field as a non-blank string. No legacy fallback: the fields
    /// read through here were introduced with the block itself.
    fn pbtb_str(&self, field: &str) -> Option<&str> {
        self.config_data
            .get("pbtb")
            .and_then(|m| m.get(field))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Exchange the template is for (e.g. `"bybit"`): whose bots may apply it
    /// and whose candles its site backtest ran on, read from `pbtb.exchange`
    /// as written. `None` on legacy
    /// templates. For the parsed value a launch is checked against, see
    /// [`BotConfig::exchange`].
    pub fn data_exchange(&self) -> Option<&str> {
        self.pbtb_str("exchange")
    }

    /// The exchange the config was made for; see [`declared_exchange`]. A bot
    /// launches only with a config of its own exchange.
    pub fn exchange(&self) -> Result<Exchange, DomainError> {
        declared_exchange(&self.config_data)
    }

    /// What a reader is shown the template as (`pbtb.title`), against
    /// `strategy_name`'s id. The id is the S3 key and is fixed for the life of
    /// the template; the title is wording and can be rewritten in place, so a
    /// surface that has room for one line shows the title and keeps the id for
    /// the one that has room for both. `None` on a template published before
    /// titles.
    pub fn title(&self) -> Option<&str> {
        self.pbtb_str("title")
    }

    /// The same in Chinese (`pbtb.title_zh`), for a surface that renders in it.
    pub fn title_zh(&self) -> Option<&str> {
        self.pbtb_str("title_zh")
    }

    /// How the orders are parametrised (`pbtb.style`: `grid`, `martingale`,
    /// `ema_anchor`) — one family, martingale-style averaging, where `grid` is
    /// passivbot v7's trailing grid that v8 keeps as a deprecated compatibility
    /// strategy. `None` on a template published without it.
    pub fn style(&self) -> Option<&str> {
        self.pbtb_str("style")
    }

    /// The strategy lab iteration that produced the tuning (`pbtb.generation`).
    /// Iterations are counted per capital tier, so two generations compare only
    /// at the same capital. `None` on a template that predates the lab.
    pub fn generation(&self) -> Option<u64> {
        self.config_data
            .get("pbtb")
            .and_then(|m| m.get("generation"))
            .and_then(|v| v.as_u64())
    }

    /// Free-text strategy explanation (`pbtb.description`, or the legacy
    /// top-level `description`). `None` when absent or blank.
    pub fn description(&self) -> Option<&str> {
        Self::meta(&self.config_data, "description")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// All strategies involved in this config, parsed from the `strategies`
    /// array (`[{name, side}]`, in `pbtb` or legacy top-level). A combined bot
    /// lists one entry per side. Falls back to a single `long` entry derived
    /// from `strategy_name` when the array is absent.
    pub fn strategies(&self) -> Vec<StrategyRef> {
        if let Some(arr) = Self::meta(&self.config_data, "strategies").and_then(|v| v.as_array()) {
            let refs: Vec<StrategyRef> = arr
                .iter()
                .filter_map(|item| {
                    let name = item.get("name").and_then(|v| v.as_str())?;
                    let side = item.get("side").and_then(|v| v.as_str()).unwrap_or("long");
                    Some(StrategyRef {
                        name: name.to_string(),
                        side: side.to_string(),
                    })
                })
                .collect();
            if !refs.is_empty() {
                return refs;
            }
        }
        // A self-built engine strategy names its one side; passivbot's
        // legacy single-strategy configs were long-only.
        let side = match self.engine_line() {
            Ok(EngineLine::Pbtb(_)) => at(&self.config_data, &["strategy", "side"])
                .and_then(Value::as_str)
                .unwrap_or("long"),
            _ => "long",
        };
        match self.strategy_name() {
            Some(name) => vec![StrategyRef {
                name: name.to_string(),
                side: side.to_string(),
            }],
            None => Vec::new(),
        }
    }

    /// Whether a side (`"long"`/`"short"`) is enabled, read from passivbot's
    /// `live.forced_mode_<side>`. Enabled when the mode is empty or `"normal"`;
    /// any other mode (e.g. `"graceful_stop"`) means the side is turned off.
    ///
    /// On v9 a side trades only when `bot.<side>.enabled` is true and
    /// `live.modes.<side>` is unset or `normal`. A self-built engine strategy
    /// trades the one side named by `strategy.side`.
    pub fn side_enabled(&self, side: &str) -> bool {
        if let Ok(EngineLine::Pbtb(_)) = self.engine_line() {
            return at(&self.config_data, &["strategy", "side"]).and_then(Value::as_str)
                == Some(side);
        }
        if is_v9_schema(&self.config_data) {
            let permitted = at(&self.config_data, &["bot", side, "enabled"])
                .and_then(Value::as_bool)
                .unwrap_or(false);
            return permitted && v9_mode_is_normal(at(&self.config_data, &["live", "modes", side]));
        }
        let key = format!("forced_mode_{side}");
        let mode = self
            .config_data
            .get("live")
            .and_then(|live| live.get(&key))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        mode.is_empty() || mode == "normal"
    }

    /// Turn a side (`"long"`/`"short"`) on or off via `live.forced_mode_<side>`:
    /// on clears the mode, off sets `"graceful_stop"` (stop new entries, close
    /// existing positions gracefully). Bumps `updated_at`. Errors if the side is
    /// not `"long"`/`"short"`, or `live` is missing or not an object.
    pub fn set_side_enabled(
        &mut self,
        side: &str,
        enabled: bool,
        now: i64,
    ) -> Result<(), DomainError> {
        if side != "long" && side != "short" {
            return Err(DomainError::InvalidConfig(format!("invalid side: {side}")));
        }
        self.ensure_passivbot("the side switch")?;
        if is_v9_schema(&self.config_data) {
            return self.v9_set_side_enabled(v9_side(side)?, enabled, now);
        }

        let live = self
            .config_data
            .get_mut("live")
            .ok_or(DomainError::MissingConfigPath("live"))?;

        let obj = live.as_object_mut().ok_or_else(|| {
            DomainError::InvalidConfig("config.live is not an object".to_string())
        })?;

        let value = if enabled { "" } else { "graceful_stop" };
        obj.insert(
            format!("forced_mode_{side}"),
            Value::String(value.to_string()),
        );
        self.updated_at = now;
        Ok(())
    }

    /// v9 side switch through `live.modes.<side>`: off forces
    /// `graceful_stop`, on clears the forced mode. Turning on a side the
    /// strategy does not permit (`bot.<side>.enabled` not true) is refused:
    /// flipping that permission would trade a side with untuned parameters.
    fn v9_set_side_enabled(
        &mut self,
        side: &V9Side,
        enabled: bool,
        now: i64,
    ) -> Result<(), DomainError> {
        if self.config_data.get("live").is_none() {
            return Err(DomainError::MissingConfigPath("live"));
        }
        if enabled
            && at(&self.config_data, &["bot", side.side, "enabled"]).and_then(Value::as_bool)
                != Some(true)
        {
            return Err(DomainError::InvalidConfig(format!(
                "this strategy does not trade the {} side (bot.{}.enabled is not true)",
                side.side, side.side
            )));
        }
        let mode = if enabled {
            Value::Null
        } else {
            Value::String("graceful_stop".to_string())
        };
        object_at(&mut self.config_data, &["live", "modes"])?.insert(side.side.to_string(), mode);
        self.updated_at = now;
        Ok(())
    }

    /// Override the `live.user` field (`live.account.user` on v9) with the
    /// given bot id. Errors if the `live` section is missing or is not a JSON
    /// object.
    pub fn set_live_user(&mut self, bot_id: &str) -> Result<(), DomainError> {
        if is_v9_schema(&self.config_data) {
            if !self.config_data.get("live").is_some_and(Value::is_object) {
                return Err(DomainError::MissingConfigPath("live"));
            }
            object_at(&mut self.config_data, &["live", "account"])?
                .insert("user".to_string(), Value::String(bot_id.to_string()));
            return Ok(());
        }
        let live = self
            .config_data
            .get_mut("live")
            .ok_or(DomainError::MissingConfigPath("live"))?;

        let obj = live.as_object_mut().ok_or_else(|| {
            DomainError::InvalidConfig("config.live is not an object".to_string())
        })?;

        obj.insert("user".to_string(), Value::String(bot_id.to_string()));
        Ok(())
    }
}

/// Repository interface for bot configurations
#[async_trait]
pub trait BotConfigRepository: Send + Sync {
    /// Get bot-specific configuration
    async fn get(&self, user_id: &str, bot_id: &str) -> Result<BotConfig, DomainError>;

    /// Save bot-specific configuration
    async fn save(&self, config: &BotConfig) -> Result<(), DomainError>;

    /// Delete bot-specific configuration
    async fn delete(&self, user_id: &str, bot_id: &str) -> Result<(), DomainError>;

    /// Check if bot has a configuration
    async fn exists(&self, user_id: &str, bot_id: &str) -> Result<bool, DomainError>;
}

impl BotConfig {
    /// The engine line this config must run on (see
    /// [`EngineLine::of_config`]).
    pub fn engine_line(&self) -> Result<EngineLine, DomainError> {
        EngineLine::of_config(&self.config_data)
    }

    /// Refuse an edit that only means something in a passivbot config:
    /// exposure, leverage, coin lists and side modes are passivbot paths, and
    /// the self-built engine's strategy is edited as a whole.
    fn ensure_passivbot(&self, what: &str) -> Result<(), DomainError> {
        match self.engine_line()? {
            EngineLine::Passivbot(_) => Ok(()),
            line => Err(DomainError::InvalidConfig(format!(
                "{what} is a passivbot setting; this bot runs on engine {line}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn risk_level_ok_and_out_of_range() {
        assert!(RiskLevel::new(3.0, 5.0).is_ok());
        match RiskLevel::new(11.0, 5.0) {
            Err(DomainError::RiskOutOfRange { value, min, max }) => {
                assert_eq!(value, 11.0);
                assert_eq!(min, 0.0);
                assert_eq!(max, 10.0);
            }
            other => panic!("expected RiskOutOfRange, got {other:?}"),
        }
        // short out of range (negative)
        match RiskLevel::new(1.0, -0.5) {
            Err(DomainError::RiskOutOfRange { value, .. }) => assert_eq!(value, -0.5),
            other => panic!("expected RiskOutOfRange, got {other:?}"),
        }
        // NaN / non-finite must be rejected, not silently accepted.
        assert!(matches!(
            RiskLevel::new(f64::NAN, 5.0),
            Err(DomainError::RiskOutOfRange { .. })
        ));
        assert!(matches!(
            RiskLevel::new(1.0, f64::INFINITY),
            Err(DomainError::RiskOutOfRange { .. })
        ));
    }

    #[test]
    fn leverage_ok_out_of_range_and_uniform() {
        assert!(Leverage::new(5.0, 10.0).is_ok());
        match Leverage::new(0.5, 5.0) {
            Err(DomainError::LeverageOutOfRange { value, min, max }) => {
                assert_eq!(value, 0.5);
                assert_eq!(min, 1.0);
                assert_eq!(max, 125.0);
            }
            other => panic!("expected LeverageOutOfRange, got {other:?}"),
        }
        match Leverage::new(5.0, 200.0) {
            Err(DomainError::LeverageOutOfRange { value, .. }) => assert_eq!(value, 200.0),
            other => panic!("expected LeverageOutOfRange, got {other:?}"),
        }
        // NaN / non-finite must be rejected, not silently accepted.
        assert!(matches!(
            Leverage::new(f64::NAN, 5.0),
            Err(DomainError::LeverageOutOfRange { .. })
        ));
        assert!(matches!(
            Leverage::new(5.0, f64::INFINITY),
            Err(DomainError::LeverageOutOfRange { .. })
        ));
        let u = Leverage::uniform(7.0).unwrap();
        assert_eq!(u.long, 7.0);
        assert_eq!(u.short, 7.0);
    }

    fn sample_config(now: i64) -> BotConfig {
        BotConfig {
            user_id: "u".into(),
            bot_id: "b".into(),
            bot_type: BotType::Passivbot,
            template_name: "t".into(),
            template_version: None,
            config_data: json!({
                "bot": {
                    "long": { "total_wallet_exposure_limit": 1.0 },
                    "short": { "total_wallet_exposure_limit": 1.0 }
                },
                "live": { "leverage": 2.0 }
            }),
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn apply_risk_level_derives_leverage() {
        let mut config = sample_config(0);
        let risk = RiskLevel::new(3.0, 5.0).unwrap();
        config.apply_risk_level(&risk, 999).unwrap();

        let stored_risk = config.risk_level().unwrap();
        assert_eq!(stored_risk.long, 3.0);
        assert_eq!(stored_risk.short, 5.0);

        // leverage = max(3,5) + 1 = 6.0
        let lev = config.leverage().unwrap();
        assert_eq!(lev.long, 6.0);
        assert_eq!(lev.short, 6.0);

        assert_eq!(config.updated_at, 999);
    }

    #[test]
    fn set_live_user_sets_and_validates() {
        let mut config = sample_config(0);
        config.set_live_user("bot-xyz").unwrap();
        assert_eq!(config.config_data["live"]["user"].as_str(), Some("bot-xyz"));

        // missing live
        let mut bad = sample_config(0);
        bad.config_data = json!({});
        match bad.set_live_user("x") {
            Err(DomainError::MissingConfigPath("live")) => {}
            other => panic!("expected MissingConfigPath(live), got {other:?}"),
        }

        // live not an object
        let mut bad2 = sample_config(0);
        bad2.config_data = json!({ "live": 5 });
        match bad2.set_live_user("x") {
            Err(DomainError::InvalidConfig(_)) => {}
            other => panic!("expected InvalidConfig, got {other:?}"),
        }
    }

    #[test]
    fn from_template_sets_live_user() {
        let template = ConfigTemplate {
            name: "t".into(),
            description: None,
            config_data: json!({
                "bot": {
                    "long": { "total_wallet_exposure_limit": 1.0 },
                    "short": { "total_wallet_exposure_limit": 1.0 }
                },
                "live": { "leverage": 2.0 }
            }),
            version: None,
        };
        let config = BotConfig::from_template("u".into(), "bot-id".into(), &template, 10).unwrap();
        assert_eq!(config.config_data["live"]["user"].as_str(), Some("bot-id"));
    }

    #[test]
    fn a_bot_built_from_a_template_does_not_carry_its_lab_block() {
        let template = ConfigTemplate {
            name: "bybit-x".into(),
            description: None,
            config_data: json!({
                "bot": { "long": { "total_wallet_exposure_limit": 1.0 } },
                "live": { "leverage": 2.0 },
                "pbtb": { "name": "bybit-x", "title": "X" },
                "lab": { "member": "6501db3f96", "notes": "internal", "label": "L", "fork": {} }
            }),
            version: None,
        };
        let config = BotConfig::from_template("u".into(), "b".into(), &template, 10).unwrap();

        assert!(config.config_data.get("lab").is_none());
        assert_eq!(config.title(), Some("X"));
        assert_eq!(config.config_data["bot"], template.config_data["bot"]);
        assert!(template.config_data.get("lab").is_some());
    }

    #[test]
    fn style_and_generation_come_from_pbtb() {
        let mut config = sample_config(0);
        assert_eq!(config.style(), None);
        assert_eq!(config.generation(), None);

        config.config_data["pbtb"] = json!({
            "name": "tpl-k7qf3mwd",
            "style": "grid",
            "generation": 7
        });
        assert_eq!(config.style(), Some("grid"));
        assert_eq!(config.generation(), Some(7));
    }

    #[test]
    fn description_reads_trims_and_filters_blank() {
        let mut config = sample_config(0);
        assert_eq!(config.description(), None); // absent

        config.config_data["description"] = json!("  XRP grid, low leverage  ");
        assert_eq!(config.description(), Some("XRP grid, low leverage")); // trimmed

        config.config_data["description"] = json!("   ");
        assert_eq!(config.description(), None); // blank → None
    }

    #[test]
    fn meta_reads_from_pbtb_block() {
        let mut config = sample_config(0);
        config.config_data["pbtb"] = json!({
            "name": "bybit-cap700-iter2-winner-v712",
            "strategies": [{"name": "bybit-cap700-iter2-winner-v712", "side": "long"}],
            "description": "  cap700 champion  ",
            "exchange": "bybit"
        });

        assert_eq!(
            config.strategy_name(),
            Some("bybit-cap700-iter2-winner-v712")
        );
        assert_eq!(config.description(), Some("cap700 champion"));
        assert_eq!(config.data_exchange(), Some("bybit"));
        let strategies = config.strategies();
        assert_eq!(strategies.len(), 1);
        assert_eq!(strategies[0].name, "bybit-cap700-iter2-winner-v712");
        assert_eq!(strategies[0].side, "long");
    }

    #[test]
    fn titles_come_from_pbtb_and_never_from_a_legacy_field() {
        let mut config = sample_config(0);
        config.config_data["title"] = json!("legacy title");
        assert_eq!(config.title(), None);
        assert_eq!(config.title_zh(), None);

        config.config_data["pbtb"] = json!({
            "name": "bybit-mix10-1000u-balanced-v8",
            "title": "  10-coin basket · Balanced · $1k  ",
            "title_zh": "十币组合 · 平衡 · $1k",
        });
        assert_eq!(config.title(), Some("10-coin basket · Balanced · $1k"));
        assert_eq!(config.title_zh(), Some("十币组合 · 平衡 · $1k"));
    }

    #[test]
    fn a_blank_title_reads_as_no_title() {
        let mut config = sample_config(0);
        config.config_data["pbtb"] = json!({ "name": "bybit-x", "title": "   " });
        assert_eq!(config.title(), None);
    }

    #[test]
    fn meta_falls_back_to_legacy_top_level() {
        let mut config = sample_config(0);
        config.config_data["strategy_name"] = json!("xrp-r130x");
        config.config_data["strategies"] = json!([{"name": "xrp-r130x", "side": "long"}]);
        config.config_data["description"] = json!("legacy template");

        assert_eq!(config.strategy_name(), Some("xrp-r130x"));
        assert_eq!(config.description(), Some("legacy template"));
        assert_eq!(config.strategies()[0].name, "xrp-r130x");
        assert_eq!(config.data_exchange(), None); // pbtb-only field
    }

    #[test]
    fn pbtb_block_wins_over_legacy_fields() {
        let mut config = sample_config(0);
        config.config_data["description"] = json!("legacy");
        config.config_data["strategy_name"] = json!("legacy-name");
        config.config_data["pbtb"] = json!({
            "name": "new-name",
            "description": "new"
        });

        assert_eq!(config.description(), Some("new"));
        // pbtb has no strategy_name field, so the legacy one is only reached
        // after pbtb.name — which is present and wins.
        assert_eq!(config.strategy_name(), Some("new-name"));
    }

    #[test]
    fn embedded_template_name_reads_pbtb_then_legacy() {
        let with_pbtb = json!({"pbtb": {"name": "bybit-x"}});
        assert_eq!(
            BotConfig::embedded_template_name(&with_pbtb),
            Some("bybit-x")
        );

        let legacy_name = json!({"name": "old-x"});
        assert_eq!(
            BotConfig::embedded_template_name(&legacy_name),
            Some("old-x")
        );

        let legacy_strategy = json!({"strategy_name": "old-y"});
        assert_eq!(
            BotConfig::embedded_template_name(&legacy_strategy),
            Some("old-y")
        );

        assert_eq!(BotConfig::embedded_template_name(&json!({})), None);
    }

    fn v8_config(now: i64) -> BotConfig {
        let mut config = sample_config(now);
        config.config_data = json!({
            "config_version": "v8.1.0",
            "bot": {
                "long": { "risk": { "total_wallet_exposure_limit": 2.0 } },
                "short": { "risk": { "total_wallet_exposure_limit": 4.0 } }
            },
            "live": { "leverage": 5.0 }
        });
        config
    }

    #[test]
    fn risk_level_reads_v7_flat_path() {
        let risk = sample_config(0).risk_level().unwrap();
        assert_eq!(risk.long, 1.0);
        assert_eq!(risk.short, 1.0);
    }

    #[test]
    fn risk_level_reads_v8_risk_path() {
        let risk = v8_config(0).risk_level().unwrap();
        assert_eq!(risk.long, 2.0);
        assert_eq!(risk.short, 4.0);
    }

    #[test]
    fn risk_level_prefers_risk_path_over_stale_flat_key() {
        let mut config = v8_config(0);
        config.config_data["bot"]["long"]["total_wallet_exposure_limit"] = json!(9.0);
        config.config_data["bot"]["short"]["total_wallet_exposure_limit"] = json!(9.5);

        let risk = config.risk_level().unwrap();
        assert_eq!(risk.long, 2.0);
        assert_eq!(risk.short, 4.0);
    }

    #[test]
    fn set_risk_level_on_v7_writes_flat_and_creates_no_risk_object() {
        let mut config = sample_config(0);
        config
            .set_risk_level(&RiskLevel::new(3.0, 5.0).unwrap())
            .unwrap();

        let bot = &config.config_data["bot"];
        assert_eq!(bot["long"]["total_wallet_exposure_limit"], json!(3.0));
        assert_eq!(bot["short"]["total_wallet_exposure_limit"], json!(5.0));
        assert!(bot["long"].get("risk").is_none());
        assert!(bot["short"].get("risk").is_none());
    }

    #[test]
    fn set_risk_level_on_v8_writes_risk_path_and_removes_flat_key() {
        let mut config = v8_config(0);
        config.config_data["bot"]["long"]["total_wallet_exposure_limit"] = json!(9.0);
        config
            .set_risk_level(&RiskLevel::new(3.0, 5.0).unwrap())
            .unwrap();

        let bot = &config.config_data["bot"];
        assert_eq!(
            bot["long"]["risk"]["total_wallet_exposure_limit"],
            json!(3.0)
        );
        assert_eq!(
            bot["short"]["risk"]["total_wallet_exposure_limit"],
            json!(5.0)
        );
        assert!(bot["long"].get("total_wallet_exposure_limit").is_none());
        assert!(bot["short"].get("total_wallet_exposure_limit").is_none());
        assert_eq!(config.risk_level().unwrap().long, 3.0);
    }

    #[test]
    fn risk_level_missing_path_names_the_schema_path_looked_up() {
        // v7 shape without the flat key: the flat path is reported.
        let mut v7 = sample_config(0);
        v7.config_data = json!({ "bot": { "long": {}, "short": {} } });
        match v7.risk_level() {
            Err(DomainError::MissingConfigPath("bot.long.total_wallet_exposure_limit")) => {}
            other => panic!("expected MissingConfigPath(flat), got {other:?}"),
        }

        // v8 shape whose `risk` object lacks the key: the risk path is
        // reported, and a flat key beside it is not consulted.
        let mut v8 = sample_config(0);
        v8.config_data = json!({
            "bot": {
                "long": { "risk": {}, "total_wallet_exposure_limit": 1.0 },
                "short": { "risk": { "total_wallet_exposure_limit": 1.0 } }
            }
        });
        match v8.risk_level() {
            Err(DomainError::MissingConfigPath("bot.long.risk.total_wallet_exposure_limit")) => {}
            other => panic!("expected MissingConfigPath(risk), got {other:?}"),
        }

        // missing side object
        let mut no_short = sample_config(0);
        no_short.config_data = json!({ "bot": { "long": { "total_wallet_exposure_limit": 1.0 } } });
        match no_short.set_risk_level(&RiskLevel::new(1.0, 1.0).unwrap()) {
            Err(DomainError::MissingConfigPath("bot.short")) => {}
            other => panic!("expected MissingConfigPath(bot.short), got {other:?}"),
        }
    }

    #[test]
    fn self_built_engine_config_refuses_passivbot_edits() {
        let mut config = sample_config(0);
        config.config_data = json!({
            "engine": { "name": "pbtb", "major": 1 },
            "pbtb": { "name": "example_short_ladder", "exchange": "bybit" },
            "live": {},
            "strategy": { "side": "short" }
        });
        assert_eq!(config.engine_line().unwrap(), EngineLine::Pbtb(1));
        config.set_live_user("b").unwrap();
        assert_eq!(config.config_data["live"]["user"], "b");
        assert!(config.side_enabled("short"));
        assert!(!config.side_enabled("long"));
        let refs = config.strategies();
        assert_eq!(refs.len(), 1);
        assert_eq!(
            (refs[0].name.as_str(), refs[0].side.as_str()),
            ("example_short_ladder", "short")
        );

        let before = config.config_data.clone();
        let risk = RiskLevel::new(1.0, 1.0).unwrap();
        for err in [
            config.risk_level().map(|_| ()).unwrap_err(),
            config.leverage().map(|_| ()).unwrap_err(),
            config.coins().map(|_| ()).unwrap_err(),
            config.set_risk_level(&risk).unwrap_err(),
            config.apply_risk_level(&risk, 1).unwrap_err(),
            config.set_side_enabled("short", false, 1).unwrap_err(),
        ] {
            assert!(err.to_string().contains("engine pbtb1"), "{err}");
        }
        assert_eq!(config.config_data, before, "nothing written");
    }

    use ExposureLimit::{Implied, ImpliedUsdt, Set, Unknown};

    fn caps(config: &BotConfig) -> Vec<(&'static str, ExposureLimit)> {
        let caps = config.exposure_caps(None).unwrap();
        caps.into_iter().map(|c| (c.side, c.limit)).collect()
    }

    #[test]
    fn exposure_caps_name_the_sides_a_passivbot_config_trades() {
        let mut config = v8_config(0);
        assert_eq!(
            caps(&config),
            [("long", Set(2.0)), ("short", Set(4.0))],
            "both sides"
        );
        config.set_side_enabled("long", false, 1).unwrap();
        assert_eq!(caps(&config), [("short", Set(4.0))], "long is off");
        config.config_data["bot"]["short"]["risk"]["total_wallet_exposure_limit"] = json!(0.0);
        assert_eq!(caps(&config), [], "a side capped at zero holds nothing");

        assert_eq!(caps(&v9_config()), [("long", Set(1.5))]);

        config.config_data["bot"] = json!({});
        assert!(
            config.exposure_caps(None).is_err(),
            "unread is not uncapped"
        );
    }

    #[test]
    fn exposure_caps_of_a_self_built_engine_are_its_total_cap_or_its_ladder() {
        let mut config = sample_config(0);
        config.config_data = json!({
            "engine": { "name": "pbtb", "major": 1 },
            "live": { "real_money": { "leverage": 20 } },
            "strategy": {
                "side": "short",
                "risk": { "max_positions": 25, "max_symbol_exposure": 0.25 }
            }
        });
        assert_eq!(caps(&config), [("short", Unknown)], "no ladder to read");
        config.config_data["strategy"]["ladder"] =
            json!({ "initial": { "quote": 5.0 }, "max_legs": 1 });
        config.config_data["strategy"]["risk"] = json!({ "max_positions": 25 });
        assert_eq!(caps(&config), [("short", ImpliedUsdt(125.0))]);
        assert_eq!(
            config.exposure_caps(Some(100.0)).unwrap()[0].limit,
            Implied(1.25)
        );
        config.config_data["strategy"]["risk"]["max_total_exposure"] = json!(1.5);
        assert_eq!(caps(&config), [("short", Set(1.5))]);
        config.config_data["strategy"]["risk"]["max_total_exposure"] = json!("1.5");
        assert!(
            config.exposure_caps(None).is_err(),
            "unread is not uncapped"
        );
    }

    #[test]
    fn a_spike_strategy_is_one_that_opens_by_entry_spike() {
        let mut config = sample_config(0);
        assert_eq!(config.spike_strategy(), None, "a passivbot config");
        config.config_data = json!({
            "engine": { "name": "pbtb", "major": 1 },
            "strategy": { "side": "short", "entry": { "top_n": 1, "spike": null } }
        });
        assert_eq!(config.spike_strategy(), None, "an engine strategy of scans");
        config.config_data["strategy"]["entry"]["spike"] = json!({ "rise": 0.5 });
        assert_eq!(
            config.spike_strategy(),
            Some(&config.config_data["strategy"])
        );
    }

    #[test]
    fn engine_line_reads_the_config_stamp() {
        let mut config = sample_config(0);
        assert_eq!(
            config.engine_line().unwrap(),
            EngineLine::Passivbot(EngineVersion::new(7))
        );
        config.config_data["config_version"] = json!("v8.1.0");
        assert_eq!(
            config.engine_line().unwrap(),
            EngineLine::Passivbot(EngineVersion::new(8))
        );
    }

    fn v9_config() -> BotConfig {
        let mut config = sample_config(0);
        config.config_data = json!({
            "config_version": "v9.0.0",
            "bot": {
                "global": {
                    "risk": { "total_wallet_exposure_limit_ratio": 1.5 },
                    "universe": { "approved_coins": ["BTC", "ETH"] }
                },
                "long": { "enabled": true },
                "short": { "enabled": false }
            },
            "live": { "account": { "user": "tpl", "leverage": 10 }, "modes": {} }
        });
        config
    }

    #[test]
    fn v9_reads_inherit_from_global_and_honour_side_overrides() {
        let mut config = v9_config();
        assert_eq!(
            config.risk_level().unwrap(),
            RiskLevel::new(1.5, 1.5).unwrap()
        );
        assert_eq!(config.leverage().unwrap().long, 10.0);
        let coins = config.coins().unwrap();
        assert_eq!(coins.long, vec!["BTC", "ETH"]);
        assert_eq!(coins.short, vec!["BTC", "ETH"]);

        config.config_data["bot"]["long"]["risk"] =
            json!({ "total_wallet_exposure_limit_ratio": 2.0 });
        config.config_data["bot"]["short"]["universe"] = json!({ "approved_coins": ["SOL"] });
        assert_eq!(
            config.risk_level().unwrap(),
            RiskLevel::new(2.0, 1.5).unwrap()
        );
        assert_eq!(config.coins().unwrap().short, vec!["SOL"]);
    }

    #[test]
    fn v9_coins_from_a_file_source_are_reported_missing() {
        let mut config = v9_config();
        config.config_data["bot"]["global"]["universe"]["approved_coins"] =
            json!("configs/approved_coins.json");
        match config.coins() {
            Err(DomainError::MissingConfigPath("bot.long.universe.approved_coins")) => {}
            other => panic!("expected MissingConfigPath, got {other:?}"),
        }
    }

    #[test]
    fn a_copy_keeps_the_config_and_names_the_other_bot() {
        let source = v9_config();
        let copy = source.copy_for("other", 9).unwrap();
        assert_eq!(copy.bot_id, "other");
        assert_eq!((copy.created_at, copy.updated_at), (9, 9));
        let mut expected = source.config_data.clone();
        expected["live"]["account"]["user"] = json!("other");
        assert_eq!(copy.config_data, expected);
    }

    #[test]
    fn what_is_written_for_one_bot_leaves_the_fingerprint_alone() {
        let engine = json!({
            "engine": { "name": "pbtb", "major": 1 }, "live": {}, "strategy": { "side": "short" }
        });
        for data in [
            sample_config(0).config_data,
            v9_config().config_data,
            engine,
        ] {
            let mut config = sample_config(0);
            config.config_data = data;
            let before = config.fingerprint();
            config.set_live_user("another").unwrap();
            if config.engine_line().unwrap().passivbot().is_none() {
                config.consent_to_real_money(Some(5)).unwrap();
            }
            assert_eq!(config.fingerprint(), before, "{}", config.config_data);
        }
    }

    #[test]
    fn real_money_is_a_self_built_engine_field_with_a_checked_leverage() {
        let mut config = v9_config();
        assert!(config.consent_to_real_money(Some(5)).is_err());
        config.consent_to_real_money(None).unwrap();
        config.ensure_real_money_consent().unwrap();

        config.config_data = json!({
            "engine": { "name": "pbtb", "major": 1 },
            "live": { "user": "b" },
            "strategy": { "side": "long" }
        });
        assert!(config.consent_to_real_money(Some(0)).is_err());
        assert!(config.consent_to_real_money(Some(126)).is_err());
        assert!(config.config_data["live"].get("real_money").is_none());
        assert!(config.consent_to_real_money(None).is_err());
        assert!(config.ensure_real_money_consent().is_err());
        config.consent_to_real_money(Some(20)).unwrap();
        config.ensure_real_money_consent().unwrap();
        assert_eq!(
            config.config_data["live"],
            json!({ "user": "b", "real_money": { "leverage": 20 } })
        );
    }

    #[test]
    fn v9_writes_land_on_v9_paths_only() {
        let mut config = v9_config();
        config.set_live_user("bot-1").unwrap();
        config
            .apply_risk_level(&RiskLevel::new(1.2, 0.0).unwrap(), 5)
            .unwrap();
        let data = &config.config_data;
        assert_eq!(data["live"]["account"]["user"], json!("bot-1"));
        assert_eq!(
            data["bot"]["long"]["risk"]["total_wallet_exposure_limit_ratio"],
            json!(1.2)
        );
        assert_eq!(
            data["bot"]["short"]["risk"]["total_wallet_exposure_limit_ratio"],
            json!(0.0)
        );
        assert_eq!(
            data["bot"]["global"]["risk"]["total_wallet_exposure_limit_ratio"],
            json!(1.5)
        );
        // 1.2 + 1 rounds up to the integer v9 requires.
        assert_eq!(data["live"]["account"]["leverage"], json!(3));
        assert!(data["live"].get("user").is_none());
        assert!(data["live"].get("leverage").is_none());
        assert!(
            data["bot"]["long"]
                .get("total_wallet_exposure_limit")
                .is_none()
        );
    }

    #[test]
    fn v9_side_switch_uses_live_modes_and_refuses_an_unpermitted_side() {
        let mut config = v9_config();
        assert!(config.side_enabled("long"));
        assert!(!config.side_enabled("short"));

        config.set_side_enabled("long", false, 7).unwrap();
        assert_eq!(
            config.config_data["live"]["modes"]["long"],
            json!("graceful_stop")
        );
        assert!(!config.side_enabled("long"));
        assert!(config.config_data["live"].get("forced_mode_long").is_none());

        config.set_side_enabled("long", true, 8).unwrap();
        assert_eq!(config.config_data["live"]["modes"]["long"], Value::Null);
        assert!(config.side_enabled("long"));

        assert!(matches!(
            config.set_side_enabled("short", true, 9),
            Err(DomainError::InvalidConfig(_))
        ));
        config.config_data["live"]["modes"]["long"] = json!(" Normal ");
        assert!(config.side_enabled("long"));
    }
}
