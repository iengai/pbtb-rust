use super::{
    Deps,
    redaction::redact,
    states::{BotContext, DialogueState},
    storage::ChatStorage,
    types,
};
use crate::domain::engine::Runtime;
use crate::usecase::SetRuntimeOutcome;
use teloxide::dispatching::dialogue::Dialogue;
use teloxide::prelude::*;

use crate::usecase::TelegramSender;
use teloxide::types::CallbackQuery;

type MyDialogue = Dialogue<DialogueState, ChatStorage<DialogueState>>;
type MyBotContext = Dialogue<BotContext, ChatStorage<BotContext>>;

pub fn routes() -> teloxide::dispatching::UpdateHandler<DependencyMap> {
    dptree::entry().branch(
        Update::filter_callback_query()
            .enter_dialogue::<CallbackQuery, ChatStorage<DialogueState>, DialogueState>()
            .enter_dialogue::<CallbackQuery, ChatStorage<BotContext>, BotContext>()
            .endpoint(
                |bot: Bot,
                 q: CallbackQuery,
                 deps: Deps,
                 sender: TelegramSender,
                 dialogue: MyDialogue,
                 bot_context: MyBotContext| async move {
                    super::with_deadline(
                        "handle_callback",
                        handle_callback(bot, q, deps, &sender, dialogue, bot_context),
                    )
                    .await
                    .map_err(|_e| DependencyMap::new())
                },
            ),
    )
}
async fn handle_callback(
    bot: Bot,
    q: CallbackQuery,
    deps: Deps,
    sender: &TelegramSender,
    dialogue: MyDialogue,
    bot_context: MyBotContext,
) -> anyhow::Result<()> {
    let data = q.data.as_deref().unwrap_or("");

    // Check if this is a bot selection callback
    if data.starts_with("select_bot:") {
        handle_bot_selection(bot, q, deps, sender, bot_context).await?;
        return Ok(());
    }

    // Check if this is a strategy-side toggle callback
    if data.starts_with("toggle_side:") {
        handle_toggle_side(bot, q, deps, sender, bot_context).await?;
        return Ok(());
    }

    // Picking the image the selected bot launches on.
    if data.starts_with("set_runtime:") {
        handle_set_runtime(bot, q, deps, sender, bot_context).await?;
        return Ok(());
    }

    // Tapping a template name shows a confirmation modal (preview), not an apply.
    if data.starts_with("select_template:") {
        handle_template_selection(bot, q, dialogue, bot_context, deps, sender).await?;
        return Ok(());
    }

    // Confirming the modal is what actually applies the template.
    if data.starts_with("confirm_template:") {
        handle_confirm_template(bot, q, bot_context, deps, sender).await?;
        return Ok(());
    }

    // Check if this is a cancel template selection callback
    if data == "cancel_template_selection" {
        handle_cancel_template_selection(bot, q).await?;
        return Ok(());
    }

    bot.answer_callback_query(q.id.clone()).await.ok();

    let callback = types::CallbackData::decode(data);

    match callback {
        types::CallbackData::Action(action) => {
            handle_action(bot, q, action).await?;
        }
        types::CallbackData::Unknown => {
            // 未知的 callback
            if let Some(message) = q.message {
                bot.send_message(message.chat().id, "⚠️ Unknown action")
                    .await?;
            }
        }
    }

    Ok(())
}

async fn handle_action(
    bot: Bot,
    q: CallbackQuery,
    action: types::CallbackAction,
) -> anyhow::Result<()> {
    let message = match q.message {
        Some(msg) => msg,
        None => return Ok(()),
    };

    match action {
        types::CallbackAction::Hello => {
            bot.send_message(message.chat().id, "👋 Hello! How can I help you?")
                .await?;
        }
    }

    Ok(())
}

/// Handle bot selection callback
/// Records the selected bot_id in BotContext for later use
async fn handle_bot_selection(
    bot: Bot,
    q: CallbackQuery,
    deps: Deps,
    sender: &TelegramSender,
    bot_context: MyBotContext,
) -> anyhow::Result<()> {
    if let Some(data) = &q.data
        && data.starts_with("select_bot:")
    {
        let bot_id = data.strip_prefix("select_bot:").unwrap_or("").to_string();
        let user_id = sender.user_id.clone();

        // Answer callback to remove loading state
        bot.answer_callback_query(q.id.clone())
            .text("✅ Bot selected!")
            .await?;

        // Update bot context with selected bot_id
        bot_context
            .update(BotContext {
                selected_bot_id: Some(bot_id.clone()),
            })
            .await?;

        let selected = deps
            .list_bots_usecase
            .execute(&user_id)
            .await
            .ok()
            .and_then(|bots| bots.into_iter().find(|b| b.id == bot_id));

        let details = if let Some(b) = selected {
            let runtime = deps
                .get_bot_runtime_usecase
                .execute(&user_id, &b.id)
                .await
                .ok()
                .flatten();
            let status = super::views::format_runtime_phase(runtime.as_ref().map(|r| &r.phase));
            format!(
                "🤖 Exchange: {}\n• Name: {}\n• ID: {}\n• Status: {}",
                b.exchange.as_str().to_uppercase(),
                b.name,
                b.id,
                status
            )
        } else {
            format!("🤖 Bot ID: {bot_id}")
        };

        // Confirm to user, re-attaching the menu keyboard so the command
        // buttons are available right after picking a bot from the inline list.
        if let Some(chat) = q.message.as_ref().map(|m| m.chat()) {
            bot.send_message(
                chat.id,
                format!(
                    "✅ Bot selected!\n\n{details}\n\nYou can now use 'Run bot', 'Stop bot' and other operations."
                ),
            )
            .reply_markup(super::keyboards::main_menu_keyboard())
            .await?;
        }
    }

    Ok(())
}

