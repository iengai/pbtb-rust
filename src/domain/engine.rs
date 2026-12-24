use crate::domain::error::DomainError;
use crate::domain::exchange::Exchange;
use serde_json::Value;
use std::fmt;
use std::str::FromStr;

/// The passivbot engine major line a config targets.
///
/// A strategy is only proven on the engine line it was validated on: v8 broke
/// the v7 schema (the engine ships a `legacy_v7` migration precisely because of
/// it), and a migrated config is not the same strategy — a stale key the newer
/// engine still half-honours changes the numbers. So a bot is launched on the
/// image registered for its config's line, never on "the latest".
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EngineVersion(u32);

impl EngineVersion {
    pub const fn new(major: u32) -> Self {
        Self(major)
    }

    pub fn major(self) -> u32 {
        self.0
    }

    /// Classify a passivbot config document.
    ///
    /// `config_version` is passivbot's own schema stamp (`v7.12.0`, `v8.1.0`);
    /// its major is the line. A stamp that is present but unparseable is
    /// refused rather than guessed — guessing an engine for a config that
    /// claims a version is exactly how a proven strategy ends up on the wrong
    /// binary. A config with no stamp at all (templates from before v7.12 never
    /// carried one) is classified by shape: only the v8 schema nests the
    /// per-side wallet exposure under `bot.<side>.risk`.
    pub fn of_config(config: &Value) -> Result<Self, DomainError> {
        match config.get("config_version") {
            Some(Value::String(stamp)) => Self::parse_stamp(stamp),
            Some(other) => Err(DomainError::InvalidConfig(format!(
                "config_version must be a version string like v8.1.0, got {other}"
            ))),
            None => Ok(if has_v8_risk_block(config) {
                Self(8)
            } else {
                Self(7)
            }),
        }
    }

    fn parse_stamp(stamp: &str) -> Result<Self, DomainError> {
        let digits = stamp.trim().trim_start_matches(['v', 'V']);
        let major = digits.split('.').next().unwrap_or_default();
        major.parse::<u32>().map(Self).map_err(|_| {
            DomainError::InvalidConfig(format!(
                "config_version {stamp:?} is not a semantic version like v8.1.0"
            ))
        })
    }
}

/// Which binary runs a bot's engine line: the Python passivbot image (`py`) or
/// the pure-Rust pb-runner image (`rs`).
///
/// The engine line is the strategy's contract (see [`EngineVersion`]); the
/// runtime is only *which build* of that line executes it, so it is a per-bot
/// attribute a user can flip without touching the config. `Py` is the default
/// so every bot that predates the attribute keeps launching exactly as before.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum Runtime {
    #[default]
    Py,
    Rs,
}

impl Runtime {
    pub const ALL: [Runtime; 2] = [Runtime::Py, Runtime::Rs];

    pub fn as_str(self) -> &'static str {
        match self {
            Runtime::Py => "py",
            Runtime::Rs => "rs",
        }
    }

    /// The image the runtime stands for — for user-facing copy.
    pub fn image_label(self) -> &'static str {
        match self {
            Runtime::Py => "passivbot (Python)",
            Runtime::Rs => "pb-runner (Rust)",
        }
    }

    /// Refuse an exchange the image has no client for. passivbot trades on
    /// every exchange this service offers; pb-runner implements Bybit alone
    /// and exits at startup on anything else, which would leave a bot
    /// switched on with nothing running.
    pub fn ensure_trades_on(self, exchange: Exchange) -> Result<(), DomainError> {
        match (self, exchange) {
            (Runtime::Py, _) | (Runtime::Rs, Exchange::Bybit) => Ok(()),
            (Runtime::Rs, other) => Err(DomainError::InvalidConfig(format!(
                "{} trades on Bybit only; a {} bot runs on `py` ({})",
                self.image_label(),
                other.label(),
                Runtime::Py.image_label()
            ))),
        }
    }
}

impl FromStr for Runtime {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "py" => Ok(Runtime::Py),
            "rs" => Ok(Runtime::Rs),
            other => Err(DomainError::InvalidConfig(format!(
                "runtime must be `py` or `rs`, got {other:?}"
            ))),
        }
    }
}

impl fmt::Display for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Name of the self-built strategy engine (the `engine/` workspace) in a
/// config's `engine.name`.
pub const PBTB_ENGINE: &str = "pbtb";

/// The engine a config runs on: a passivbot major line, or a major line of
/// the self-built engine.
///
/// A self-built engine config declares itself in a top-level `engine` object,
/// `{"name": "pbtb", "major": 1}`, beside the platform's `pbtb` metadata block
/// and `live.user`; the strategy itself sits under `strategy` and belongs to
/// the engine. passivbot never writes an `engine` key, so its absence means a
/// passivbot config, classified by [`EngineVersion::of_config`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EngineLine {
    Passivbot(EngineVersion),
    Pbtb(u32),
}

