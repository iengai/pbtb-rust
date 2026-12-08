use crate::domain::error::DomainError;
use crate::domain::messenger::UserMessenger;
use anyhow::Result;
use async_trait::async_trait;
use std::time::Duration;

const API_BASE: &str = "https://api.telegram.org";

/// [`UserMessenger`] over the Bot API's `sendMessage`, for binaries that send
/// without running the bot (the task-state lambda).
pub struct TelegramMessenger {
    http: reqwest::Client,
    base: String,
    token: String,
}

impl TelegramMessenger {
    pub fn new(token: String) -> Result<Self> {
        Self::with_base(API_BASE.to_string(), token)
    }

    pub fn with_base(base: String, token: String) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(4))
            .build()?;
        Ok(Self { http, base, token })
    }
}

#[async_trait]
impl UserMessenger for TelegramMessenger {
    async fn send(&self, chat_id: i64, text: &str) -> Result<(), DomainError> {
        let url = format!("{}/bot{}/sendMessage", self.base, self.token);
        // The token is part of the URL, and reqwest's errors print their URL:
        // `without_url` keeps it out of every log line.
        let resp = self
            .http
            .post(url)
            .json(&serde_json::json!({ "chat_id": chat_id, "text": text }))
            .send()
            .await
            .map_err(|e| DomainError::repository("telegram sendMessage", e.without_url()))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(DomainError::repository(
                "telegram sendMessage",
                std::io::Error::other(format!("HTTP {status}: {body}")),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const TOKEN: &str = "123:secret-token";

    #[tokio::test]
    async fn posts_chat_and_text_to_send_message() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(format!("/bot{TOKEN}/sendMessage")))
            .and(body_json(
                serde_json::json!({ "chat_id": 42, "text": "hi" }),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"ok": true})))
            .expect(1)
            .mount(&server)
            .await;
        let m = TelegramMessenger::with_base(server.uri(), TOKEN.into()).unwrap();
        m.send(42, "hi").await.unwrap();
    }

    #[tokio::test]
    async fn a_refusal_is_an_error_without_the_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(403).set_body_string("blocked by the user"))
            .mount(&server)
            .await;
        let m = TelegramMessenger::with_base(server.uri(), TOKEN.into()).unwrap();
        let err = format!(
            "{:#}",
            anyhow::Error::from(m.send(42, "hi").await.unwrap_err())
        );
        assert!(err.contains("403"), "{err}");
        assert!(!err.contains("secret-token"), "{err}");
    }

    #[tokio::test]
    async fn a_network_failure_does_not_print_the_token() {
        // Nothing listens on port 9 of localhost: the connect fails.
        let m = TelegramMessenger::with_base("http://127.0.0.1:9".into(), TOKEN.into()).unwrap();
        let err = format!(
            "{:#}",
            anyhow::Error::from(m.send(42, "hi").await.unwrap_err())
        );
        assert!(!err.contains("secret-token"), "{err}");
    }
}
