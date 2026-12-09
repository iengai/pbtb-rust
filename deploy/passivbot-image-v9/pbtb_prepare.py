"""Adapt the bot's S3 files to passivbot v9 before launch.

Usage: pbtb_prepare.py <config.json> <api-keys.json> <bot_id>

1. Config: v9 validates strictly and refuses unknown keys, so the bot
   manager's own top-level blocks (`pbtb`, `lab`) are removed from the local
   copy. The stored config in S3 keeps them; the telebot reads them from there.

2. Paper bots: a Bybit bot whose API key is the word `paper` has no exchange
   account. Its api-keys entry is replaced by passivbot's `fake` exchange and
   PAPER_MARKER is written with the starting balance (the secret, when it is a
   positive number, else 1000); the entrypoint then runs pbtb_paper.py, which
   trades on live Bybit market data with a simulated account.

3. API keys: a Bybit Demo Trading key is valid only on the demo hosts
   (api-demo.bybit.com, stream-demo.bybit.com), a live key only on the live
   ones. The key is probed against both; when the demo host accepts it and the
   live host does not, the ccxt client settings passivbot passes through from
   api-keys.json are pointed at the demo hosts. Demo mode therefore follows
   from the key itself: a live key can never be switched to demo, and a demo
   key cannot reach real funds. When neither probe succeeds the file is left
   untouched and passivbot reports the failure as it would without this step.

Secrets are never printed.
"""

import hashlib
import hmac
import json
import sys
import time
import urllib.error
import urllib.request

LIVE_REST = "https://api.bybit.com"
DEMO_REST = "https://api-demo.bybit.com"
PROBE_PATH = "/v5/account/wallet-balance"
PROBE_QUERY = "accountType=UNIFIED"
RECV_WINDOW = "10000"

# ccxt deep-merges a client's constructor config over its defaults, and
# passivbot hands every api-keys.json field except exchange/options/quote to
# that constructor. These are ccxt's own `demotrading` URLs for bybit (REST
# and private websocket); public websocket data stays on the live stream, as
# Bybit's demo service requires.
DEMO_URLS = {
    "api": {
        "spot": DEMO_REST,
        "futures": DEMO_REST,
        "v2": DEMO_REST,
        "public": DEMO_REST,
        "private": DEMO_REST,
        "ws": {
            "private": {
                "spot": {
                    "unified": "wss://stream-demo.bybit.com/v5/private",
                    "nonUnified": "wss://stream-demo.bybit.com/spot/private/v3",
                },
                "contract": "wss://stream-demo.bybit.com/v5/private",
                "usdc": "wss://stream-demo.bybit.com/trade/option/usdc/private/v1",
                "trade": "wss://stream-demo.bybit.com/v5/trade",
            },
        },
    },
}

STRIPPED_CONFIG_KEYS = ("pbtb", "lab")

PAPER_KEY = "paper"
PAPER_MARKER = "/app/paper_mode"
DEFAULT_PAPER_BALANCE = 1000.0


def log(msg: str) -> None:
    print(f"[pbtb_prepare] {msg}", flush=True)


def strip_config(path: str) -> None:
    with open(path, encoding="utf-8") as f:
        config = json.load(f)
    removed = [k for k in STRIPPED_CONFIG_KEYS if config.pop(k, None) is not None]
    with open(path, "w", encoding="utf-8") as f:
        json.dump(config, f)
    log(f"config_version={config.get('config_version')} removed={removed or 'none'}")


def probe(base: str, key: str, secret: str) -> str:
    """`ok`, `rejected` (the host answered and refused the key) or `error`."""
    ts = str(int(time.time() * 1000))
    payload = ts + key + RECV_WINDOW + PROBE_QUERY
    sign = hmac.new(secret.encode(), payload.encode(), hashlib.sha256).hexdigest()
    req = urllib.request.Request(
        f"{base}{PROBE_PATH}?{PROBE_QUERY}",
        headers={
            "X-BAPI-API-KEY": key,
            "X-BAPI-TIMESTAMP": ts,
            "X-BAPI-RECV-WINDOW": RECV_WINDOW,
            "X-BAPI-SIGN": sign,
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=15) as resp:
            body = json.load(resp)
    except urllib.error.HTTPError as e:
        # Bybit answers an unknown key with 401 on some paths.
        return "rejected" if e.code in (401, 403) else "error"
    except Exception:
        return "error"
    code = body.get("retCode")
    if code == 0:
        return "ok"
    log(f"{base} retCode={code} retMsg={body.get('retMsg')!r}")
    return "rejected"


def prepare_keys(path: str, bot_id: str) -> None:
    with open(path, encoding="utf-8") as f:
        keys = json.load(f)
    entry = keys.get(bot_id)
    if not isinstance(entry, dict):
        log(f"no api-keys entry for {bot_id}; leaving the file as is")
        return
    if str(entry.get("exchange", "bybit")).lower() != "bybit":
        return
    key = entry.get("key") or entry.get("apiKey")
    secret = entry.get("secret")
    if not key or not secret:
        return
    if str(key).strip().lower() == PAPER_KEY:
        prepare_paper(path, keys, bot_id, str(secret))
        return

    live = probe(LIVE_REST, key, secret)
    if live == "ok":
        log("bybit key accepted by the live host: LIVE trading")
        return
    demo = probe(DEMO_REST, key, secret)
    if demo != "ok":
        log(f"bybit key probe: live={live} demo={demo}; launching unchanged")
        return

    entry["urls"] = DEMO_URLS
    options = entry.get("options") if isinstance(entry.get("options"), dict) else {}
    options["enableDemoTrading"] = True
    entry["options"] = options
    with open(path, "w", encoding="utf-8") as f:
        json.dump(keys, f)
    log("=" * 60)
    log("bybit DEMO TRADING key: orders go to api-demo.bybit.com (no real funds)")
    log("=" * 60)


def prepare_paper(path: str, keys: dict, bot_id: str, secret: str) -> None:
    try:
        balance = float(secret.strip())
    except ValueError:
        balance = DEFAULT_PAPER_BALANCE
    if not balance > 0:
        balance = DEFAULT_PAPER_BALANCE
    keys[bot_id] = {"exchange": "fake", "quote": "USDT"}
    with open(path, "w", encoding="utf-8") as f:
        json.dump(keys, f)
    with open(PAPER_MARKER, "w", encoding="utf-8") as f:
        f.write(f"{balance}\n")
    log("=" * 60)
    log(f"PAPER bot: live Bybit market data, simulated account, start balance {balance:g} USDT")
    log("=" * 60)


def main() -> int:
    if len(sys.argv) != 4:
        print(__doc__, file=sys.stderr)
        return 2
    config_path, keys_path, bot_id = sys.argv[1:]
    strip_config(config_path)
    prepare_keys(keys_path, bot_id)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
