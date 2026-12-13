//! How a bot, a template and a config are rendered to a caller.
//!
//! Shared by the REST and the MCP adapters, so a client that reads a bot over
//! one surface and over the other meets one shape — and so the rule these
//! functions carry cannot hold on one surface while lapsing on the other: a
//! config is *described*, never dumped. The strategy's own parameters are what
//! make it worth running, and a caller who can read them can run it anywhere.

use serde_json::{Value, json};

use crate::domain::bot::Bot;
use crate::domain::botconfig::BotConfig;
use crate::domain::configtemplate::Audience;
use crate::usecase::{TemplateListing, TemplatePreview};

/// A bot as every listing shows it. No `api_key` or `secret_key`: they are
/// never part of a response.
pub(crate) fn bot(bot: &Bot, phase: Option<String>) -> Value {
    json!({
        "bot_id": bot.id,
        "name": bot.name,
        "exchange": bot.exchange.as_str(),
        "enabled": bot.enabled,
        "runtime": bot.runtime.as_str(),
        "phase": phase,
        "created_at": bot.created_at,
        "updated_at": bot.updated_at,
    })
}

/// A bot as the operator's showcase switchboard lists it: the link the page
/// would carry and whether the bot is on the page.
pub(crate) fn showcase_candidate(bot: &Bot) -> Value {
    json!({
        "bot_id": bot.id,
        "name": bot.name,
        "exchange": bot.exchange.as_str(),
        "public_url": bot.public_url,
        "public": bot.on_showcase(),
    })
}

/// The operational view of a bot's config — what telebot's State screen
/// prints. Risk, leverage and coins are the fields the user set or can set;
/// the strategy's own parameters are not among them.
pub(crate) fn config(config: &BotConfig) -> Value {
    json!({
        "template_name": config.strategy_name().unwrap_or(&config.template_name),
        "title": config.title(),
        "title_zh": config.title_zh(),
        "style": config.style(),
        "generation": config.generation(),
        "template_version": config.template_version,
        "description": config.description(),
        "tuned_on": config.data_exchange(),
        "config_version": config.config_data.get("config_version"),
        "engine": config.engine_line().ok().map(|e| e.to_string()),
        "strategies": config
            .strategies()
            .iter()
            .map(|s| json!({ "name": s.name, "side": s.side }))
            .collect::<Vec<_>>(),
        "sides": {
            "long": config.side_enabled("long"),
            "short": config.side_enabled("short"),
        },
        "risk": config
            .risk_level()
            .ok()
            .map(|r| json!({ "long": r.long, "short": r.short })),
        "leverage": config.leverage().ok().map(|l| l.long),
        "coins": config
            .coins()
            .ok()
            .map(|c| json!({ "long": c.long, "short": c.short })),
        "updated_at": config.updated_at,
    })
}

/// A template as the chooser lists it: its id, its titles, its engine line,
/// the level it asks for and whom it is offered to.
pub(crate) fn listing(listing: &TemplateListing) -> Value {
    json!({
        "name": listing.name,
        "title": listing.title,
        "title_zh": listing.title_zh,
        "engine": listing.engine.map(|e| e.to_string()),
        "exchange": listing.exchange.as_str(),
        "min_vip_level": listing.min_vip_level,
        "audience": Audience::of(listing.operator_only).as_str(),
    })
}

/// A template described through the same accessors a bot's config is, since a
/// template is a config before any bot has claimed it. Risk and leverage are
/// left out: they are per-bot settings, not properties of the template.
pub(crate) fn template(preview: &TemplatePreview) -> Value {
    let mut body = json!({
        "name": preview.template.name,
        "version": preview.template.version,
        "description": preview.template.description,
        "min_vip_level": preview.template.min_vip_level(),
    });
    if let Value::Object(fields) = config(&preview.config) {
        for (key, value) in fields {
            if key != "updated_at" && key != "risk" && key != "leverage" {
                body[key] = value;
            }
        }
    }
    body
}
