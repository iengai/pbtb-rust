//! The Telegram bot behind a Lambda Function URL: Telegram pushes each update
//! to it, and the same handlers the polling binary runs carry it out.
//!
//! The bot token and the webhook secret are read from SSM at cold start and held
//! for the life of the execution environment.

#[path = "../shared/telebot_deps.rs"]
mod composition;

use anyhow::{Context, bail};
use lambda_http::{Body, Error, Request, Response, http, run, service_fn};
use pbtb_rust::config::configs::{Configs, load_config};
use pbtb_rust::domain::SystemClock;
use pbtb_rust::interface::telegram::webhook::{BotFactory, Webhook};
use std::sync::Arc;
use teloxide::prelude::*;

/// What Terraform creates a secret parameter with, until the real value is set.
const PLACEHOLDER: &str = "REPLACE_ME";

#[tokio::main]
async fn main() -> Result<(), Error> {
    let telemetry = Arc::new(pbtb_rust::observability::Telemetry::init("telebot-webhook"));

    let webhook = Arc::new(build().await?);
    run(service_fn(move |request: Request| {
        let webhook = webhook.clone();
        let telemetry = telemetry.clone();
        async move {
            let response = serve(&webhook, request).await;
            telemetry.flush();
            Ok::<_, Error>(response)
        }
    }))
    .await
}

async fn build() -> anyhow::Result<Webhook> {
    let configs: Configs = load_config().context("Failed to load config")?;
    let ssm = aws_sdk_ssm::Client::new(
        &aws_config::defaults(aws_config::BehaviorVersion::latest())
            .load()
            .await,
    );
    let (token, secret, telebot) = tokio::try_join!(
        read_secret(
            &ssm,
            &configs.telegram.token_param,
            "APP__TELEGRAM__TOKEN_PARAM"
        ),
        read_secret(
            &ssm,
            &configs.telegram.webhook_secret_param,
            "APP__TELEGRAM__WEBHOOK_SECRET_PARAM"
        ),
        composition::telebot(&configs),
    )?;

    let bot: BotFactory = Arc::new(move || Bot::new(token.as_str()));
    let me = bot().get_me().await.context("telegram getMe failed")?;

    Ok(Webhook::new(
        secret,
        telebot.updates,
        Arc::new(SystemClock),
        bot,
        me,
        telebot.handler_deps,
        configs.telegram.site_url.clone(),
    ))
}

/// Read one secret from SSM, refusing the placeholder: a webhook secret left at
/// a value written in this repository would admit anyone.
async fn read_secret(
    client: &aws_sdk_ssm::Client,
    param: &str,
    env_var: &str,
) -> anyhow::Result<String> {
    let param = param.trim();
    if param.is_empty() {
        bail!("{env_var}: set it to the SSM parameter to read");
    }
    let value = client
        .get_parameter()
        .name(param)
        .with_decryption(true)
        .send()
        .await
        .with_context(|| format!("Failed to read {param}"))?
        .parameter
        .and_then(|p| p.value)
        .unwrap_or_default();
    let value = value.trim();
    if value.is_empty() || value == PLACEHOLDER {
        bail!("{param} has no value set");
    }
    Ok(value.to_string())
}

async fn serve(webhook: &Webhook, request: Request) -> Response<Body> {
    let (parts, body) = request.into_parts();
    let bytes = match body {
        Body::Empty => Default::default(),
        Body::Text(text) => text.into(),
        Body::Binary(bytes) => bytes.into(),
    };
    webhook
        .handle(http::Request::from_parts(parts, bytes))
        .await
        .map(|_| Body::Empty)
}
