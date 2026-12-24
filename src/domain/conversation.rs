use crate::domain::error::DomainError;
use async_trait::async_trait;

/// Where a chat stands in a multi-step exchange, kept between messages.
///
/// The state is opaque here: its shape belongs to the adapter that runs the
/// conversation. It can hold exchange credentials a user is part-way through
/// entering, so it must never be logged, and it always carries an expiry.
#[async_trait]
pub trait ConversationRepository: Send + Sync {
    /// The state stored for `chat_id` under `slot`, or `None` when there is none
    /// or it expired at or before `now`. Reads its own latest write.
    async fn load(&self, chat_id: i64, slot: &str, now: i64)
    -> Result<Option<String>, DomainError>;

    /// Replace the state stored for `chat_id` under `slot`.
    async fn save(
        &self,
        chat_id: i64,
        slot: &str,
        state: &str,
        expires_at: i64,
    ) -> Result<(), DomainError>;

    /// Forget the state stored for `chat_id` under `slot`, if any.
    async fn clear(&self, chat_id: i64, slot: &str) -> Result<(), DomainError>;
}

/// Which pushed updates have been taken up already.
#[async_trait]
pub trait InboundUpdateRepository: Send + Sync {
    /// Claim `update_id`. `true` for exactly one caller; `false` for every later
    /// one, until `expires_at` has passed.
    ///
    /// Telegram pushes an update again when it did not see an answer, which
    /// includes one that was carried out by a function that then timed out. The
    /// claim keeps such a repeat from pressing Run or Restart a second time.
    async fn claim_update(&self, update_id: u32, expires_at: i64) -> Result<bool, DomainError>;
}
