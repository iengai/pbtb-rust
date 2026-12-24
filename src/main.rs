//! The Telegram bot, long-polling for updates. The deployed alternative is
//! `src/bin/telebot_webhook`, which Telegram pushes to; only one of the two can
//! serve a bot token at a time (docs/deployment/telebot.md).

#[path = "bin/shared/telebot_deps.rs"]
mod composition;

use anyhow::Context;
use pbtb_rust::config::configs::{Configs, load_config};
use pbtb_rust::interface::telegram::router;
use teloxide::prelude::*;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    println!("Starting Telegram bot...");

    let _telemetry = pbtb_rust::observability::Telemetry::init("telebot");

    // Read token from TELOXIDE_TOKEN environment variable
    let bot = Bot::from_env();
    let configs: Configs = load_config().context("Failed to setup application during startup")?;
    let telebot = composition::telebot(&configs).await?;

    router::run(bot, telebot.handler_deps, configs.telegram.site_url.clone()).await
}
