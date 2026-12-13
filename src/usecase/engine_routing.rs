use crate::domain::bot::Bot;
use crate::domain::botconfig::BotConfigRepository;
use crate::domain::engine::{EngineLine, PBTB_ENGINE, Runtime};
use crate::domain::error::DomainError;
use crate::domain::exchange::ensure_same_exchange;
use anyhow::{Context, Result, anyhow};
use async_trait::async_trait;
use std::collections::BTreeMap;
use std::sync::Arc;

/// One image a bot can launch on: a passivbot line on one runtime, or a line
/// of the self-built engine, which has a single image per line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ImageKey {
    Passivbot(u32, Runtime),
    Pbtb(u32),
}

impl ImageKey {
    /// `8` -> passivbot (8, Py); `8py` -> (8, Py); `8rs` -> (8, Rs);
    /// `pbtb1` -> self-built engine line 1. Anything else is an error: a typo
    /// in the table must never silently register a line.
    fn parse(key: &str) -> Result<Self> {
        if let Some(major) = key.strip_prefix(PBTB_ENGINE) {
            let major: u32 = major
                .parse()
                .context("engine major after `pbtb` is not a number")?;
            if major == 0 {
                return Err(anyhow!("engine major must be positive"));
            }
            return Ok(Self::Pbtb(major));
        }
        let digits_end = key.find(|c: char| !c.is_ascii_digit()).unwrap_or(key.len());
        let (digits, suffix) = key.split_at(digits_end);
        let major: u32 = digits.parse().context("engine major is not a number")?;
        let runtime = if suffix.is_empty() {
            Runtime::default()
        } else {
            suffix.parse::<Runtime>()?
        };
        Ok(Self::Passivbot(major, runtime))
    }

    /// What a launch looks up. The bot's runtime only matters on a passivbot
    /// line.
    fn of(line: EngineLine, runtime: Runtime) -> Self {
        match line {
            EngineLine::Passivbot(v) => Self::Passivbot(v.major(), runtime),
            EngineLine::Pbtb(m) => Self::Pbtb(m),
        }
    }

    fn line(self) -> EngineLine {
        match self {
            Self::Passivbot(m, _) => EngineLine::Passivbot(crate::domain::EngineVersion::new(m)),
            Self::Pbtb(m) => EngineLine::Pbtb(m),
        }
    }
}

/// `v8` for the Python image, `v8rs` for pb-runner, `pbtb1` for the
/// self-built engine: the table's own key syntax (with a `v` on passivbot
/// lines), so a message names the entry the operator has to add.
impl std::fmt::Display for ImageKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Passivbot(m, Runtime::Py) => write!(f, "v{m}"),
            Self::Passivbot(m, rt) => write!(f, "v{m}{rt}"),
            Self::Pbtb(m) => write!(f, "{PBTB_ENGINE}{m}"),
        }
    }
}

/// The ECS task definition (hence the image) registered for each engine line
/// and runtime. Parsed once at process start from
/// `APP__ECS__TD_PASSIVBOT_BY_ENGINE` (`7=<arn>,8=<arn>,8rs=<arn>,pbtb1=<arn>`),
/// so a malformed table fails boot, not a launch.
///
/// A passivbot key is `<major>[<runtime>]`: a bare major is the Python
/// passivbot image (`py` may be spelled out), `rs` is the pb-runner image of
/// the same line. `pbtb<major>` is a line of the self-built engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineTaskDefinitions {
    by_key: BTreeMap<ImageKey, String>,
}

impl EngineTaskDefinitions {
    pub fn parse(spec: &str) -> Result<Self> {
        let mut by_key = BTreeMap::new();
        for entry in spec.split(',').map(str::trim).filter(|e| !e.is_empty()) {
            let (key, arn) = entry
                .split_once('=')
                .ok_or_else(|| anyhow!("entry {entry:?} is not <key>=<task-def arn>"))?;
            let key = ImageKey::parse(key.trim()).with_context(|| {
                format!("engine key in {entry:?} is not <major>[py|rs] or pbtb<major>")
            })?;
            let arn = arn.trim();
            if arn.is_empty() {
                return Err(anyhow!("engine {key} has an empty task-def arn"));
            }
            if by_key.insert(key, arn.to_string()).is_some() {
                return Err(anyhow!("engine {key} is registered twice"));
            }
        }
        if by_key.is_empty() {
            return Err(anyhow!("no engines registered"));
        }
        Ok(Self { by_key })
    }