impl EngineLine {
    pub fn of_config(config: &Value) -> Result<Self, DomainError> {
        let Some(engine) = config.get("engine") else {
            return EngineVersion::of_config(config).map(Self::Passivbot);
        };
        let name = engine.get("name").and_then(Value::as_str);
        if name != Some(PBTB_ENGINE) {
            return Err(DomainError::InvalidConfig(format!(
                "engine.name must be {PBTB_ENGINE:?}, got {}",
                engine.get("name").unwrap_or(&Value::Null)
            )));
        }
        engine
            .get("major")
            .and_then(Value::as_u64)
            .and_then(|m| u32::try_from(m).ok())
            .filter(|m| *m > 0)
            .map(Self::Pbtb)
            .ok_or_else(|| {
                DomainError::InvalidConfig(format!(
                    "engine.major must be a positive integer, got {}",
                    engine.get("major").unwrap_or(&Value::Null)
                ))
            })
    }

    /// The passivbot line, `None` for the self-built engine.
    pub fn passivbot(self) -> Option<EngineVersion> {
        match self {
            Self::Passivbot(v) => Some(v),
            Self::Pbtb(_) => None,
        }
    }

    /// Whether the bot's [`Runtime`] picks the image. The self-built engine
    /// has one image per line, so the attribute does not apply to it.
    pub fn has_runtimes(self) -> bool {
        matches!(self, Self::Passivbot(_))
    }

    /// Whether the line's paper bots launch on an image of their own. Before
    /// passivbot v9 the Python image has no paper account, and the pb-runner
    /// image is a tag live bots re-pull on every start, which a build made for
    /// paper bots must not reach.
    pub fn keeps_paper_apart(self) -> bool {
        matches!(self, Self::Passivbot(v) if v.major() < 9)
    }

    /// Refuse a runtime switch on a line whose image the runtime does not
    /// pick: the attribute would read as a choice that changes nothing.
    pub fn ensure_runtime_selectable(self) -> Result<(), DomainError> {
        if self.has_runtimes() {
            return Ok(());
        }
        Err(DomainError::InvalidConfig(format!(
            "this bot runs on engine {self}, which has one image ({}); \
             the runtime switch is for passivbot bots",
            self.image_label(Runtime::default())
        )))
    }

    /// The image label for user-facing copy.
    pub fn image_label(self, runtime: Runtime) -> &'static str {
        match self {
            Self::Passivbot(_) => runtime.image_label(),
            Self::Pbtb(_) => "pbtb engine (Rust)",
        }
    }

    /// Refuse a runtime that places no orders on a real key: the line 9
    /// pb-runner task definition runs without `--live`, so a bot moved there
    /// from a paper account would read as running and never trade.
    pub fn ensure_trades_real_money(self, runtime: Runtime) -> Result<(), DomainError> {
        match (self, runtime) {
            (Self::Passivbot(v), Runtime::Rs) if v.major() == 9 => {
                Err(DomainError::InvalidConfig(format!(
                    "{} only plans on a real key on engine {self} and places no orders; \
                     set the paper bot's runtime to `{}` ({}) first",
                    runtime.image_label(),
                    Runtime::Py,
                    Runtime::Py.image_label()
                )))
            }
            _ => Ok(()),
        }
    }

    /// Refuse an exchange the line's image has no client for. The self-built
    /// engine trades on Bybit alone.
    pub fn ensure_trades_on(self, runtime: Runtime, exchange: Exchange) -> Result<(), DomainError> {
        match (self, exchange) {
            (Self::Passivbot(_), _) => runtime.ensure_trades_on(exchange),
            (Self::Pbtb(_), Exchange::Bybit) => Ok(()),
            (Self::Pbtb(_), other) => Err(DomainError::InvalidConfig(format!(
                "{} trades on Bybit only, not {}",
                self.image_label(runtime),
                other.label()
            ))),
        }
    }
}

/// `v8` for a passivbot line, `pbtb1` for the self-built engine.
impl fmt::Display for EngineLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Passivbot(v) => v.fmt(f),
            Self::Pbtb(m) => write!(f, "{PBTB_ENGINE}{m}"),
        }
    }
}

/// True when either side carries the v8 `risk` object.
fn has_v8_risk_block(config: &Value) -> bool {
    ["long", "short"]
        .iter()
        .any(|side| config["bot"][side]["risk"].is_object())
}

