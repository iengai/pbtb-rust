#!/usr/bin/env python3
"""Archive a template: out of the catalogue, for everyone, without destroying it.

An archived template moves from ``predefined/`` to the ``retired/`` key prefix
in the same bucket. Nothing lists it after that — ``S3TemplateRepository::list``
scans the ``predefined/`` prefix only — so it leaves the Telegram chooser, the
API and the site, the operator's view included, while the object, its version
history and any bot that still names it are untouched. Moving it back is the
same command with the prefixes swapped. A *retired* template in the catalogue's
sense — offered to the operator's account alone — is a different thing: it stays
under ``predefined/`` with ``pbtb.audience: "operator"``, switched on the
console's Configs page (``PUT /api/v1/templates/{id}/audience``).

Its backtest artifact is deleted from ``site/templates`` and the index rebuilt,
so the published catalogue drops it too. The artifact is recoverable from git,
and from the object, by re-running ``backtest_templates.py``.

Archiving a template a bot's stored config still names is refused: the bot would
keep running (nothing resolves a template by name at launch) but its config
could no longer be re-applied, and the refusal is cheaper than finding out
later. So is archiving a template another one was forked from, unless that one
is archived with it: what the child changes is read off its parent.

Usage::

    python scripts/archive_templates.py <id> [<id> …]                 # dry run
    python scripts/archive_templates.py <id> … --apply --profile dev
    python scripts/archive_templates.py <id> … --restore --apply --profile dev
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import tempfile
from pathlib import Path

from backtest_templates import republish_template_audiences, sync_templates, write_index
from template_naming import resolve

REPO_ROOT = Path(__file__).resolve().parents[1]
SITE_DIR = REPO_ROOT / "site" / "templates"
BUCKET = "scalable-cluster-dev-bot-configs"
LIVE = "predefined/"
ARCHIVED = "retired/"
TABLE = "scalable-cluster-dev-bots"


def aws(args: list[str], profile: str | None) -> str:
    cmd = ["aws", *args]
    if profile:
        cmd += ["--profile", profile]
    return subprocess.run(cmd, check=True, capture_output=True, text=False).stdout.decode("utf-8")


def quoted_templates(body: dict) -> set[str]:
    """Every template id a stored bot config quotes, under its current id.

    The quoted templates are ``pbtb.name``, the template the bot was built
    from, and the name in each ``pbtb.strategies`` entry, which a combined bot
    sets to a different template per side. A config keeps the name it was
    applied under, which may predate the current id; unresolved, the check
    would wave through a running template.

    >>> sorted(quoted_templates({"pbtb": {"name": "bybit-mix10-1000u-bold-v8"}}))
    ['tpl-5syk2duu']
    >>> sorted(quoted_templates({"pbtb": {"name": "tpl-bzwt9jn2"},
    ...     "strategies": [{"name": "bybit-mix10-500u-guard-v7", "side": "short"}]}))
    ['tpl-bzwt9jn2', 'tpl-mvgw3zk4']
    """
    meta = body.get("pbtb") or {}
    names = [meta.get("name") or body.get("strategy_name") or body.get("name")]
    strategies = meta.get("strategies") or body.get("strategies") or []
    names += [s.get("name") for s in strategies if isinstance(s, dict)]
    return {resolve(name) for name in names if name}


def templates_in_use(profile: str | None) -> dict[str, str]:
    """template id -> the bot whose stored config quotes it."""
    scan = json.loads(
        aws(["dynamodb", "scan", "--table-name", TABLE, "--output", "json"], profile)
    )
    in_use: dict[str, str] = {}
    for item in scan.get("Items", []):
        pk = item.get("pk", {}).get("S", "")
        sk = item.get("sk", {}).get("S", "")
        if not pk.startswith("user_id#") or "#" in sk:
            continue  # only bot rows, whose sk is the bare bot_id
        user_id = pk.removeprefix("user_id#")
        key = f"{user_id}/{sk}/{sk}.json"
        try:
            body = json.loads(aws(["s3", "cp", f"s3://{BUCKET}/{key}", "-"], profile))
        except subprocess.CalledProcessError:
            continue  # a bot with no config yet
        bot = item.get("name", {}).get("S", sk)
        for template in quoted_templates(body):
            in_use[template] = bot
    return in_use


def children(bodies: dict[str, dict]) -> dict[str, list[str]]:
    """template id -> the templates forked from it, given id -> body.

    >>> fork = {"lab": {"fork": {"parent": "tpl-a", "kind": "variant"}}}
    >>> children({"tpl-a": {}, "tpl-b": fork, "tpl-c": fork})
    {'tpl-a': ['tpl-b', 'tpl-c']}
    """
    out: dict[str, list[str]] = {}
    for template, body in bodies.items():
        parent = ((body.get("lab") or {}).get("fork") or {}).get("parent")
        if parent:
            out.setdefault(parent, []).append(template)
    return out


def orphaned(ids: list[str], bodies: dict[str, dict]) -> list[tuple[str, list[str]]]:
    """Each of `ids` with the children it would leave behind in the catalogue."""
    family = children(bodies)
    left = [(i, [c for c in family.get(i, []) if c not in ids]) for i in ids]
    return [(i, kids) for i, kids in left if kids]


def catalogue(profile: str | None) -> dict[str, dict]:
    """Every template under ``predefined/``, id -> body."""
    with tempfile.TemporaryDirectory() as scratch:
        sync_templates(Path(scratch), profile)
        return {path.stem: json.loads(path.read_text(encoding="utf-8"))
                for path in Path(scratch).glob("*.json")}


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("ids", nargs="+", help="template ids to archive")
    parser.add_argument("--apply", action="store_true", help="write (default is a dry run)")
    parser.add_argument("--profile", default=None, help="AWS CLI profile")
    parser.add_argument("--restore", action="store_true", help="move back into the catalogue")
    args = parser.parse_args()

    # A template named by an id it had before is acted on under its current one.
    ids = [resolve(i) for i in args.ids]
    src, dst = (ARCHIVED, LIVE) if args.restore else (LIVE, ARCHIVED)

    if not args.restore:
        in_use = templates_in_use(args.profile)
        blocked = [(i, in_use[i]) for i in ids if i in in_use]
        if blocked:
            for template, bot in blocked:
                print(f"error: {template} is the stored config of {bot!r}", file=sys.stderr)
            return 1
        left = orphaned(ids, catalogue(args.profile))
        if left:
            for template, kids in left:
                print(f"error: {template} is the parent of {', '.join(kids)}; archive those first",
                      file=sys.stderr)
            return 1

    for template in ids:
        print(f"  {src}{template}.json -> {dst}{template}.json")
        if not args.apply:
            continue
        aws(["s3", "mv", f"s3://{BUCKET}/{src}{template}.json",
             f"s3://{BUCKET}/{dst}{template}.json"], args.profile)
        artifact = SITE_DIR / f"{template}.json"
        if args.restore:
            print("    (re-run backtest_templates.py to publish its backtest again)")
        elif artifact.exists():
            artifact.unlink()
            print(f"    removed {artifact.relative_to(REPO_ROOT)}")

    if args.apply and not args.restore:
        write_index()
        print(f"  index.json rebuilt from {len(list(SITE_DIR.glob('*.json'))) - 1} artifacts")
        republish_template_audiences(args.profile)
    if args.apply:
        print("  re-run annotate_templates.py --apply: the title suffixes follow the catalogue")
    if not args.apply:
        print("\n(dry run) re-run with --apply to write.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
