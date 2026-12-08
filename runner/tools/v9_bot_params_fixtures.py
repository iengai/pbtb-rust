"""Write line-9 bot_params fixtures: configs and what passivbot v9 derives.

Run from the src/ directory of the pinned passivbot v9 checkout with its venv:
  python <runner>/tools/v9_bot_params_fixtures.py <runner>/tests/fixtures/configs/v9
Each case writes <name>.json (the config, as the runner reads it) and
<name>.expected.json (bot_params / strategy_params per side, for the side
globally and for every symbol in SYMBOLS).
"""
import copy, json, os, sys
sys.path.insert(0, ".")
from config.load import prepare_config
from config.overrides import parse_overrides
from config.runtime_compile import compile_runtime_config
from passivbot import Passivbot
from config.access import get_optional_config_value, require_config_value, require_live_value
from config.activation import side_activation
from config.age_policy import minimum_coin_age_days
from config.forager_hysteresis import forager_score_hysteresis
from config.policy import minimum_cost_filter
from config.risk_memory import require_loss_realization_policy
from config.strategy import normalize_strategy_kind

SYMBOLS = ["BTC/USDT:USDT", "ETH/USDT:USDT", "SOL/USDT:USDT", "1000PEPE/USDT:USDT"]


def coin_to_symbol(coin, verbose=True):
    """Stub market map; the runner's fixture test uses the same one."""
    if coin == "NOPE":
        return None
    return "1000PEPE/USDT:USDT" if coin == "PEPE" else f"{coin}/USDT:USDT"

out_dir = sys.argv[1]
base = json.load(open("../configs/examples/default_trailing_martingale_long.json"))
for k in ("backtest", "optimize", "monitor"):
    base.pop(k, None)


def case_example(c):
    return c


def case_sides(c):
    b = c["bot"]
    b["short"] = {
        "enabled": True,
        "risk": {"max_positions": 3, "total_wallet_exposure_limit_ratio": 0.75,
                 "unstuck": {"enabled": False}},
        "strategy": {"trailing_martingale": {"entry": {"ema_gate_mode": "  Initial ",
                                                        "initial_qty_fraction": 0.02}}},
    }
    b["long"]["entry_cooldown"] = {"max_duration_minutes": 120, "base_duration_minutes": 7}
    b["long"]["forager"] = {"score_weights": {"volume": 0.25, "ema_readiness": 0.25,
                                              "log_range": 0.25, "rms_directionality": 0.25}}
    g = b["global"]
    del g["risk"]["unstuck"]["loss_allowance_fraction"]
    del g["strategy"]["trailing_martingale"]["close"]["qty_fraction"]
    g["risk"]["max_positions"] = 7
    g["forager"]["score_hysteresis_margin"] = 0
    b["short"]["forager"] = {"score_hysteresis_margin": 0.05}
    b["short"]["universe"] = {"filter_by_min_effective_cost": False, "minimum_coin_age_days": 30}
    b["portfolio"]["risk"]["loss_realization"]["loss_gate"] = {
        "enabled": True, "max_realized_drawdown_fraction": 0.1}
    b["portfolio"]["execution"]["market_orders_allowed"] = True
    b["portfolio"]["hedge_mode"] = True
    c["live"]["execution"]["time_in_force"] = "post_only"
    g["risk"]["total_exposure_enforcer"] = {"enabled": True, "policy": "Reduce_Portfolio ",
                                            "threshold_ratio": 1.1}
    return c