impl fmt::Display for EngineVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "v{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn line_9_pb_runner_is_the_one_image_that_places_no_real_orders() {
        let pb = |major| EngineLine::Passivbot(EngineVersion::new(major));
        assert!(pb(9).ensure_trades_real_money(Runtime::Rs).is_err());
        for (line, runtime) in [
            (pb(9), Runtime::Py),
            (pb(8), Runtime::Rs),
            (pb(8), Runtime::Py),
            (EngineLine::Pbtb(1), Runtime::Rs),
        ] {
            assert!(
                line.ensure_trades_real_money(runtime).is_ok(),
                "{line} {runtime}"
            );
        }
    }

    #[test]
    fn only_lines_before_v9_keep_paper_bots_apart() {
        let pb = |m| EngineLine::Passivbot(EngineVersion::new(m));
        assert!(pb(7).keeps_paper_apart() && pb(8).keeps_paper_apart());
        assert!(!pb(9).keeps_paper_apart() && !EngineLine::Pbtb(1).keeps_paper_apart());
    }

    #[test]
    fn stamp_major_is_the_line() {
        assert_eq!(
            EngineVersion::of_config(&json!({"config_version": "v7.12.0"})).unwrap(),
            EngineVersion::new(7)
        );
        assert_eq!(
            EngineVersion::of_config(&json!({"config_version": "v8.1.0"})).unwrap(),
            EngineVersion::new(8)
        );
        // No leading `v` and surrounding whitespace are tolerated.
        assert_eq!(
            EngineVersion::of_config(&json!({"config_version": " 8.1.0 "})).unwrap(),
            EngineVersion::new(8)
        );
    }

    #[test]
    fn unstamped_config_is_classified_by_shape() {
        let v7 = json!({"bot": {"long": {"total_wallet_exposure_limit": 1.0}}});
        assert_eq!(
            EngineVersion::of_config(&v7).unwrap(),
            EngineVersion::new(7)
        );

        let v8 = json!({"bot": {"short": {"risk": {"total_wallet_exposure_limit": 1.0}}}});
        assert_eq!(
            EngineVersion::of_config(&v8).unwrap(),
            EngineVersion::new(8)
        );

        assert_eq!(
            EngineVersion::of_config(&json!({})).unwrap(),
            EngineVersion::new(7)
        );
    }

    #[test]
    fn explicit_but_unparseable_stamp_is_refused_not_guessed() {
        // A v8-shaped body must not rescue a broken stamp.
        let cfg = json!({
            "config_version": "banana",
            "bot": {"long": {"risk": {"total_wallet_exposure_limit": 1.0}}}
        });
        let err = EngineVersion::of_config(&cfg).unwrap_err();
        assert!(matches!(err, DomainError::InvalidConfig(_)), "{err}");

        let err = EngineVersion::of_config(&json!({"config_version": 8})).unwrap_err();
        assert!(matches!(err, DomainError::InvalidConfig(_)), "{err}");
    }

    #[test]
    fn displays_as_major_line() {
        assert_eq!(EngineVersion::new(8).to_string(), "v8");
    }

    #[test]
    fn pb_runner_trades_on_bybit_only() {
        for e in Exchange::ALL {
            assert!(Runtime::Py.ensure_trades_on(e).is_ok());
        }
        assert!(Runtime::Rs.ensure_trades_on(Exchange::Bybit).is_ok());
        let err = Runtime::Rs
            .ensure_trades_on(Exchange::Hyperliquid)
            .unwrap_err();
        assert!(err.to_string().contains("Bybit only"), "{err}");
    }

    #[test]
    fn engine_object_selects_the_self_built_engine() {
        let cfg = json!({"engine": {"name": "pbtb", "major": 1}, "strategy": {}});
        let line = EngineLine::of_config(&cfg).unwrap();
        assert_eq!(line, EngineLine::Pbtb(1));
        assert_eq!(line.to_string(), "pbtb1");
        assert!(line.passivbot().is_none());
        assert!(!line.has_runtimes());

        let pb = EngineLine::of_config(&json!({"config_version": "v9.0.0"})).unwrap();
        assert_eq!(pb, EngineLine::Passivbot(EngineVersion::new(9)));
        assert_eq!(pb.to_string(), "v9");
        assert!(pb.has_runtimes());
    }

    #[test]
    fn malformed_engine_object_is_refused_not_read_as_passivbot() {
        for cfg in [
            json!({"engine": "pbtb"}),
            json!({"engine": {"name": "other", "major": 1}}),
            json!({"engine": {"name": "pbtb"}}),
            json!({"engine": {"name": "pbtb", "major": 0}}),
            json!({"engine": {"name": "pbtb", "major": "1"}}),
        ] {
            let err = EngineLine::of_config(&cfg).unwrap_err();
            assert!(matches!(err, DomainError::InvalidConfig(_)), "{cfg}: {err}");
        }
    }

    #[test]
    fn self_built_engine_trades_on_bybit_only_whatever_the_runtime() {
        let line = EngineLine::Pbtb(1);
        for rt in Runtime::ALL {
            assert!(line.ensure_trades_on(rt, Exchange::Bybit).is_ok());
            let err = line
                .ensure_trades_on(rt, Exchange::Hyperliquid)
                .unwrap_err();
            assert!(err.to_string().contains("Bybit only"), "{err}");
        }
    }

    #[test]
    fn runtime_defaults_to_python() {
        assert_eq!(Runtime::default(), Runtime::Py);
    }

    #[test]
    fn runtime_round_trips_and_rejects_unknown() {
        for rt in Runtime::ALL {
            assert_eq!(rt.as_str().parse::<Runtime>().unwrap(), rt);
            assert_eq!(rt.to_string(), rt.as_str());
        }
        assert_eq!("RS".parse::<Runtime>().unwrap(), Runtime::Rs);
        assert!(
            " rs".parse::<Runtime>().is_err(),
            "no trimming: a key is exact"
        );
        let err = "python".parse::<Runtime>().unwrap_err();
        assert!(matches!(err, DomainError::InvalidConfig(_)), "{err}");
        assert!(err.to_string().contains("py"), "{err}");
    }
}
