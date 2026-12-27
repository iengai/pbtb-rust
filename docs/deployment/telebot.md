# Telebot: no deployment

The Telegram control bot is not deployed. Bots are operated from the web console
and the MCP tools; Telegram has no webhook set and nothing polls it, so a command
or a button press there goes unanswered.

## What stays

- **The code**: `src/main.rs` (polls), `src/bin/telebot_webhook` (is pushed to),
  `src/bin/shared/telebot_deps.rs` and `src/interface/telegram/`. The gate builds
  and tests it like the rest; no workflow ships it.
- **Stop notifications**: the task-state lambda sends them itself with the bot
  token, `/scalable-cluster/dev/telebot/teloxide-token`
  (`terraform/envs/dev/telebot.tf`), to the account's `identity#telegram#<id>` row.
  Neither the parameter nor the row may go. A bind ticket is
  redeemed in the bot, so the account page shows the bound id and offers neither
  bind nor unbind. After an unbind through the API or `unbind_telegram`,
  `pbtb_ops.py user-create <user_id> --telegram <tg_id>` writes the row back.
- **The NAT host's bootstrap** (`telebot-userdata.sh.tftpl`) still installs
  `run-telebot.sh` and `telebot.service`: changing `user_data` replaces the sole
  egress for trading traffic. Nothing writes `/etc/telebot/telebot.env`, without which
  the unit exits before it reaches Telegram. On a rebuilt host it is enabled and
  retries every 30 s; `systemctl disable --now telebot` quiets it.

`/public` is the one thing only the bot did; `pbtb_ops.py set-public-url` writes the
same field.

## Bringing it back

Revert the change that removed the deployment: it holds the `telebot-webhook`
function, its URL and role, the `lambda-deploy` target and the `telegram-webhook`
command that points Telegram at it. The function launches bots, so its engine table
makes it a consumer again (`scripts/ops/engine_consumers.py`), and `max_connections`
stays 1: the handlers rely on a chat's order. Telegram keeps unanswered updates for
24 hours and delivers them once a webhook is set; pass `drop_pending_updates` so an
old Run or Stop is not carried out then. The bot's replies send people to bind and
unbind controls on the web account page, so that page needs them again too.
