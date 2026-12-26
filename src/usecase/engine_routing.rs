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
/// The `Paper` ones are the images a line keeps for paper bots alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ImageKey {
    Passivbot(u32, Runtime),
    PassivbotPaper(u32),
    Pbtb(u32),
    PbtbPaper(u32),
}

/// Ends the key of a paper-only image: `8rs-paper`, `pbtb1-paper`.
const PAPER_SUFFIX: &str = "-paper";

impl ImageKey {
    /// `8` -> passivbot (8, Py); `8py` -> (8, Py); `8rs` -> (8, Rs);
    /// `8rs-paper` -> line 8's paper-only pb-runner image;
    /// `pbtb1` -> self-built engine line 1, `pbtb1-paper` its paper-only
    /// image. Anything else is an error: a typo in the table must never
    /// silently register a line.
    fn parse(key: &str) -> Result<Self> {
        let (key, paper) = match key.strip_suffix(PAPER_SUFFIX) {
            Some(key) => (key, true),
            None => (key, false),
        };
        if let Some(major) = key.strip_prefix(PBTB_ENGINE) {
            let major: u32 = major
                .parse()
                .context("engine major after `pbtb` is not a number")?;
            if major == 0 {
                return Err(anyhow!("engine major must be positive"));
            }
            return Ok(if paper {
                Self::PbtbPaper(major)
            } else {
                Self::Pbtb(major)
            });
        }
        let digits_end = key.find(|c: char| !c.is_ascii_digit()).unwrap_or(key.len());
        let (digits, suffix) = key.split_at(digits_end);
        let major: u32 = digits.parse().context("engine major is not a number")?;
        let runtime = if suffix.is_empty() {
            Runtime::default()
        } else {
            suffix.parse::<Runtime>()?
        };
        if paper {
            if runtime != Runtime::Rs {
                return Err(anyhow!("a paper-only passivbot image is a pb-runner one"));
            }
            return Ok(Self::PassivbotPaper(major));
        }
        Ok(Self::Passivbot(major, runtime))
    }

    /// The line's shared image: what a bot with an exchange account launches
    /// on, and a paper bot with no paper-only image to take. The runtime only
    /// matters on a passivbot line.
    fn shared(line: EngineLine, runtime: Runtime) -> Self {
        match line {
            EngineLine::Passivbot(v) => Self::Passivbot(v.major(), runtime),
            EngineLine::Pbtb(m) => Self::Pbtb(m),
        }
    }

    /// The key of the paper-only image for a paper bot, registered or not.
    /// `None` for a `py` bot on a line whose Python image has a paper account:
    /// that image serves it.
    fn paper(line: EngineLine, runtime: Runtime) -> Option<Self> {
        match line {
            EngineLine::Passivbot(v) if line.keeps_paper_apart() || runtime == Runtime::Rs => {
                Some(Self::PassivbotPaper(v.major()))
            }
            EngineLine::Passivbot(_) => None,
            EngineLine::Pbtb(m) => Some(Self::PbtbPaper(m)),
        }
    }

    fn line(self) -> EngineLine {
        match self {
            Self::Passivbot(m, _) | Self::PassivbotPaper(m) => {
                EngineLine::Passivbot(crate::domain::EngineVersion::new(m))
            }
            Self::Pbtb(m) | Self::PbtbPaper(m) => EngineLine::Pbtb(m),
        }
    }
}

