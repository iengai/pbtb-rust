#!/bin/bash
set -e

# Runtime contract of the passivbot v9 image; the same as the v7/v8 image
# (deploy/passivbot-image), so the task definition, the telebot and the
# restart lambda launch it unchanged:
#   ECS injects BUCKET / USER_ID / BOT_ID; the config and api-keys come from
#   s3://$BUCKET/$USER_ID/$BOT_ID/. Exit codes 10/20/21/22 mean what they mean
#   there; 23 is a config or api-keys file pbtb_prepare.py could not read; 24
#   a paper bot's saved account that exists but could not be downloaded.
#
# Daily restart: passivbot v9.0.0's loop slows over its first day or so (a
# live bot's cycle went from ~8 s to ~21 s on 0.5 vCPU, and late-sent signed
# requests then fail Bybit's recv_window as InvalidNonce); a fresh process is
# fast again. So once a day, at PBTB_DAILY_RESTART_UTC (HH:MM, UTC, default
# 22:00; empty disables it), passivbot is stopped with SIGTERM and started
# again inside the same task from the files this task already prepared, so a
# config change still takes a real restart. The task never stops, so no
# second task can start beside it and the start lock is not involved. A
# process that has run for less than PBTB_RESTART_MIN_UPTIME_S (default 3600)
# is left alone until the next day.
# Any exit passivbot makes on its own still ends the task with its status.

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

RESTART_AT="${PBTB_DAILY_RESTART_UTC-22:00}"
MIN_UPTIME_S="${PBTB_RESTART_MIN_UPTIME_S:-3600}"
RESTART_FLAG="/tmp/pbtb_daily_restart"

if ! [[ "$MIN_UPTIME_S" =~ ^[0-9]+$ ]]; then
  echo "[entrypoint][WARN] PBTB_RESTART_MIN_UPTIME_S=${MIN_UPTIME_S} is not a number of seconds; using 3600" >&2
  MIN_UPTIME_S=3600
fi
if [ -n "$RESTART_AT" ] && ! [[ "$RESTART_AT" =~ ^([01][0-9]|2[0-3]):[0-5][0-9]$ ]]; then
  echo "[entrypoint][WARN] PBTB_DAILY_RESTART_UTC=${RESTART_AT} is not HH:MM; daily restart disabled" >&2
  RESTART_AT=""
fi

echo "[entrypoint] BUCKET: $BUCKET"
echo "[entrypoint] USER_ID: $USER_ID"
echo "[entrypoint] BOT_ID: $BOT_ID"
echo "[entrypoint] daily restart (UTC): ${RESTART_AT:-off}"

fetch_and_prepare() {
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
}

# Seconds from now until the next RESTART_AT that is at least MIN_UPTIME_S away.
seconds_until_restart() {
  local now target
  now="$(date -u +%s)"
  target="$(date -u -d "$(date -u +%F) ${RESTART_AT}" +%s)"
  while [ $((target - now)) -lt "$MIN_UPTIME_S" ] || [ $((target - now)) -le 0 ]; do
    target=$((target + 86400))
  done
  echo $((target - now))
}

fetch_and_prepare

PAPER=0
if [ -f /app/paper_mode ]; then
  PAPER=1
  # Paper bot: the simulated account lives in PBTB_PAPER_STATE and is kept in
  # S3 beside the config, so a restarted task resumes it. It is uploaded once
  # a minute when it changed, and once more after passivbot exits.
  export PBTB_PAPER_BALANCE="$(cat /app/paper_mode)"
  export PBTB_PAPER_STATE="${APP_DIR}/paper_state.json"
  STATE_KEY="s3://${BUCKET}/${USER_ID}/${BOT_ID}/paper_state.json"
  # Only a missing object starts a new account: any other failure would let
  # the uploader overwrite the saved one with a fresh account.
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
fi

upload_state() {
  [ "$PAPER" = 1 ] && [ -f "$PBTB_PAPER_STATE" ] || return 0
  aws s3 cp --only-show-errors "$PBTB_PAPER_STATE" "$STATE_KEY" \
    || echo "[entrypoint][WARN] paper: state upload failed" >&2
}

BOT_PID=""
TIMER_PID=""
UPLOADER_PID=""
STOPPING=0
trap 'STOPPING=1; [ -n "$BOT_PID" ] && kill -TERM "$BOT_PID" 2>/dev/null' TERM INT

set +e
while true; do
  rm -f "$RESTART_FLAG"
  if [ "$PAPER" = 1 ]; then
    echo "[entrypoint] starting passivbot paper..."
    python /app/pbtb_paper.py live "$CONFIG_DEST" -u "$BOT_ID" &
  else
    echo "[entrypoint] starting passivbot live..."
    passivbot live "$CONFIG_DEST" -u "$BOT_ID" &
  fi
  BOT_PID=$!
  # An ECS stop that landed between two runs found no process to signal.
  [ "$STOPPING" = 1 ] && kill -TERM "$BOT_PID" 2>/dev/null

  if [ "$PAPER" = 1 ]; then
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
    UPLOADER_PID=$!
  fi

  if [ -n "$RESTART_AT" ]; then
    wait_s="$(seconds_until_restart)"
    echo "[entrypoint] next daily restart in ${wait_s}s"
    (
      sleep "$wait_s"
      kill -0 "$BOT_PID" 2>/dev/null || exit 0
      touch "$RESTART_FLAG"
      echo "[entrypoint] daily restart: stopping passivbot (pid ${BOT_PID})"
      kill -TERM "$BOT_PID" 2>/dev/null
      sleep 120
      kill -KILL "$BOT_PID" 2>/dev/null
    ) &
    TIMER_PID=$!
  fi

  # `wait` returns early when the trap fires; wait again for the real exit.
  wait "$BOT_PID"
  STATUS=$?
  while kill -0 "$BOT_PID" 2>/dev/null; do
    wait "$BOT_PID"
    STATUS=$?
  done
  # The process may have been reaped between the trap and the check above;
  # bash still holds its status.
  wait "$BOT_PID" 2>/dev/null
  LAST=$?
  [ "$LAST" != 127 ] && STATUS=$LAST
  [ -n "$TIMER_PID" ] && kill "$TIMER_PID" 2>/dev/null
  [ -n "$UPLOADER_PID" ] && kill "$UPLOADER_PID" 2>/dev/null
  upload_state

  if [ "$STOPPING" = 0 ] && [ -f "$RESTART_FLAG" ]; then
    echo "[entrypoint] daily restart: passivbot exited with ${STATUS}; starting it again"
    continue
  fi
  exit "$STATUS"
done
