"""Write the passivbot v9 bot field catalog the line-9 config resolver embeds.

Run from the src/ directory of a passivbot v9 checkout (the pinned tag) with
its venv:  python <runner>/tools/gen_v9_bot_catalog.py > <runner>/crates/runner/src/v9/bot_catalog.json
"""
import json, subprocess, sys
sys.path.insert(0, ".")
from config.bot_inheritance import get_side_field_catalog
from config.field_registry import LIVE_OPERATIONAL_PATHS
from config.field_spec import NO_DEFAULT
from config.schema import get_template_config

catalog = get_side_field_catalog()
side = [
    {"path": list(f.suffix), "inheritable": bool(f.inheritable), "default": f.default_value()}
    for f in catalog.fields
]
portfolio = []
for f in catalog.portfolio_fields:
    entry = {"path": list(f.path[2:])}
    if f.default is not NO_DEFAULT:
        entry["default"] = f.default
    portfolio.append(entry)
portfolio.sort(key=lambda e: e["path"])
describe = subprocess.check_output(["git", "describe", "--tags", "--always"], text=True).strip()
live_paths = {k: list(v) for k, v in sorted(LIVE_OPERATIONAL_PATHS.items())}
live_defaults = get_template_config()["live"]
json.dump({"passivbot": describe, "side": side, "portfolio": portfolio,
           "live_paths": live_paths, "live_defaults": live_defaults}, sys.stdout, indent=1)
sys.stdout.write("\n")