/// Tapping a template name builds a non-saving preview of the resulting config
/// and shows a confirmation modal (strategy, notes, wallet exposure, preset
/// coins). The template is applied only once the user confirms.
async fn handle_template_selection(
    bot: Bot,
    q: CallbackQuery,
    _dialogue: MyDialogue,
    bot_context: MyBotContext,
    deps: Deps,
    sender: &TelegramSender,
) -> anyhow::Result<()> {
    let template_name = match q
        .data
        .as_deref()
        .and_then(|d| d.strip_prefix("select_template:"))
    {
        Some(name) => name.to_string(),
        None => return Ok(()),
    };
    let user_id = sender.user_id.clone();

    let bot_id = match bot_context.get().await?.unwrap_or_default().selected_bot_id {
        Some(id) => id,
        None => {
            bot.answer_callback_query(q.id.clone())
                .text("❌ No bot selected")
                .show_alert(true)
                .await?;
            return Ok(());
        }
    };

    bot.answer_callback_query(q.id.clone()).await?;

    match deps
        .apply_template_usecase
        .preview(
            &user_id,
            sender.vip_level,
            sender.role,
            &bot_id,
            &template_name,
        )
        .await
    {
        Ok(preview) => {
            if let Some(chat) = q.message.as_ref().map(|m| m.chat()) {
                bot.send_message(
                    chat.id,
                    super::views::format_template_confirm(&template_name, &preview),
                )
                .reply_markup(super::keyboards::template_confirm_keyboard(&template_name))
                .await?;
            }
        }
        Err(e) => {
            if let Some(chat) = q.message.as_ref().map(|m| m.chat()) {
                bot.send_message(chat.id, redact("loading the config", &e))
                    .await?;
            }
        }
    }

    Ok(())
}

/// Confirm-modal handler (`confirm_template:<name>`): actually applies the
/// previewed template to {user_id}/{bot_id}/{bot_id}.json.
async fn handle_confirm_template(
    bot: Bot,
    q: CallbackQuery,
    bot_context: MyBotContext,
    deps: Deps,
    sender: &TelegramSender,
) -> anyhow::Result<()> {
    let template_name = match q
        .data
        .as_deref()
        .and_then(|d| d.strip_prefix("confirm_template:"))
    {
        Some(name) => name.to_string(),
        None => return Ok(()),
    };
    let user_id = sender.user_id.clone();

    let bot_id = match bot_context.get().await?.unwrap_or_default().selected_bot_id {
        Some(id) => id,
        None => {
            bot.answer_callback_query(q.id.clone())
                .text("❌ No bot selected")
                .show_alert(true)
                .await?;
            return Ok(());
        }
    };

    bot.answer_callback_query(q.id.clone())
        .text("⏳ Applying config...")
        .await?;

    match deps
        .apply_template_usecase
        .execute(
            &user_id,
            sender.vip_level,
            sender.role,
            &bot_id,
            &template_name,
        )
        .await
    {
        Ok(_) => {
            if let Some(chat) = q.message.as_ref().map(|m| m.chat()) {
                bot.send_message(
                    chat.id,
                    format!(
                        "✅ Configuration applied!\n\n\
                        📄 Template: {template_name}\n\
                        🤖 Bot ID: {bot_id}\n\n\
                        Use 'State' to review, then 'Run bot' to start."
                    ),
                )
                .reply_markup(super::keyboards::main_menu_keyboard())
                .await?;
            }
        }
        Err(e) => {
            if let Some(chat) = q.message.as_ref().map(|m| m.chat()) {
                bot.send_message(chat.id, redact("applying the config", &e))
                    .await?;
            }
        }
    }

    Ok(())
}