    /// The task definition for one engine line on one runtime. An unregistered
    /// pair is a user-facing error naming what is registered: a config must
    /// never fall back to some other engine, and a bot set to pb-runner must
    /// never silently launch the Python image (or vice versa).
    pub fn resolve(&self, line: EngineLine, runtime: Runtime) -> Result<&str, DomainError> {
        let key = ImageKey::of(line, runtime);
        if let Some(arn) = self.by_key.get(&key) {
            return Ok(arn);
        }
        let line_registered = self.by_key.keys().any(|k| k.line() == line);
        let msg = if line_registered {
            format!(
                "this bot is set to runtime `{runtime}` ({}), but no {runtime} image is \
                 registered for passivbot engine {line} (registered: {})",
                runtime.image_label(),
                self.registered()
            )
        } else {
            format!(
                "this config needs engine {line}, but no image is registered \
                 for it (registered: {})",
                self.registered()
            )
        };
        Err(DomainError::InvalidConfig(msg))
    }

    /// `v7, v8, v8rs, pbtb1` — for messages.
    pub fn registered(&self) -> String {
        self.by_key
            .keys()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// What a bot launch resolves to: the engine its config targets, the runtime
/// the bot is set to, and the task definition registered for that pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchTarget {
    pub engine: EngineLine,
    pub runtime: Runtime,
    pub td_arn: String,
}

/// Port: decide which task definition a bot must launch on. Both launch paths
/// (the user's Run and the auto-restart) go through this so they can never
/// disagree on the engine or the runtime. Takes the already-loaded bot: its
/// `runtime` attribute is half of the routing key on a passivbot line.
#[async_trait]
pub trait LaunchTargetResolver: Send + Sync {
    async fn resolve(&self, bot: &Bot) -> Result<LaunchTarget, DomainError>;
}

/// Routes by the bot's stored config and its runtime attribute: the config
/// picks the engine line, `Bot::runtime` picks the image within a passivbot
/// line, the registered table picks the task definition.
pub struct EngineRoutedResolver {
    configs: Arc<dyn BotConfigRepository>,
    engines: EngineTaskDefinitions,
}

impl EngineRoutedResolver {
    pub fn new(configs: Arc<dyn BotConfigRepository>, engines: EngineTaskDefinitions) -> Self {
        Self { configs, engines }
    }
}

#[async_trait]
impl LaunchTargetResolver for EngineRoutedResolver {
    async fn resolve(&self, bot: &Bot) -> Result<LaunchTarget, DomainError> {
        let config = self.configs.get(&bot.user_id, &bot.id).await?;
        let engine = config.engine_line()?;
        let runtime = bot.runtime;
        // A config written outside the template chooser (the transfer script)
        // or a runtime written to the row by hand never met the check made
        // where each is chosen; both are checked again here, where every
        // launch passes.
        ensure_same_exchange(config.exchange()?, bot.exchange)?;
        engine.ensure_trades_on(runtime, bot.exchange)?;
        let td_arn = self.engines.resolve(engine, runtime)?.to_string();
        Ok(LaunchTarget {
            engine,
            runtime,
            td_arn,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::EngineVersion;
    use crate::domain::exchange::Exchange;

    fn pb(major: u32) -> EngineLine {
        EngineLine::Passivbot(EngineVersion::new(major))
    }

    fn table() -> EngineTaskDefinitions {
        EngineTaskDefinitions::parse("7=arn:v7, 8=arn:v8, 8rs=arn:v8rs").unwrap()
    }

    #[test]
    fn parses_pairs_in_any_order_and_trims() {
        let t = EngineTaskDefinitions::parse(" 8=arn:v8 ,7=arn:v7,").unwrap();
        assert_eq!(t.resolve(pb(7), Runtime::Py).unwrap(), "arn:v7");
        assert_eq!(t.resolve(pb(8), Runtime::Py).unwrap(), "arn:v8");
        assert_eq!(t.registered(), "v7, v8");
    }

    #[test]
    fn runtime_suffix_selects_the_image_within_a_line() {
        let t = table();
        assert_eq!(t.resolve(pb(8), Runtime::Py).unwrap(), "arn:v8");
        assert_eq!(t.resolve(pb(8), Runtime::Rs).unwrap(), "arn:v8rs");
        assert_eq!(t.registered(), "v7, v8, v8rs");
        // An explicit `py` suffix is the same entry as the bare major.
        let t = EngineTaskDefinitions::parse("8py=arn:v8").unwrap();
        assert_eq!(t.resolve(pb(8), Runtime::Py).unwrap(), "arn:v8");
        assert!(EngineTaskDefinitions::parse("8=a,8py=b").is_err());
    }

    #[test]
    fn self_built_engine_line_has_one_image_whatever_the_runtime() {
        let t = EngineTaskDefinitions::parse("8=arn:v8,pbtb1=arn:pbtb1").unwrap();
        for rt in Runtime::ALL {
            assert_eq!(t.resolve(EngineLine::Pbtb(1), rt).unwrap(), "arn:pbtb1");
        }
        assert_eq!(t.registered(), "v8, pbtb1");
        let err = t.resolve(EngineLine::Pbtb(2), Runtime::Py).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("needs engine pbtb2") && msg.contains("v8, pbtb1"),
            "{msg}"
        );
        // A passivbot line is never served by the self-built engine's image.
        assert!(t.resolve(pb(1), Runtime::Py).is_err());
    }

    #[test]
    fn malformed_table_fails_parse() {
        for bad in [
            "",
            "7",
            "x=arn",
            "7=",
            "7=a,7=b",
            "8xx=arn",
            "rs8=arn",
            "8-rs=arn",
            "8 rs=arn",
            "pbtb=arn",
            "pbtb0=arn",
            "pbtbx=arn",
            "pbtb1rs=arn",
            "pbtb1=a,pbtb1=b",
        ] {
            assert!(EngineTaskDefinitions::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn unregistered_engine_is_a_named_config_error() {
        let err = table().resolve(pb(9), Runtime::Py).unwrap_err();
        let msg = err.to_string();
        assert!(matches!(err, DomainError::InvalidConfig(_)), "{msg}");
        assert!(msg.contains("v9") && msg.contains("v7, v8, v8rs"), "{msg}");
    }

    #[test]
    fn unregistered_runtime_on_a_known_line_names_the_runtime() {
        let err = table().resolve(pb(7), Runtime::Rs).unwrap_err();
        let msg = err.to_string();
        assert!(matches!(err, DomainError::InvalidConfig(_)), "{msg}");
        assert!(msg.contains("`rs`") && msg.contains("v7"), "{msg}");
        assert!(msg.contains("v7, v8, v8rs"), "{msg}");
        // It must not read as an unknown line.
        assert!(!msg.contains("no image is registered for it"), "{msg}");
    }

    /// The one stored config every bot reads back.
    struct OneConfig(serde_json::Value);
    #[async_trait]
    impl BotConfigRepository for OneConfig {
        async fn get(
            &self,
            user_id: &str,
            bot_id: &str,
        ) -> Result<crate::domain::botconfig::BotConfig, DomainError> {
            let template = crate::domain::ConfigTemplate {
                name: "t".into(),
                description: None,
                config_data: self.0.clone(),
                version: None,
            };
            crate::domain::botconfig::BotConfig::from_template(
                user_id.into(),
                bot_id.into(),
                &template,
                1,
            )
        }
        async fn save(&self, _c: &crate::domain::botconfig::BotConfig) -> Result<(), DomainError> {
            unreachable!("resolving never writes")
        }
        async fn delete(&self, _u: &str, _b: &str) -> Result<(), DomainError> {
            unreachable!("resolving never writes")
        }
        async fn exists(&self, _u: &str, _b: &str) -> Result<bool, DomainError> {
            Ok(true)
        }
    }

    fn resolver(pbtb: serde_json::Value) -> EngineRoutedResolver {
        let config = serde_json::json!({ "config_version": "v8.1.0", "live": {}, "pbtb": pbtb });
        EngineRoutedResolver::new(Arc::new(OneConfig(config)), table())
    }

    fn bot(exchange: Exchange, runtime: Runtime) -> Bot {
        Bot::new(
            "b".into(),
            "u".into(),
            exchange,
            "b".into(),
            "ak".into(),
            "sk".into(),
            true,
            runtime,
            1,
            1,
        )
    }

    #[tokio::test]
    async fn a_launch_needs_a_config_of_the_bots_exchange() {
        let r = resolver(serde_json::json!({ "exchange": "hyperliquid" }));
        let target = r
            .resolve(&bot(Exchange::Hyperliquid, Runtime::Py))
            .await
            .unwrap();
        assert_eq!(target.td_arn, "arn:v8");

        let err = r
            .resolve(&bot(Exchange::Bybit, Runtime::Py))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("this config is for Hyperliquid"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn a_launch_needs_an_image_that_trades_on_the_bots_exchange() {
        // A runtime written to the row by hand, past the switch's check.
        let r = resolver(serde_json::json!({ "exchange": "hyperliquid" }));
        let err = r
            .resolve(&bot(Exchange::Hyperliquid, Runtime::Rs))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Bybit only"), "{err}");

        let bybit = resolver(serde_json::json!({}));
        let target = bybit
            .resolve(&bot(Exchange::Bybit, Runtime::Rs))
            .await
            .unwrap();
        assert_eq!(target.td_arn, "arn:v8rs");
    }
}