def case_overrides(c):
    c["bot"]["short"] = {"enabled": True}
    c["coin_overrides"] = {
        "BTC": {"bot": {"long": {
            "wallet_exposure_limit_ratio": 0.3,
            "entry_cooldown": {"weights_minutes": {"exposure_ratio": 2.5}},
            "risk": {"unstuck": {"ema_distance_fraction": -0.01}, "hsl": {"panic_close_order_type": "market"}},
            "strategy": {"trailing_martingale": {"entry": {"ema_gate_mode": "reentry"},
                                                 "close": {"qty_fraction": 0.5}}},
        }}},
        "PEPE": {"bot": {"long": {"wallet_exposure_limit_ratio": 0.05,
                                  "risk": {"unstuck": {"enabled": False}}}}},
        "NOPE": {"bot": {"long": {"wallet_exposure_limit_ratio": 0.9}}},
        "ETH": {"bot": {"short": {"risk": {"position_exposure_enforcer": {"enabled": True}, "we_excess_allowance_fraction": 0.1},
                                  "strategy": {"trailing_martingale": {"log_range_ema_span_minutes": 30}}}}},
    }
    return c


def case_portfolio_hsl(c):
    c["bot"]["portfolio"]["risk"]["hsl"] = {
        "scope": "portfolio", "enabled": True, "cooldown_after_red_minutes": 1440.0,
        "drawdown_fraction_ema_span_minutes": 60.0, "drawdown_threshold_fraction": 0.2,
        "memory_ema_span_minutes": 10080.0, "panic_close_order_type": "market",
        "scale_budget_with_excess_allowance": False,
    }
    del c["bot"]["global"]["risk"]["hsl"]
    return c


CASES = {"example": case_example, "sides": case_sides, "overrides": case_overrides,
         "portfolio_hsl": case_portfolio_hsl}

for name, build in CASES.items():
    cfg = build(copy.deepcopy(base))
    path = os.path.join(out_dir, f"{name}.json")
    with open(path, "w") as f:
        json.dump(cfg, f, indent=1)
        f.write("\n")
    try:
        p = prepare_config(copy.deepcopy(cfg), live_only=True, verbose=False, target="live")
        p = parse_overrides(p, verbose=False)
        p = compile_runtime_config(p, runtime="live")
        bot = Passivbot.__new__(Passivbot)
        bot.config = p
        bot.coin_to_symbol = coin_to_symbol
        bot.markets_dict = {s: {} for s in SYMBOLS}
        bot.exchange = "bybit"
        bot.init_coin_overrides()
        bot.set_wallet_exposure_limit_ratios()
        _, gate_enabled, gate_cap = require_loss_realization_policy(p)
        exp = {"global_policy": {
            "side_activation": side_activation(p),
            "forager_score_hysteresis": forager_score_hysteresis(p),
            "filter_by_min_effective_cost": {s: minimum_cost_filter(p, s) for s in ("long", "short")},
            "market_orders_allowed": bool(require_config_value(p, "bot.portfolio.execution.market_orders_allowed")),
            "market_order_near_touch_fraction": float(require_config_value(p, "bot.portfolio.execution.market_order_near_touch_fraction")),
            "loss_gate_enabled": gate_enabled,
            "loss_gate_max_drawdown_fraction": gate_cap,
            "limit_orders_post_only": require_live_value(p, "time_in_force") == "post_only",
            "strategy_kind": normalize_strategy_kind(get_optional_config_value(p, "bot.portfolio.strategy_kind")),
        }, "config_hedge_mode": bool(get_optional_config_value(p, "bot.portfolio.hedge_mode", True)),
           "minimum_coin_age_days": {s: minimum_coin_age_days(p, s) for s in ("long", "short")}}
        for pside in ("long", "short"):
            exp[pside] = {"": {"bot_params": bot._bot_params_to_rust_dict(pside, None),
                               "strategy_params": bot._strategy_params_to_rust_dict(pside, None)}}
            for s in SYMBOLS:
                exp[pside][s] = {"bot_params": bot._bot_params_to_rust_dict(pside, s),
                                 "strategy_params": bot._strategy_params_to_rust_dict(pside, s)}
    except Exception as e:
        exp = {"error": f"{type(e).__name__}: {e}"}
    with open(os.path.join(out_dir, f"{name}.expected.json"), "w") as f:
        json.dump(exp, f, indent=1, sort_keys=True)
        f.write("\n")
    print(name, "error" if "error" in exp else "ok", exp.get("error", ""))
