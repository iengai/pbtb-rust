"""Paper trading for passivbot v9 on live Bybit market data, with no API key.

passivbot ships a `fake` exchange (exchanges.fake) whose client keeps the
account (balance, positions, resting orders, fills, fees) in memory and fills
a resting limit order when a candle trades through its price. It replays a
scripted scenario. This module keeps that account model and replaces the
scenario with the market: markets, tickers and candles come from Bybit's
public (unauthenticated) API on mainnet, and the clock is the wall clock.

Run as `python pbtb_paper.py live <config> -u <user>`: it installs the paper
client into passivbot's FakeBot, then hands the arguments to passivbot's own
CLI. The api-keys entry for the user must say `"exchange": "fake"`.

Fill model (the same rule as the backtester's):
- a resting buy fills at its price on the first whole 1m candle opened after
  the order was placed whose low is below price * (1 - buffer); a sell when
  the high is above price * (1 + buffer). `buffer` is the config's
  backtest.limit_order_fill_buffer_fraction (0 when unset). The candle the
  order was placed in never fills it: what traded before the order existed
  cannot be told apart from what traded after.
- a limit order that already crosses the last price, and a market order, fill
  at the last price as taker.
- no funding, no liquidation, no partial fills.

The account is written to PBTB_PAPER_STATE after every change, so a restarted
task resumes the same paper account; the entrypoint syncs that file with S3.
"""

from __future__ import annotations

import copy
import json
import logging
import os
import sys
import time
from typing import Any, Dict, List, Optional

logger = logging.getLogger(__name__)

ONE_MIN_MS = 60_000
PAGE = 1000
# Forward paging cap for a fetch_ohlcv with `since` and no limit: what the
# fake client answers (every row from `since`) is unbounded on a live market.
MAX_PAGES = 30
SWEEP_INTERVAL_S = 10.0
DEFAULT_BALANCE = 1000.0

_HAS = {
    "fetchBalance": True,
    "fetchPositions": True,
    "fetchOpenOrders": True,
    "fetchTickers": True,
    "fetchTicker": True,
    "fetchOHLCV": True,
    "fetchMyTrades": True,
    "fetchTime": True,
    "createOrder": True,
    "cancelOrder": True,
    "setPositionMode": True,
    "setLeverage": True,
    "setMarginMode": True,
    "watchOrders": False,
}


def _tf_ms(timeframe: str) -> int:
    text = str(timeframe or "1m").strip().lower()
    units = {"m": ONE_MIN_MS, "h": 60 * ONE_MIN_MS, "d": 1440 * ONE_MIN_MS}
    return int(text[:-1]) * units[text[-1]]


def _now_ms() -> int:
    return int(time.time() * 1000)


