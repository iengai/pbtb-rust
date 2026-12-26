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
/// return-curve chart annotates and a real account's trade totals open at.
/// `applied_at` is the same timestamp stamped on
/// the saved config, in Unix seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigSwitchEvent {
    pub user_id: String,
    pub bot_id: String,
    pub kind: ConfigSwitchKind,
    pub template_name: String,
    pub template_version: Option<String>,
    pub applied_at: i64,
}

impl ConfigSwitchEvent {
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

/// Where the trades of a bot's present config begin on its account, which may
/// have been traded by other configs, or by hand, before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfigStart {
    /// Unix milliseconds (UTC).
    pub since_ms: i64,
    /// Whether that is the last recorded config switch, when the config was
    /// chosen: until the bot's next start its task still trades the one before; else, with none
    /// recorded, it is when the bot was added.
    pub switched: bool,
}

impl ConfigStart {
    /// `switches` oldest first; `added_at` in Unix seconds.
    pub fn of(switches: &[ConfigSwitchEvent], added_at: i64) -> Self {
        let last = switches.last().map(|s| s.applied_at);
        Self {
            since_ms: last.unwrap_or(added_at).saturating_mul(1000),
            switched: last.is_some(),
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
