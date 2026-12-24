//! The dialogue storage behind the handlers: teloxide's `Storage`, over the
//! domain's conversation port.
//!
//! State lives outside the process because consecutive messages of one chat can
//! reach different processes: the webhook function keeps nothing between
//! invocations that a later one can rely on.
use std::sync::Arc;

use serde::{Serialize, de::DeserializeOwned};
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use teloxide::dispatching::dialogue::Storage;
use teloxide::types::ChatId;

use super::states::{BotContext, DialogueState};
use crate::domain::clock::Clock;
use crate::domain::conversation::ConversationRepository;
use crate::domain::error::DomainError;

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// A per-chat state the handlers keep between messages.
pub trait ChatState: Default + Serialize + DeserializeOwned + Send + Sync + 'static {
    /// The name it is stored under.
    const SLOT: &'static str;
    /// Seconds after its last write that it is forgotten.
    const TTL: i64;
    /// Whether it says nothing the default does not. An idle state is removed
    /// rather than stored, so finishing or cancelling the add-bot dialogue also
    /// removes the credentials it was holding.
    fn is_idle(&self) -> bool;
}

impl ChatState for DialogueState {
    const SLOT: &'static str = "dialogue";
    /// Long enough to fetch a key from the exchange's site, short enough that an
    /// abandoned dialogue neither keeps credentials nor takes tomorrow's "yes"
    /// for an answer.
    const TTL: i64 = 60 * 60;

    fn is_idle(&self) -> bool {
        matches!(self, DialogueState::Start)
    }
}

impl ChatState for BotContext {
    const SLOT: &'static str = "context";
    const TTL: i64 = 30 * 24 * 60 * 60;

    fn is_idle(&self) -> bool {
        self.selected_bot_id.is_none()
    }
}

pub struct ChatStorage<D> {
    conversations: Arc<dyn ConversationRepository>,
    clock: Arc<dyn Clock>,
    state: PhantomData<fn() -> D>,
}

impl<D: ChatState> ChatStorage<D> {
    pub fn new(conversations: Arc<dyn ConversationRepository>, clock: Arc<dyn Clock>) -> Arc<Self> {
        Arc::new(Self {
            conversations,
            clock,
            state: PhantomData,
        })
    }
}

impl<D: ChatState> Storage<D> for ChatStorage<D> {
    type Error = DomainError;

    fn remove_dialogue(self: Arc<Self>, chat_id: ChatId) -> BoxFuture<Result<(), DomainError>> {
        Box::pin(async move { self.conversations.clear(chat_id.0, D::SLOT).await })
    }

    fn update_dialogue(
        self: Arc<Self>,
        chat_id: ChatId,
        dialogue: D,
    ) -> BoxFuture<Result<(), DomainError>> {
        Box::pin(async move {
            if dialogue.is_idle() {
                return self.conversations.clear(chat_id.0, D::SLOT).await;
            }
            // The error names the slot only: a serializer message can quote the
            // value, and the value can be a secret key.
            let state = serde_json::to_string(&dialogue).map_err(|_| {
                DomainError::CorruptRecord(format!("chat {} state did not serialize", D::SLOT))
            })?;
            self.conversations
                .save(chat_id.0, D::SLOT, &state, self.clock.now() + D::TTL)
                .await
        })
    }

    fn get_dialogue(self: Arc<Self>, chat_id: ChatId) -> BoxFuture<Result<Option<D>, DomainError>> {
        Box::pin(async move {
            let stored = self
                .conversations
                .load(chat_id.0, D::SLOT, self.clock.now())
                .await?;
            Ok(stored.and_then(|state| {
                let parsed = serde_json::from_str(&state).ok();
                if parsed.is_none() {
                    // A state another version of the bot wrote. Failing the read
                    // would refuse the chat's every message until it expired.
                    tracing::warn!(
                        chat_id = chat_id.0,
                        slot = D::SLOT,
                        "stored chat state does not parse; starting over"
                    );
                }
                parsed
            }))
        })
    }
}
