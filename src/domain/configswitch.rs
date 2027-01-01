use crate::domain::botconfig::BotConfig;
use crate::domain::error::DomainError;
use async_trait::async_trait;

/// Which kind of config change a recorded switch represents.
///
/// Only whole-template switches are recorded today (the return curve is
/// annotated with when a bot switched config). The enum leaves room to record
/// in-place edits (risk level, side toggles) later without a storage change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigSwitchKind {
    Template,
}

impl ConfigSwitchKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ConfigSwitchKind::Template => "template",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "template" => Some(ConfigSwitchKind::Template),
            _ => None,
        }
    }
}

/// A point-in-time record that a bot switched to a named config. Events are
/// appended, never overwritten, so together they form the timeline the
/// return-curve chart annotates and a real account's trade totals may open at.
/// `applied_at` is the same timestamp stamped on
/// the saved config, in Unix seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigSwitchEvent {
    pub user_id: String,
    pub bot_id: String,
    pub kind: ConfigSwitchKind,
    pub template_name: String,
    /// The start of the applied config's fingerprint
    /// ([`crate::domain::configlineage::fingerprint`]), which tells apart two
    /// contents of one template. `None` or empty where none was
    /// recorded.
    pub template_version: Option<String>,
    pub applied_at: i64,
}

const VERSION_CHARS: usize = 12;

impl ConfigSwitchEvent {
    /// A bot taking `config`, the one just saved for it.
    pub fn of_config(config: &BotConfig) -> Self {
        let mut version = config.fingerprint();
        version.truncate(VERSION_CHARS);
        Self::template(
            config.user_id.clone(),
            config.bot_id.clone(),
            config.template_name.clone(),
            Some(version),
            config.updated_at,
        )
    }

    /// A switch to a whole template — the only kind recorded today.
    pub fn template(
        user_id: String,
        bot_id: String,
        template_name: String,
        template_version: Option<String>,
        applied_at: i64,
    ) -> Self {
        Self {
            user_id,
            bot_id,
            kind: ConfigSwitchKind::Template,
            template_name,
            template_version,
            applied_at,
        }
    }
}

/// How long before a config switch a re-funding still counts as the money put
/// in for that config: funding an account and settling on its config take
/// several switches, while a config chosen later runs on what the earlier ones
/// left.
const SETTLING_S: i64 = 30 * 86_400;

/// What a real account's trade totals open at. The account may have been
/// traded by other configs, or by hand, before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartKind {
    /// The day its present capital arrived, on an account that had been
    /// emptied, when the config was chosen by then or soon after
    /// ([`SETTLING_S`]): what it made is what it holds beyond what was put in.
    Refunding,
    /// The recorded switch to the present config, when it was chosen: until
    /// the bot's next start its task still trades the one before. Applying
    /// the same template again is no new choice.
    ConfigSwitch,
    /// When the bot was added, with neither of the others on record.
    Added,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TotalsStart {
    /// Unix milliseconds (UTC).
    pub since_ms: i64,
    pub kind: StartKind,
}

impl TotalsStart {
    /// `refunded_at`, the last re-funding, and `added_at` in Unix seconds;
    /// `switches` oldest first.
    pub fn of(refunded_at: Option<i64>, switches: &[ConfigSwitchEvent], added_at: i64) -> Self {
        let chosen = switches
            .chunk_by(|a, b| a.template_name == b.template_name)
            .last()
            .map(|run| run[0].applied_at);
        let (since, kind) = match (refunded_at, chosen) {
            (Some(at), None) => (at, StartKind::Refunding),
            (Some(at), Some(chosen)) if chosen.saturating_sub(at) <= SETTLING_S => {
                (at, StartKind::Refunding)
            }
            (_, Some(chosen)) => (chosen, StartKind::ConfigSwitch),
            (None, None) => (added_at, StartKind::Added),
        };
        Self {
            since_ms: since.saturating_mul(1000),
            kind,
        }
    }
}

/// Domain port for the per-bot config-switch timeline. Reads are fallible and an
/// `Err` is a genuine fault, never collapsed into an empty timeline (see
/// docs/conventions.md § Error Handling).
#[async_trait]
pub trait ConfigSwitchRepository: Send + Sync {
    /// Append one switch event to the bot's timeline.
    async fn record(&self, event: &ConfigSwitchEvent) -> Result<(), DomainError>;

    /// The bot's switch timeline, oldest first. Consumed by the return-curve
    /// collector to mark on the chart when each config was chosen, and by the
    /// use cases that total a real account's trades from the last one on.
    async fn list_for_bot(
        &self,
        user_id: &str,
        bot_id: &str,
    ) -> Result<Vec<ConfigSwitchEvent>, DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals_open_where_the_present_config_got_its_money() {
        let switch = |at: i64| {
            ConfigSwitchEvent::template("u".into(), "b".into(), format!("tpl-{at}"), None, at)
        };
        let switches = [switch(20), switch(30)];
        let start = |refunded, switches: &[_]| {
            let s = TotalsStart::of(refunded, switches, 10);
            (s.since_ms, s.kind)
        };
        // Switches soon after the re-funding settle on what to run with it.
        assert_eq!(start(Some(25), &switches), (25_000, StartKind::Refunding));
        assert_eq!(start(Some(35), &switches), (35_000, StartKind::Refunding));
        assert_eq!(start(Some(25), &[]), (25_000, StartKind::Refunding));
        // A config chosen long after does not answer for what the money lost before.
        let late = 25 + SETTLING_S + 1;
        assert_eq!(
            start(Some(25), &[switch(late)]),
            (late * 1000, StartKind::ConfigSwitch)
        );
        assert_eq!(
            start(Some(25), &[switch(late - 1)]),
            (25_000, StartKind::Refunding)
        );
        assert_eq!(start(None, &switches), (30_000, StartKind::ConfigSwitch));
        // Applied again, the present config keeps its start.
        let again = ConfigSwitchEvent {
            applied_at: 90,
            ..switch(30)
        };
        assert_eq!(
            start(None, &[switch(20), switch(30), again]),
            (30_000, StartKind::ConfigSwitch)
        );
        assert_eq!(start(None, &[]), (10_000, StartKind::Added));
    }
}
