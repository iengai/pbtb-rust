//! Conversation state and the inbound-update ledger, in the bots table.
//!
//! Item shapes:
//!   pk = telegram_chat#<chat_id>,     sk = <slot>  (state, expires_at)
//!   pk = telegram_update#<update_id>, sk = claim   (expires_at)
//!
//! `expires_at` is the table's TTL attribute. TTL deletion can lag by days, so
//! loading a chat state checks the expiry itself. An update claim holds until
//! the row is deleted.
use crate::domain::conversation::{ConversationRepository, InboundUpdateRepository};
use crate::domain::error::DomainError;
use crate::infra::aws_error::sdk_err;
use crate::infra::botrepository::DynamoBotRepository;
use async_trait::async_trait;
use aws_sdk_dynamodb::error::SdkError;
use aws_sdk_dynamodb::types::AttributeValue;

const UPDATE_SK: &str = "claim";

fn chat_pk(chat_id: i64) -> AttributeValue {
    AttributeValue::S(format!("telegram_chat#{chat_id}"))
}

#[async_trait]
impl ConversationRepository for DynamoBotRepository {
    async fn load(
        &self,
        chat_id: i64,
        slot: &str,
        now: i64,
    ) -> Result<Option<String>, DomainError> {
        let item = self
            .client
            .get_item()
            .table_name(&self.table_name)
            .key("pk", chat_pk(chat_id))
            .key("sk", AttributeValue::S(slot.to_string()))
            // The previous message's write is what this one continues from.
            .consistent_read(true)
            .send()
            .await
            .map_err(|e| sdk_err("DynamoDB get_item failed", e))?
            .item;
        let Some(item) = item else {
            return Ok(None);
        };
        let live = item
            .get("expires_at")
            .and_then(|v| v.as_n().ok())
            .and_then(|n| n.parse::<i64>().ok())
            .is_some_and(|expires_at| expires_at > now);
        Ok(item
            .get("state")
            .and_then(|v| v.as_s().ok())
            .filter(|_| live)
            .cloned())
    }

    async fn save(
        &self,
        chat_id: i64,
        slot: &str,
        state: &str,
        expires_at: i64,
    ) -> Result<(), DomainError> {
        self.client
            .put_item()
            .table_name(&self.table_name)
            .item("pk", chat_pk(chat_id))
            .item("sk", AttributeValue::S(slot.to_string()))
            .item("state", AttributeValue::S(state.to_string()))
            .item("expires_at", AttributeValue::N(expires_at.to_string()))
            .send()
            .await
            .map(|_| ())
            .map_err(|e| sdk_err("DynamoDB put_item failed", e))
    }

    async fn clear(&self, chat_id: i64, slot: &str) -> Result<(), DomainError> {
        self.client
            .delete_item()
            .table_name(&self.table_name)
            .key("pk", chat_pk(chat_id))
            .key("sk", AttributeValue::S(slot.to_string()))
            .send()
            .await
            .map(|_| ())
            .map_err(|e| sdk_err("DynamoDB delete_item failed", e))
    }
}

#[async_trait]
impl InboundUpdateRepository for DynamoBotRepository {
    async fn claim_update(&self, update_id: u32, expires_at: i64) -> Result<bool, DomainError> {
        let res = self
            .client
            .put_item()
            .table_name(&self.table_name)
            .item(
                "pk",
                AttributeValue::S(format!("telegram_update#{update_id}")),
            )
            .item("sk", AttributeValue::S(UPDATE_SK.to_string()))
            .item("expires_at", AttributeValue::N(expires_at.to_string()))
            .condition_expression("attribute_not_exists(pk)")
            .send()
            .await;
        match res {
            Ok(_) => Ok(true),
            Err(SdkError::ServiceError(err))
                if err.err().is_conditional_check_failed_exception() =>
            {
                Ok(false)
            }
            Err(e) => Err(sdk_err("DynamoDB put_item failed", e)),
        }
    }
}