/// Handle a strategy-side toggle callback (`toggle_side:long`/`toggle_side:short`).
/// Flips the selected bot's side via the use case and re-renders the keyboard.
async fn handle_toggle_side(
    bot: Bot,
    q: CallbackQuery,
    deps: Deps,
    sender: &TelegramSender,
    bot_context: MyBotContext,
) -> anyhow::Result<()> {
    let side = q
        .data
        .as_deref()
        .and_then(|d| d.strip_prefix("toggle_side:"))
        .unwrap_or("")
        .to_string();
    let user_id = sender.user_id.clone();

    let bot_id = match bot_context.get().await?.unwrap_or_default().selected_bot_id {
        Some(id) => id,
        None => {
            bot.answer_callback_query(q.id.clone())
                .text("❌ No bot selected")
                .show_alert(true)
                .await?;
            return Ok(());
        }
    };

    // Read the current state and flip it.
    let current = deps
        .get_bot_config_usecase
        .execute(&user_id, &bot_id)
        .await
        .ok()
        .map(|c| c.side_enabled(&side))
        .unwrap_or(true);

    match deps
        .set_strategy_side_usecase
        .execute(&user_id, &bot_id, &side, !current)
        .await
    {
        Ok(now_enabled) => {
            bot.answer_callback_query(q.id.clone())
                .text(format!(
                    "{} {} — applies on the next 'Run bot' or 'Restart bot'",
                    side,
                    if now_enabled { "enabled" } else { "disabled" }
                ))
                .await?;

            // Re-render both toggles from the freshly saved config.
            if let Ok(cfg) = deps.get_bot_config_usecase.execute(&user_id, &bot_id).await
                && let Some(Message { id, chat, .. }) = q.regular_message()
            {
                bot.edit_message_reply_markup(chat.id, *id)
                    .reply_markup(super::keyboards::strategy_sides_keyboard(
                        cfg.side_enabled("long"),
                        cfg.side_enabled("short"),
                    ))
                    .await
                    .ok();
            }
        }
        Err(e) => {
            bot.answer_callback_query(q.id.clone())
                .text(redact("changing the strategy side", &e))
                .show_alert(true)
                .await?;
        }
    }

    Ok(())
}

/// Handle a runtime pick callback (`set_runtime:py` / `set_runtime:rs`).
/// Sets the selected bot's runtime through the same use case `/runtime` uses,
/// then re-renders the keyboard so the marked option is what was stored — a
/// refused switch (no image for the bot's line on that runtime) leaves the
/// marks where they were, matching the alert the user just read.
async fn handle_set_runtime(
    bot: Bot,
    q: CallbackQuery,
    deps: Deps,
    sender: &TelegramSender,
    bot_context: MyBotContext,
) -> anyhow::Result<()> {
    let Some(runtime) = q
        .data
        .as_deref()
        .and_then(|d| d.strip_prefix("set_runtime:"))
        .and_then(|s| s.parse::<Runtime>().ok())
    else {
        bot.answer_callback_query(q.id.clone())
            .text("❌ Unknown runtime")
            .show_alert(true)
            .await?;
        return Ok(());
    };
    let user_id = sender.user_id.clone();

    let bot_id = match bot_context.get().await?.unwrap_or_default().selected_bot_id {
        Some(id) => id,
        None => {
            bot.answer_callback_query(q.id.clone())
                .text("❌ No bot selected")
                .show_alert(true)
                .await?;
            return Ok(());
        }
    };

    let stored = match deps
        .set_bot_runtime_usecase
        .execute(&user_id, &bot_id, runtime)
        .await
    {
        Ok(SetRuntimeOutcome::Updated { previous, runtime }) => {
            bot.answer_callback_query(q.id.clone())
                .text(format!(
                    "{previous} → {runtime} — applies on the next 'Run bot' or 'Restart bot'"
                ))
                .await?;
            Some(runtime)
        }
        Ok(SetRuntimeOutcome::Unchanged { runtime }) => {
            bot.answer_callback_query(q.id.clone())
                .text(format!("Already on {runtime}"))
                .await?;
            Some(runtime)
        }
        Ok(SetRuntimeOutcome::BotNotFound) => {
            bot.answer_callback_query(q.id.clone())
                .text(format!("❌ Bot {bot_id} not found"))
                .show_alert(true)
                .await?;
            None
        }
        Err(e) => {
            bot.answer_callback_query(q.id.clone())
                .text(redact("changing the runtime", &e))
                .show_alert(true)
                .await?;
            // The tap was refused, so re-read rather than assume: the marks must
            // keep showing the runtime the bot is actually on.
            super::find_own_bot(&deps, &user_id, &bot_id)
                .await
                .ok()
                .flatten()
                .map(|b| b.runtime)
        }
    };

    if let (Some(stored), Some(Message { id, chat, .. })) = (stored, q.regular_message()) {
        bot.edit_message_reply_markup(chat.id, *id)
            .reply_markup(super::keyboards::runtime_keyboard(stored))
            .await
            .ok();
    }

    Ok(())
}

/// Handle cancel template selection callback
async fn handle_cancel_template_selection(bot: Bot, q: CallbackQuery) -> anyhow::Result<()> {
    // Answer callback
    bot.answer_callback_query(q.id.clone())
        .text("❌ Cancelled")
        .await?;

    // Update message
    if let Some(Message { id, chat, .. }) = q.regular_message() {
        bot.edit_message_text(chat.id, *id, "❌ Template selection cancelled.")
            .await?;
    }

    Ok(())
}