def build_paper_client_class():
    from exchanges.fake import FakeCCXTClient, _copy_order
    from pure_funcs import ts_to_date

    class _Positions(dict):
        def __missing__(self, key):
            symbol, pside = key
            value = {"symbol": symbol, "position_side": pside, "size": 0.0, "entry_price": 0.0}
            self[key] = value
            return value

    class PaperClient(FakeCCXTClient):
        """FakeCCXTClient's account model over a live public market."""

        id = "fake"

        def __init__(self, public, *, quote: str, state_path: str, starting_balance: float,
                     fill_buffer: float) -> None:
            # Deliberately not FakeCCXTClient.__init__: that one builds a
            # scripted timeline, which is what this class replaces.
            self.has = dict(_HAS)
            self.options: Dict[str, Any] = {}
            self.urls: Dict[str, Any] = {}
            self.quote = quote
            self.scenario = {"name": "paper"}
            self.scenario_name = "paper"
            self.tick_interval_ms = ONE_MIN_MS
            self.public = public
            self.state_path = state_path
            self.fill_buffer = float(fill_buffer)
            self.markets: Dict[str, dict] = {}
            self.markets_by_id: Dict[str, dict] = {}
            self.symbols: List[str] = []
            self.position_mode = True
            self.leverage_by_symbol: Dict[str, int] = {}
            self.margin_mode_by_symbol: Dict[str, str] = {}
            self.request_log: List[dict] = []
            self._prices: Dict[str, float] = {}
            self._now_override: Optional[int] = None
            self._last_sweep = 0.0
            self.swept_until: Dict[str, int] = {}

            self.balance_total = float(starting_balance)
            self.balance_free = float(starting_balance)
            self.realized_pnl = 0.0
            self.realized_fees = 0.0
            self.positions = _Positions()
            self.open_orders: Dict[str, Dict[str, Any]] = {}
            self.fills: List[Dict[str, Any]] = []
            self._next_order_id = 1
            self._next_trade_id = 1
            self.started_ms = _now_ms()
            self._load_state()

        # ---- clock ---------------------------------------------------------

        @property
        def now_ms(self) -> int:
            return self._now_override if self._now_override is not None else _now_ms()

        @now_ms.setter
        def now_ms(self, value) -> None:
            self._now_override = None if value is None else int(value)

        @property
        def current_index(self) -> int:
            return 0

        @property
        def start_time_ms(self) -> int:
            return self.started_ms

        def get_current_step(self) -> dict:
            return {"timestamp": self.now_ms, "prices": self._prices, "candles": {}}

        def has_next_step(self) -> bool:
            return True

        def advance_time(self, steps: int = 1) -> bool:
            return True

        def _record_request(self, method: str, **payload: Any) -> None:
            return None

        # ---- persistence ---------------------------------------------------

        def _load_state(self) -> None:
            if not self.state_path or not os.path.isfile(self.state_path):
                logger.info("paper: new account, balance %.2f %s", self.balance_total, self.quote)
                return
            with open(self.state_path, encoding="utf-8") as f:
                state = json.load(f)
            self.balance_total = float(state["balance_total"])
            self.balance_free = self.balance_total
            self.realized_pnl = float(state.get("realized_pnl", 0.0))
            self.realized_fees = float(state.get("realized_fees", 0.0))
            for pos in state.get("positions", []):
                self.positions[(pos["symbol"], pos["position_side"])] = {
                    "symbol": pos["symbol"],
                    "position_side": pos["position_side"],
                    "size": float(pos["size"]),
                    "entry_price": float(pos["entry_price"]),
                }
            self.open_orders = {str(o["id"]): o for o in state.get("open_orders", [])}
            self.fills = list(state.get("fills", []))
            self._next_order_id = int(state.get("next_order_id", 1))
            self._next_trade_id = int(state.get("next_trade_id", 1))
            self.swept_until = {k: int(v) for k, v in state.get("swept_until", {}).items()}
            self.started_ms = int(state.get("started_ms", self.started_ms))
            logger.info(
                "paper: resumed account, balance %.2f %s, %d positions, %d open orders, %d fills",
                self.balance_total, self.quote,
                sum(1 for p in self.positions.values() if float(p["size"]) != 0.0),
                len(self.open_orders), len(self.fills),
            )

        def _save_state(self) -> None:
            if not self.state_path:
                return
            state = {
                "started_ms": self.started_ms,
                "balance_total": self.balance_total,
                "realized_pnl": self.realized_pnl,
                "realized_fees": self.realized_fees,
                "positions": [p for p in self.positions.values() if float(p["size"]) != 0.0],
                "open_orders": list(self.open_orders.values()),
                "fills": self.fills,
                "next_order_id": self._next_order_id,
                "next_trade_id": self._next_trade_id,
                "swept_until": self.swept_until,
                "saved_ms": _now_ms(),
            }
            tmp = self.state_path + ".tmp"
            with open(tmp, "w", encoding="utf-8") as f:
                json.dump(state, f)
            os.replace(tmp, self.state_path)

        # ---- market data (public, live) ------------------------------------

        async def load_markets(self, reload: bool = True) -> Dict[str, dict]:
            markets = _linear_swaps(await self.public.load_markets(reload), self.quote)
            self.markets = markets
            self.markets_by_id = {m["id"]: m for m in markets.values()}
            self.symbols = sorted(markets)
            return copy.deepcopy(markets)

        def _launch_ms(self, symbol: str) -> int:
            info = (self.markets.get(symbol) or {}).get("info") or {}
            try:
                return int(info.get("launchTime") or 0)
            except (TypeError, ValueError):
                return 0

        async def fetch_tickers(self, symbols=None) -> Dict[str, dict]:
            tickers = await self.public.fetch_tickers(symbols)
            for symbol, ticker in tickers.items():
                if ticker.get("last") is not None:
                    self._prices[symbol] = float(ticker["last"])
            await self._sweep()
            return tickers

        async def fetch_ticker(self, symbol: str) -> dict:
            ticker = await self.public.fetch_ticker(symbol)
            if ticker.get("last") is not None:
                self._prices[symbol] = float(ticker["last"])
            return ticker

        async def fetch_ohlcv(self, symbol: str, timeframe: str = "1m", since: Optional[int] = None,
                              limit: Optional[int] = None, params: Optional[dict] = None) -> List[list]:
            """With `since`: rows from `since` forward, up to `limit`. The
            forward-paging callers (candlestick manager, ccxt_bot) need this;
            Bybit alone, and the fake client given a `limit`, return the newest
            rows of the range instead."""
            params = dict(params or {})
            until = params.pop("until", None)
            if since is None:
                return await self.public.fetch_ohlcv(symbol, timeframe, None, limit, params)
            tf = _tf_ms(timeframe)
            start = max(int(since), self._launch_ms(symbol))
            # A request reaching back before the listing reads the first page
            # only (how a symbol's first timestamp is found).
            pages = 1 if int(since) <= self._launch_ms(symbol) else MAX_PAGES
            end_cap = int(until) if until is not None else _now_ms()
            rows: List[list] = []
            want = int(limit) if limit is not None else None
            for _ in range(pages):
                n = PAGE if want is None else min(PAGE, want - len(rows))
                if n <= 0 or start > end_cap:
                    break
                page_end = min(end_cap, start + n * tf - 1)
                page = await self.public.fetch_ohlcv(
                    symbol, timeframe, start, n, {**params, "until": page_end}
                )
                page = [r for r in page if start <= int(r[0]) <= page_end]
                rows.extend(page)
                start = page_end + 1
            return rows

        async def fetch_time(self) -> int:
            return _now_ms()

        # ---- fills ---------------------------------------------------------

        async def _sweep(self, force: bool = False) -> None:
            """Fill resting orders from the whole candles closed since the last sweep."""
            if not self.open_orders:
                return
            if not force and time.monotonic() - self._last_sweep < SWEEP_INTERVAL_S:
                return
            self._last_sweep = time.monotonic()
            changed = False
            now = _now_ms()
            last_closed = now // ONE_MIN_MS * ONE_MIN_MS - ONE_MIN_MS
            by_symbol: Dict[str, List[dict]] = {}
            for order in self.open_orders.values():
                by_symbol.setdefault(order["symbol"], []).append(order)
            for symbol, orders in by_symbol.items():
                first_eligible = min(
                    int(o["timestamp"]) // ONE_MIN_MS * ONE_MIN_MS + ONE_MIN_MS for o in orders
                )
                since = max(first_eligible, self.swept_until.get(symbol, 0))
                if since > last_closed:
                    continue
                try:
                    candles = await self.fetch_ohlcv(symbol, "1m", since, None,
                                                     {"until": last_closed + ONE_MIN_MS - 1})
                except Exception as exc:
                    logger.warning("paper: candles for %s unavailable: %s", symbol, exc)
                    continue
                for candle in candles:
                    ts, high, low = int(candle[0]), float(candle[2]), float(candle[3])
                    if ts > last_closed:
                        break
                    for order in list(orders):
                        if order["id"] not in self.open_orders:
                            continue
                        if ts < int(order["timestamp"]) // ONE_MIN_MS * ONE_MIN_MS + ONE_MIN_MS:
                            continue
                        price = float(order["price"])
                        hit = (low < price * (1.0 - self.fill_buffer)) if order["side"] == "buy" \
                            else (high > price * (1.0 + self.fill_buffer))
                        if hit:
                            self.open_orders.pop(order["id"])
                            self.now_ms = ts + ONE_MIN_MS - 1
                            try:
                                self._fill_order(order, fill_price=price, liquidity="maker")
                            finally:
                                self.now_ms = None
                            changed = True
                            logger.info("paper: filled %s %s %s @ %s",
                                        order["side"], order["amount"], symbol, price)
                    self.swept_until[symbol] = ts + ONE_MIN_MS
                if candles:
                    changed = True
            if changed:
                self._save_state()

        # ---- account (simulated) -------------------------------------------

        async def fetch_balance(self) -> dict:
            await self._sweep()
            return await super().fetch_balance()

        async def fetch_positions(self) -> List[dict]:
            await self._sweep()
            return await super().fetch_positions()

        async def fetch_open_orders(self, symbol: str = None) -> List[dict]:
            await self._sweep()
            return await super().fetch_open_orders(symbol)

        async def fetch_my_trades(self, symbol: str = None, since: Optional[int] = None,
                                  limit: Optional[int] = None, params: Optional[dict] = None) -> List[dict]:
            await self._sweep()
            return await super().fetch_my_trades(symbol, since, limit, params)

        async def create_order(self, symbol: str, type: str, side: str, amount: float,
                               price: Optional[float] = None, params: Optional[dict] = None) -> dict:
            if symbol not in self.markets:
                raise KeyError(f"paper: unknown symbol {symbol}")
            await self.fetch_ticker(symbol)
            last = self._prices[symbol]
            order_type = str(type or "limit").lower()
            if order_type == "limit" and price is not None:
                crosses = float(price) >= last if str(side).lower() == "buy" else float(price) <= last
                if crosses:
                    order_type = "market"
            # FakeCCXTClient fills a market order at the last price as taker
            # and rests a limit order; its own "crossed now" maker fill is
            # never reached because crossing orders were turned into market
            # orders above.
            result = await super().create_order(symbol, order_type, side, amount, price, params)
            self._save_state()
            return result

        def _limit_crossed_now(self, order: Dict[str, Any]) -> bool:
            return False

        async def cancel_order(self, order_id: str, symbol: str = None, params: Optional[dict] = None) -> dict:
            result = await super().cancel_order(order_id, symbol, params)
            self._save_state()
            return result

        async def close(self) -> None:
            self._save_state()
            await self.public.close()

    return PaperClient


