use crate::domain::exchange::Exchange;
use serde::{Deserialize, Serialize};

#[derive(Clone, Default, Serialize, Deserialize)]
pub enum DialogueState {
    #[default]
    Start,
    ReceiveBotName,
    ReceiveExchange {
        name: String,
    },
    ReceiveApiKey {
        name: String,
        exchange: Exchange,
    },
    ReceiveSecretKey {
        name: String,
        exchange: Exchange,
        api_key: String,
    },
    ConfirmDelete {
        bot_id: String,
    },
    /// Awaiting yes/no after an add hit an existing bot of the same name. Holds
    /// the entered credentials so a confirmed overwrite can save without
    /// re-prompting.
    ConfirmOverwriteBot {
        name: String,
        exchange: Exchange,
        api_key: String,
        secret_key: String,
    },
}

/// Main state that tracks selected bot (if any)
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct BotContext {
    pub selected_bot_id: Option<String>,
}
