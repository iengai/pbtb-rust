//! Strategy configuration: the six building blocks and their parameters.
//!
//! A strategy is data. Adding a strategy means writing a config; adding a
//! building block means adding a variant here and its logic in `decide`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::domain::features::IndicatorSpec;
use crate::domain::market::Side;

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
    /// UTC hours (0-23) at which new positions may open; empty = any hour.
    #[serde(default)]
    pub hours_utc: Vec<u8>,
    /// Cap on positions opened per UTC day.
    #[serde(default)]
    pub max_per_day: Option<u32>,
    /// Hours after a symbol's position closes before it may reopen.
    #[serde(default)]
    pub reentry_cooldown_hours: f64,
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
        self.min.is_none_or(|m| v >= m) && self.max.is_none_or(|m| v <= m)
    }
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
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Sizing {
    /// Notional = equity x fraction.
    EquityFraction(f64),
    /// Notional in quote currency.
    Quote(f64),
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
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ExitSpec {
    /// Limit close at this favourable move from the average price.
    pub take_profit: Option<f64>,
    /// Market close once price has moved `threshold` in favour of the average
    /// and then retraced `retracement` from the best price since.
    pub trailing: Option<Trailing>,
    /// Stop-market close at this adverse move from the average price.
    pub stop_loss: Option<f64>,
    /// Market close after this many hours in the position.
    pub max_hold_hours: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trailing {
    pub threshold: f64,
    pub retracement: f64,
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
        if self.score.terms.is_empty() {
            return err("score needs at least one term".into());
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
        if self.entry.top_n == 0 {
            return err("entry.top_n must be > 0".into());
        }
        if self.entry.hours_utc.iter().any(|&h| h > 23) {
            return err("entry.hours_utc must be 0-23".into());
        }
        match self.ladder.initial {
            Sizing::EquityFraction(f) | Sizing::Quote(f) if !(f.is_finite() && f > 0.0) => {
                return err("ladder.initial must be > 0".into());
            }
            _ => {}
        }
        if self.ladder.max_legs == 0 {
            return err("ladder.max_legs must be >= 1".into());
        }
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

    /// The leg spec for the `n`-th add (0 = the first add after the initial fill).
    pub fn leg(&self, n: usize) -> Option<&Leg> {
        self.ladder.legs.get(n).or(self.ladder.repeat.as_ref())
    }
}

#[derive(Debug, thiserror::Error, PartialEq)]
#[error("invalid strategy config: {0}")]
pub struct ConfigError(pub String);
