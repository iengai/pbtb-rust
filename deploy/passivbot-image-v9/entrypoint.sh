#!/bin/bash
set -e

# Runtime contract of the passivbot v9 image; the same as the v7/v8 image
# (deploy/passivbot-image), so the task definition, the telebot and the
# restart lambda launch it unchanged:
#   ECS injects BUCKET / USER_ID / BOT_ID; the config and api-keys come from
#   s3://$BUCKET/$USER_ID/$BOT_ID/. Exit codes 10/20/21/22 mean what they mean
#   there; 23 is a config or api-keys file pbtb_prepare.py could not read; 24
#   a paper bot's saved account that exists but could not be downloaded.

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
# removed here; a paper bot (API key `paper`) is switched to the simulated
# account, and a Bybit Demo Trading key is pointed at the demo hosts.
if ! python /app/pbtb_prepare.py "$CONFIG_DEST" "$API_KEY_DEST" "$BOT_ID"; then
  echo "[entrypoint][ERROR] pbtb_prepare.py failed" >&2
  exit 23
fi

if [ ! -f /app/paper_mode ]; then
  echo "[entrypoint] starting passivbot live..."
  exec passivbot live "$CONFIG_DEST" -u "$BOT_ID"
fi

# Paper bot: the simulated account lives in PBTB_PAPER_STATE and is kept in
# S3 beside the config, so a restarted task resumes it. It is uploaded once a
# minute when it changed, and once more after passivbot exits.
export PBTB_PAPER_BALANCE="$(cat /app/paper_mode)"
export PBTB_PAPER_STATE="${APP_DIR}/paper_state.json"
STATE_KEY="s3://${BUCKET}/${USER_ID}/${BOT_ID}/paper_state.json"
# Only a missing object starts a new account: any other failure would let the
# uploader overwrite the saved one with a fresh account.
if HEAD_ERR="$(aws s3api head-object --bucket "$BUCKET" --key "${USER_ID}/${BOT_ID}/paper_state.json" 2>&1 >/dev/null)"; then
  if ! aws s3 cp --only-show-errors "$STATE_KEY" "$PBTB_PAPER_STATE"; then
    echo "[entrypoint][ERROR] paper: failed to download ${STATE_KEY}" >&2
    exit 24
  fi
  echo "[entrypoint] paper: resuming the account in ${STATE_KEY}"
elif echo "$HEAD_ERR" | grep -q "Not Found\|404"; then
  echo "[entrypoint] paper: no saved account; starting a new one"
else
  echo "[entrypoint][ERROR] paper: cannot read ${STATE_KEY}: ${HEAD_ERR}" >&2
  exit 24
fi

upload_state() {
  [ -f "$PBTB_PAPER_STATE" ] || return 0
  aws s3 cp --only-show-errors "$PBTB_PAPER_STATE" "$STATE_KEY" \
    || echo "[entrypoint][WARN] paper: state upload failed" >&2
}

python /app/pbtb_paper.py live "$CONFIG_DEST" -u "$BOT_ID" &
BOT_PID=$!
trap 'kill -TERM "$BOT_PID" 2>/dev/null' TERM INT

(
  last=""
  while kill -0 "$BOT_PID" 2>/dev/null; do
    sleep 60
    stamp="$(stat -c %Y "$PBTB_PAPER_STATE" 2>/dev/null || true)"
    if [ -n "$stamp" ] && [ "$stamp" != "$last" ]; then
      upload_state
      last="$stamp"
    fi
  done
) &

# `wait` returns early when the trap fires; wait again for the real exit.
set +e
wait "$BOT_PID"
STATUS=$?
if kill -0 "$BOT_PID" 2>/dev/null; then
  wait "$BOT_PID"
  STATUS=$?
fi
upload_state
exit "$STATUS"
