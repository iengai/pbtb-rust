//! The push entrance, end to end: an HTTP request in, the real handlers and
//! DynamoDB Local behind it, Bot API calls out.

mod common;

use bytes::Bytes;
use common::telegram::{CHAT_ID, USER_ID, callback, text_message};
use common::{Harness, NOW};
use http::{Method, Request, StatusCode};
use pbtb_rust::domain::bot::Bot;
use pbtb_rust::domain::conversation::{ConversationRepository, InboundUpdateRepository};
use pbtb_rust::domain::engine::Runtime;
use pbtb_rust::domain::error::DomainError;
use pbtb_rust::domain::exchange::Exchange;
use serde_json::{Value, json};

const SECRET: &str = "a-webhook-secret";
const BOT_ID: &str = "alpha";

macro_rules! harness {
    () => {
        match Harness::start().await {
            Some(h) => h,
            None => return,
        }
    };
}

fn push(update: &Value, secret: Option<&str>) -> Request<Bytes> {
    let mut request = Request::builder().method(Method::POST).uri("/");
    if let Some(secret) = secret {
        request = request.header("X-Telegram-Bot-Api-Secret-Token", secret);
    }
    request
        .body(Bytes::from(update.to_string()))
        .expect("a request")
}

/// `update` under an id of its own, as Telegram numbers them.
fn numbered(mut update: Value, id: u32) -> Value {
    update["update_id"] = json!(id);
    update
}

fn a_bot() -> Bot {
    Bot::new(
        BOT_ID.to_string(),
        USER_ID.to_string(),
        Exchange::Bybit,
        BOT_ID.to_string(),
        "ak".to_string(),
        "sk".to_string(),
        false,
        Runtime::Py,
        NOW,
        NOW,
    )
}

#[tokio::test]
async fn a_request_without_the_secret_reaches_no_handler() {
    let h = harness!();
    let webhook = h.webhook(SECRET);
    let update = numbered(text_message(USER_ID, "List"), 1);

    for secret in [None, Some(""), Some("a-webhook-secreT"), Some("a-webhook")] {
        let response = webhook.handle(push(&update, secret)).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{secret:?}");
    }
    assert!(h.telegram.calls().await.is_empty());

    // A refused request must not have used up the id of the real one.
    let response = webhook.handle(push(&update, Some(SECRET))).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(h.transcript().await.contains("No bots configured yet"));
}

#[tokio::test]
async fn an_update_delivered_twice_is_carried_out_once() {
    let h = harness!();
    let webhook = h.webhook(SECRET);
    let update = numbered(text_message(USER_ID, "List"), 7);

    for _ in 0..2 {
        let response = webhook.handle(push(&update, Some(SECRET))).await;
        assert_eq!(response.status(), StatusCode::OK);
    }
    assert_eq!(h.telegram.calls().await.len(), 1);
}

#[tokio::test]
async fn an_unreadable_body_is_not_asked_for_again() {
    let h = harness!();
    let response = h
        .webhook(SECRET)
        .handle(push(&json!("not an update"), Some(SECRET)))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
}

/// Each update meets a `Webhook` of its own, as it does when consecutive
/// messages land on different function instances.
#[tokio::test]
async fn a_selection_survives_a_new_instance() {
    let h = harness!();
    h.given_bot(a_bot()).await;

    let select = numbered(callback(USER_ID, &format!("select_bot:{BOT_ID}")), 1);
    h.webhook(SECRET).handle(push(&select, Some(SECRET))).await;
    let ask = numbered(text_message(USER_ID, "Runtime"), 2);
    h.webhook(SECRET).handle(push(&ask, Some(SECRET))).await;

    let transcript = h.transcript().await;
    assert!(
        transcript.contains(&format!("Bot: {BOT_ID}")),
        "{transcript}"
    );
}

#[tokio::test]
async fn adding_a_bot_across_instances_leaves_no_credentials_behind() {
    let h = harness!();
    let steps = ["Add bot", "beta", "Bybit", "the-api-key", "the-secret-key"];

    for (i, text) in steps.iter().enumerate() {
        let update = numbered(text_message(USER_ID, text), i as u32 + 1);
        h.webhook(SECRET).handle(push(&update, Some(SECRET))).await;
        if *text == "the-api-key" {
            let held = h.bots.load(CHAT_ID, "dialogue", NOW).await.expect("load");
            assert!(
                held.as_deref().is_some_and(|s| s.contains("the-api-key")),
                "{held:?} {}",
                h.transcript().await
            );
        }
    }

    let transcript = h.transcript().await;
    assert!(
        transcript.contains("Bot added successfully"),
        "{transcript}"
    );
    assert_eq!(
        h.bots.load(CHAT_ID, "dialogue", NOW).await.expect("load"),
        None
    );
}

#[tokio::test]
async fn a_conversation_expires() {
    let h = harness!();
    h.bots
        .save(1, "dialogue", "x", NOW + 10)
        .await
        .expect("save");
    let at = |now| h.bots.load(1, "dialogue", now);
    assert_eq!(at(NOW + 9).await.expect("load").as_deref(), Some("x"));
    assert_eq!(at(NOW + 10).await.expect("load"), None);
}

#[tokio::test]
async fn a_state_that_does_not_parse_starts_the_chat_over() {
    let h = harness!();
    h.bots
        .save(CHAT_ID, "dialogue", "{\"Gone\":{}}", NOW + 10)
        .await
        .expect("save");
    assert!(h.send(text_message(USER_ID, "List")).await);
    assert!(h.transcript().await.contains("No bots configured yet"));
}

#[tokio::test]
async fn an_update_id_is_claimed_once() {
    let h = harness!();
    assert!(h.bots.claim_update(5, NOW + 10).await.expect("claim"));
    assert!(!h.bots.claim_update(5, NOW + 10).await.expect("claim"));
    assert!(h.bots.claim_update(6, NOW + 10).await.expect("claim"));
}

/// Reads fail, as they do while DynamoDB is unreachable.
struct Unreadable;

#[async_trait::async_trait]
impl ConversationRepository for Unreadable {
    async fn load(&self, _: i64, _: &str, _: i64) -> Result<Option<String>, DomainError> {
        Err(DomainError::CorruptRecord("unreadable".to_string()))
    }
    async fn save(&self, _: i64, _: &str, _: &str, _: i64) -> Result<(), DomainError> {
        Ok(())
    }
    async fn clear(&self, _: i64, _: &str) -> Result<(), DomainError> {
        Ok(())
    }
}

#[tokio::test]
async fn a_chat_whose_state_cannot_be_read_is_told_so() {
    let mut h = harness!();
    h.with_conversations(std::sync::Arc::new(Unreadable));
    for update in [
        text_message(USER_ID, "List"),
        callback(USER_ID, &format!("select_bot:{BOT_ID}")),
    ] {
        let before = h.telegram.calls().await.len();
        assert!(h.send(update).await);
        assert!(h.telegram.calls().await.len() > before);
    }
    assert!(h.transcript().await.contains("Please try again"));
}