def _starting_balance() -> float:
    raw = os.environ.get("PBTB_PAPER_BALANCE", "").strip()
    try:
        value = float(raw)
    except ValueError:
        return DEFAULT_BALANCE
    return value if value > 0 else DEFAULT_BALANCE


def make_public_client():
    import ccxt.async_support as ccxt_async

    client = ccxt_async.bybit({"enableRateLimit": True, "timeout": 30000})
    client.options["defaultType"] = "swap"
    return client


def _linear_swaps(markets: dict, quote: str) -> dict:
    return {
        symbol: market for symbol, market in markets.items()
        if market.get("swap") and market.get("linear") and market.get("settle") == quote
        and market.get("active", True)
    }


class _PublicMarkets:
    """What utils.load_markets needs of a client: the live Bybit linear swaps."""

    def __init__(self, public, quote: str = "USDT") -> None:
        self.public = public
        self.quote = quote

    async def load_markets(self, reload: bool = True) -> dict:
        return _linear_swaps(await self.public.load_markets(reload), self.quote)

    async def close(self) -> None:
        await self.public.close()


def install(public_factory=make_public_client) -> None:
    """Make passivbot's FakeBot trade on the paper client."""
    import exchanges.fake as fake
    import passivbot
    import utils

    PaperClient = build_paper_client_class()
    original_load_markets = utils.load_markets

    # The live startup loads the exchange's market table before the bot
    # exists, through a ccxt client named after the exchange; there is no
    # ccxt client named `fake`, so it is handed the public Bybit one.
    async def load_markets(ex, *args, **kwargs):
        if str(ex).lower() != "fake" or kwargs.get("cc") is not None:
            return await original_load_markets(ex, *args, **kwargs)
        markets_client = _PublicMarkets(public_factory())
        try:
            return await original_load_markets(ex, *args, cc=markets_client, **kwargs)
        finally:
            await markets_client.close()

    import procedures

    for module in (utils, passivbot, procedures):
        if getattr(module, "load_markets", None) is original_load_markets:
            module.load_markets = load_markets

    # `approved_coins: "all"` on the fake exchange expands to a scenario's
    # symbols; a paper bot has no scenario, so it expands to the market table
    # the startup above cached.
    def load_fake_approved_coins(config, *, quote=None):
        with open(os.path.join("caches", "fake", "markets.json"), encoding="utf-8") as f:
            markets = _linear_swaps(json.load(f), quote or "USDT")
        return sorted({utils.symbol_to_coin(symbol) for symbol in markets})

    utils._load_fake_approved_coins = load_fake_approved_coins

    def create_ccxt_sessions(self):
        backtest = self.config.get("backtest") or {}
        self.cca = PaperClient(
            public_factory(),
            quote=str(self.user_info.get("quote") or "USDT"),
            state_path=os.environ.get("PBTB_PAPER_STATE", ""),
            starting_balance=_starting_balance(),
            fill_buffer=float(backtest.get("limit_order_fill_buffer_fraction") or 0.0),
        )
        self.ccp = None
        self.ws_enabled = False
        logger.info("paper: trading on live Bybit market data, simulated account (no API key)")

    fake.FakeBot.create_ccxt_sessions = create_ccxt_sessions


def main() -> int:
    from passivbot_cli.main import main as cli_main

    install()
    return int(cli_main(sys.argv[1:]) or 0)


if __name__ == "__main__":
    raise SystemExit(main())
