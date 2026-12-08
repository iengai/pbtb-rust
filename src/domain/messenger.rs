use crate::domain::error::DomainError;
use async_trait::async_trait;

/// Sends a plain-text message to one Telegram chat.
#[async_trait]
pub trait UserMessenger: Send + Sync {
    async fn send(&self, chat_id: i64, text: &str) -> Result<(), DomainError>;
}
