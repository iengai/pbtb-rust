#!/bin/bash
set -e

# Runtime contract of the passivbot v9 image; the same as the v7/v8 image
# (deploy/passivbot-image), so the task definition, the telebot and the
# restart lambda launch it unchanged:
#   ECS injects BUCKET / USER_ID / BOT_ID; the config and api-keys come from
#   s3://$BUCKET/$USER_ID/$BOT_ID/. Exit codes 10/20/21/22 mean what they mean
#   there; 23 is a config or api-keys file pbtb_prepare.py could not read.

if [ -z "$BUCKET" ] || [ -z "$USER_ID" ] || [ -z "$BOT_ID" ]; then
  echo "[entrypoint][ERROR] Missing required environment variables." >&2
  echo "Required: BUCKET, USER_ID, BOT_ID" >&2
  exit 10
fi

CONFIG_DIR="/app/configs"
APP_DIR="/app"
mkdir -p "$CONFIG_DIR"

CONFIG_KEY="${USER_ID}/${BOT_ID}/${BOT_ID}.json"
API_KEY_KEY="${USER_ID}/${BOT_ID}/api-keys.json"
CONFIG_DEST="${CONFIG_DIR}/${BOT_ID}.json"
API_KEY_DEST="${APP_DIR}/api-keys.json"

echo "[entrypoint] BUCKET: $BUCKET"
echo "[entrypoint] USER_ID: $USER_ID"
echo "[entrypoint] BOT_ID: $BOT_ID"

if ! aws s3 cp --only-show-errors "s3://${BUCKET}/${CONFIG_KEY}" "$CONFIG_DEST"; then
  echo "[entrypoint][ERROR] failed to download s3://${BUCKET}/${CONFIG_KEY}" >&2
  exit 20
fi
if ! aws s3 cp --only-show-errors "s3://${BUCKET}/${API_KEY_KEY}" "$API_KEY_DEST"; then
  echo "[entrypoint][ERROR] failed to download s3://${BUCKET}/${API_KEY_KEY}" >&2
  exit 21
fi
if [ ! -s "$CONFIG_DEST" ] || [ ! -s "$API_KEY_DEST" ]; then
  echo "[entrypoint][ERROR] downloaded file is empty." >&2
  exit 22
fi

# v9 rejects unknown top-level keys, so the bot manager's own blocks are
# removed here; a Bybit Demo Trading key is pointed at the demo hosts.
if ! python /app/pbtb_prepare.py "$CONFIG_DEST" "$API_KEY_DEST" "$BOT_ID"; then
  echo "[entrypoint][ERROR] pbtb_prepare.py failed" >&2
  exit 23
fi

echo "[entrypoint] starting passivbot live..."
exec passivbot live "$CONFIG_DEST" -u "$BOT_ID"