/// `v8` for the Python image, `v8rs` for pb-runner, `v8rs-paper` for its
/// paper-only image, `pbtb1` and `pbtb1-paper` for the self-built engine: the
/// table's own key syntax (with a `v` on passivbot lines), so a message names
/// the entry the operator has to add.
impl std::fmt::Display for ImageKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Passivbot(m, Runtime::Py) => write!(f, "v{m}"),
            Self::Passivbot(m, rt) => write!(f, "v{m}{rt}"),
            Self::PassivbotPaper(m) => write!(f, "v{m}{}{PAPER_SUFFIX}", Runtime::Rs),
            Self::Pbtb(m) => write!(f, "{PBTB_ENGINE}{m}"),
            Self::PbtbPaper(m) => write!(f, "{PBTB_ENGINE}{m}{PAPER_SUFFIX}"),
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
/// the same line, `rs-paper` the pb-runner image only the line's paper bots
/// launch on. `pbtb<major>` is a line of the self-built engine, and
/// `pbtb<major>-paper` the image only its paper bots launch on.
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
                format!(
                    "engine key in {entry:?} is not <major>[py|rs|rs-paper] or pbtb<major>[-paper]"
                )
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

    /// The task definition for one engine line on one runtime, for a paper bot
    /// or one with an exchange account. An unregistered pair is a user-facing
    /// error naming what is registered: a config must never fall back to some
    /// other engine, a bot set to pb-runner must never silently launch the
    /// Python image (or vice versa), and a paper bot must never launch from an
    /// entry its line keeps for live bots. Where the line has no such rule, a
    /// paper bot takes the paper-only image if there is one, else the shared.
    pub fn resolve(
        &self,
        line: EngineLine,
        runtime: Runtime,
        paper: bool,
    ) -> Result<&str, DomainError> {
        let shared = ImageKey::shared(line, runtime);
        let key = match ImageKey::paper(line, runtime).filter(|_| paper) {
            Some(k) if line.keeps_paper_apart() || self.by_key.contains_key(&k) => k,
            _ => shared,
        };
        if let Some(arn) = self.by_key.get(&key) {
            if matches!(key, ImageKey::PassivbotPaper(_)) && runtime != Runtime::Rs {
                return Err(DomainError::InvalidConfig(format!(
                    "this is a paper bot, and {} has no paper account on engine {line}; \
                     set the bot's runtime to `{}` ({})",
                    runtime.image_label(),
                    Runtime::Rs,
                    Runtime::Rs.image_label()
                )));
            }
            return Ok(arn);
        }
        let line_registered = self.by_key.keys().any(|k| k.line() == line);
        let msg = if matches!(key, ImageKey::PassivbotPaper(_)) {
            format!(
                "this is a paper bot, which launches on engine {line} only from the \
                 image registered as {key}, and there is none (registered: {})",
                self.registered()
            )
        } else if line_registered && line.has_runtimes() {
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
/// `runtime` attribute picks the image on a passivbot line, and whether it is
/// paper picks the line's paper-only image.
#[async_trait]
pub trait LaunchTargetResolver: Send + Sync {
    async fn resolve(&self, bot: &Bot) -> Result<LaunchTarget, DomainError>;
}

/// Routes by the bot's stored config and its runtime attribute: the config
/// picks the engine line, `Bot::runtime` picks the image within a passivbot
/// line, `Bot::is_paper` the line's paper-only image (required before v9, used
/// where registered elsewhere), the registered table picks the task definition.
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
        let td_arn = self
            .engines
            .resolve(engine, runtime, bot.is_paper())?
            .to_string();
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
        assert_eq!(t.resolve(pb(7), Runtime::Py, false).unwrap(), "arn:v7");
        assert_eq!(t.resolve(pb(8), Runtime::Py, false).unwrap(), "arn:v8");
        assert_eq!(t.registered(), "v7, v8");
    }

    #[test]
    fn runtime_suffix_selects_the_image_within_a_line() {
        let t = table();
        assert_eq!(t.resolve(pb(8), Runtime::Py, false).unwrap(), "arn:v8");
        assert_eq!(t.resolve(pb(8), Runtime::Rs, false).unwrap(), "arn:v8rs");
        assert_eq!(t.registered(), "v7, v8, v8rs");
        // An explicit `py` suffix is the same entry as the bare major.
        let t = EngineTaskDefinitions::parse("8py=arn:v8").unwrap();
        assert_eq!(t.resolve(pb(8), Runtime::Py, false).unwrap(), "arn:v8");
        assert!(EngineTaskDefinitions::parse("8=a,8py=b").is_err());
    }

    #[test]
    fn self_built_engine_line_has_one_image_whatever_the_runtime() {
        let t = EngineTaskDefinitions::parse("8=arn:v8,pbtb1=arn:pbtb1").unwrap();
        for rt in Runtime::ALL {
            assert_eq!(
                t.resolve(EngineLine::Pbtb(1), rt, false).unwrap(),
                "arn:pbtb1"
            );
        }
        assert_eq!(t.registered(), "v8, pbtb1");
        let err = t
            .resolve(EngineLine::Pbtb(2), Runtime::Py, false)
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("needs engine pbtb2") && msg.contains("v8, pbtb1"),
            "{msg}"
        );
        // A passivbot line is never served by the self-built engine's image.
        assert!(t.resolve(pb(1), Runtime::Py, false).is_err());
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
            "8-paper=arn",
            "9-paper=arn",
            "8py-paper=arn",
            "8rspaper=arn",
            "8rs-paper=a,8rs-paper=b",
            "pbtb1rs-paper=arn",
            "pbtb0-paper=arn",
            "pbtb1-paper-paper=arn",
            "pbtb=arn",
            "pbtb0=arn",
            "pbtbx=arn",
            "pbtb1rs=arn",
            "pbtb1=a,pbtb1=b",
        ] {
            assert!(EngineTaskDefinitions::parse(bad).is_err(), "{bad:?}");
        }
    }

    const PAPER_TABLE: &str = "8=arn:v8,8rs=arn:v8rs,8rs-paper=arn:v8paper,\
                               9=arn:v9,9rs=arn:v9rs,pbtb1=arn:pbtb1";

    #[test]
    fn a_line_8_paper_bot_launches_on_the_paper_entry_alone() {
        let t = EngineTaskDefinitions::parse(PAPER_TABLE).unwrap();
        assert_eq!(
            t.registered(),
            "v8, v8rs, v9, v9rs, v8rs-paper, pbtb1",
            "the paper entry is named by its own key"
        );
        assert_eq!(t.resolve(pb(8), Runtime::Rs, true).unwrap(), "arn:v8paper");
        assert_eq!(t.resolve(pb(8), Runtime::Rs, false).unwrap(), "arn:v8rs");
        // The Python image would sign exchange requests with the key `paper`.
        let err = t.resolve(pb(8), Runtime::Py, true).unwrap_err();
        assert!(err.to_string().contains("runtime to `rs`"), "{err}");
    }

    #[test]
    fn a_line_8_paper_bot_is_refused_without_a_paper_entry() {
        // On either runtime: advice to switch to `rs` would lead nowhere.
        for rt in Runtime::ALL {
            let err = table().resolve(pb(8), rt, true).unwrap_err();
            let msg = err.to_string();
            assert!(matches!(err, DomainError::InvalidConfig(_)), "{msg}");
            assert!(msg.contains("registered as v8rs-paper"), "{msg}");
        }
        // Nor does a paper entry serve a bot with an exchange account.
        let t = EngineTaskDefinitions::parse("8rs-paper=arn:v8paper").unwrap();
        assert!(t.resolve(pb(8), Runtime::Rs, false).is_err());
    }

    #[test]
    fn paper_bots_elsewhere_share_the_lines_entry_without_one() {
        let t = EngineTaskDefinitions::parse(PAPER_TABLE).unwrap();
        assert_eq!(t.resolve(pb(9), Runtime::Py, true).unwrap(), "arn:v9");
        assert_eq!(t.resolve(pb(9), Runtime::Rs, true).unwrap(), "arn:v9rs");
        assert_eq!(
            t.resolve(EngineLine::Pbtb(1), Runtime::Py, true).unwrap(),
            "arn:pbtb1"
        );
    }

    #[test]
    fn a_registered_paper_image_takes_the_lines_paper_bots_only() {
        let t = EngineTaskDefinitions::parse(
            "9=arn:v9,9rs=arn:v9rs,9rs-paper=arn:v9paper,pbtb1=arn:pbtb1,pbtb1-paper=arn:ppaper",
        )
        .unwrap();
        assert_eq!(t.registered(), "v9, v9rs, v9rs-paper, pbtb1, pbtb1-paper");
        assert_eq!(t.resolve(pb(9), Runtime::Rs, true).unwrap(), "arn:v9paper");
        assert_eq!(t.resolve(pb(9), Runtime::Rs, false).unwrap(), "arn:v9rs");
        assert_eq!(t.resolve(pb(9), Runtime::Py, true).unwrap(), "arn:v9");
        for rt in Runtime::ALL {
            let engine = EngineLine::Pbtb(1);
            assert_eq!(t.resolve(engine, rt, true).unwrap(), "arn:ppaper");
            assert_eq!(t.resolve(engine, rt, false).unwrap(), "arn:pbtb1");
        }
        // A paper image alone serves no bot with an exchange account.
        let t = EngineTaskDefinitions::parse("pbtb1-paper=arn,9rs-paper=arn").unwrap();
        let err = t
            .resolve(EngineLine::Pbtb(1), Runtime::Py, false)
            .unwrap_err();
        assert!(err.to_string().contains("needs engine pbtb1"), "{err}");
        assert!(t.resolve(pb(9), Runtime::Rs, false).is_err());
    }

    #[test]
    fn unregistered_engine_is_a_named_config_error() {
        let err = table().resolve(pb(9), Runtime::Py, false).unwrap_err();
        let msg = err.to_string();
        assert!(matches!(err, DomainError::InvalidConfig(_)), "{msg}");
        assert!(msg.contains("v9") && msg.contains("v7, v8, v8rs"), "{msg}");
    }

    #[test]
    fn unregistered_runtime_on_a_known_line_names_the_runtime() {
        let err = table().resolve(pb(7), Runtime::Rs, false).unwrap_err();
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

    #[tokio::test]
    async fn a_launch_routes_a_paper_bot_by_its_key() {
        let r = resolver(serde_json::json!({}));
        let mut paper = bot(Exchange::Bybit, Runtime::Rs);
        paper.api_key = crate::domain::bot::PAPER_API_KEY.into();
        let err = r.resolve(&paper).await.unwrap_err();
        assert!(err.to_string().contains("v8rs-paper"), "{err}");

        let r = EngineRoutedResolver::new(
            r.configs.clone(),
            EngineTaskDefinitions::parse(PAPER_TABLE).unwrap(),
        );
        assert_eq!(r.resolve(&paper).await.unwrap().td_arn, "arn:v8paper");
    }
}
