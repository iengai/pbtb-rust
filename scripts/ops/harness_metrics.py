#!/usr/bin/env python3
"""How the agent harness behaves, measured from the repository's GitHub record.

  harness_metrics.py collect --since 2026-11-01 [--cache DIR]
  harness_metrics.py report  [--cache DIR] [--weeks 6] [--csv FILE]

`collect` reads, through `gh api` (REST only), every PR created since the date
with its commits, timeline and files, and the `verify` and `contract` workflow
runs of the same span, into DIR (default `.harness-metrics/`); a PR whose
`updated_at` has not moved is not fetched again. `report` prints a Markdown
report of the last WEEKS weeks by the week a PR was created and, with --csv,
one row per PR.

Only agent PRs count: the local agent App's (its numeric user id,
LOCAL_AGENT_USER_ID; unset, any Bot account other than github-actions and
dependabot), a cloud session's (the owner's account plus a marker
contract.cloud_session reads, so both scripts agree on what a cloud PR is), and
the fix agent's (`fix/issue-<n>` from github-actions). The PR body lines are
those docs/governance.md and .github/pull_request_template.md define: the
`GATE` lines, the reviewer tallies and finding lines, `Review-verdict`,
`Lesson`, `closes #<n>` and `Regression-of: #<n>`.

The metrics and what each is for are in docs/harness-metrics.md.
"""
from __future__ import annotations

import argparse
import csv
import json
import os
import re
import statistics
import subprocess
import sys
import time
from datetime import datetime, timedelta, timezone
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import contract  # noqa: E402

WORKFLOWS = ("verify.yml", "contract.yml")
SECTIONS = ("Why", "What", "Verification", "Review", "Knowledge")
TITLE = re.compile(r"^(feat|fix|refactor|test|chore|docs|infra|perf)(\([^)]+\))?!?: \S")
# The same type list as the gate's branch-name step (.github/scripts/gate.sh).
BRANCH_TYPES = "feat|fix|refactor|test|chore|docs|infra|perf|revert"
BRANCH = re.compile(rf"^({BRANCH_TYPES})/[a-z0-9][a-z0-9.-]*$")
# A cloud session keeps the `claude/` prefix contract reads as its marker. Its
# PRs opened before the rule (CLOUD_BRANCH_RULE_FROM) had no name to follow.
CLOUD_BRANCH = re.compile(rf"^claude/({BRANCH_TYPES})-[a-z0-9][a-z0-9.-]*$")
CLOUD_BRANCH_RULE_FROM = "2026-12-16"
GATE_LINE = re.compile(r"^\s*GATE \S+: (ok|FAIL)|\bGate: ", re.M)
LESSON = re.compile(r"\[cat:([\w-]+)\]\s*Lesson:\s*`?\s*(.*)")
CLOSES = re.compile(r"\b(?:closes|fixes|resolves) #\d+", re.I)
REGRESSION = re.compile(r"^Regression-of:\s*#(\d+)", re.M)
IMPORTANT = re.compile(r"(\d+) important\b", re.I)
FINDING = re.compile(r"^\s*-\s*.{0,40}?\b(important|nit|pre-existing)\b", re.I)
SLUG = re.compile(r"cat:([\w-]+)|·\s*([a-z][\w-]+)\s*·")
FIXES = re.compile(r"^(feat|refactor|perf)\b")
DOC_PATH = re.compile(r"(\.md$|^docs/|^site/data/|Cargo\.lock$)")


def gh(path: str, tries: int = 4) -> object:
    for attempt in range(tries):
        run = subprocess.run(["gh", "api", "-H", "Accept: application/vnd.github+json", path],
                             capture_output=True, text=True, encoding="utf-8")
        if run.returncode == 0:
            return json.loads(run.stdout)
        time.sleep(2 ** attempt)
    raise SystemExit(f"gh api {path} failed {tries} times: {run.stderr.strip()[:300]}")


def pages(path: str, key: str | None = None, stop=None) -> list:
    """Every item of a paged REST list; `stop(item)` true ends the walk early
    (the PR list is newest first)."""
    items, page = [], 1
    while True:
        sep = "&" if "?" in path else "?"
        got = gh(f"{path}{sep}per_page=100&page={page}")
        batch = got[key] if key else got
        for item in batch:
            if stop and stop(item):
                return items
            items.append(item)
        if len(batch) < 100:
            return items
        page += 1


def collect(repo: str, since: str, cache: Path) -> int:
    (cache / "pr").mkdir(parents=True, exist_ok=True)
    prs = pages(f"repos/{repo}/pulls?state=all&sort=created&direction=desc",
                stop=lambda p: p["created_at"] < since)
    meta = {"repo": repo, "since": since, "owner_id": gh(f"repos/{repo}")["owner"]["id"],
            "collected_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")}
    fetched = 0
    for p in prs:
        f = cache / "pr" / f"{p['number']}.json"
        if f.exists() and json.loads(f.read_text())["pr"]["updated_at"] == p["updated_at"]:
            continue
        n = p["number"]
        f.write_text(json.dumps({
            "pr": p,
            "commits": pages(f"repos/{repo}/pulls/{n}/commits"),
            "timeline": pages(f"repos/{repo}/issues/{n}/timeline"),
            "files": [x["filename"] for x in pages(f"repos/{repo}/pulls/{n}/files")],
        }))
        fetched += 1
    for wf in WORKFLOWS:
        runs = pages(f"repos/{repo}/actions/workflows/{wf}/runs?event=pull_request&created=%3E%3D{since[:10]}",
                     key="workflow_runs")
        (cache / f"runs-{wf}.json").write_text(json.dumps(runs))
    (cache / "meta.json").write_text(json.dumps(meta))
    print(f"{len(prs)} PRs since {since}, {fetched} fetched, into {cache}")
    return 0


def ts(s: str | None) -> datetime | None:
    return datetime.strptime(s, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc) if s else None


def actor(pr: dict, commits: list, owner_id: int, agent_id: str) -> str | None:
    user = pr["user"]
    if agent_id and str(user["id"]) == agent_id:
        return "app"
    if not agent_id and user["type"] == "Bot" and user["login"] not in ("github-actions[bot]", "dependabot[bot]"):
        return "app"
    if user["login"] == "github-actions[bot]" and pr["head"]["ref"].startswith("fix/issue-"):
        return "ci-agent"
    shaped = {"headRefName": pr["head"]["ref"], "body": pr["body"] or "",
              "commits": {"nodes": [{"commit": {"message": c["commit"]["message"]}} for c in commits]}}
    if user["id"] == owner_id and contract.cloud_session(shaped):
        return "cloud"
    return None


def section(body: str, name: str) -> str:
    m = re.search(rf"^##\s+{name}\b.*?$(.*?)(?=^##\s|\Z)", body, re.M | re.S)
    return m.group(1) if m else ""


def slug_of(line: str) -> str:
    m = SLUG.search(line)
    return (m.group(1) or m.group(2)) if m else ""


def review_facts(body: str) -> dict:
    """The self-review record: Important findings reported before the verdict,
    finding lines, REPEAT lines and their slugs."""
    review = section(body, "Review")
    lines = [ln for ln in review.splitlines() if not ln.startswith("Review-verdict")]
    important = sum(int(n) for ln in lines for n in IMPORTANT.findall(ln))
    findings = [ln for ln in lines if FINDING.match(ln) and not IMPORTANT.search(ln)]
    repeats = [ln for ln in findings if "REPEAT" in ln]
    return {"important": important, "findings": len(findings), "repeats": len(repeats),
            "repeat_slugs": [s for s in map(slug_of, repeats) if s],
            "tallied": bool(IMPORTANT.search(review) or "no important findings" in review)}


def runs_of(pr: dict, runs: list) -> list[str]:
    lo = ts(pr["created_at"]) - timedelta(minutes=1)
    hi = ts(pr["merged_at"] or pr["closed_at"] or "2999-01-01T00:00:00Z") + timedelta(minutes=1)
    mine = [r for r in runs
            if pr["number"] in [x["number"] for x in r.get("pull_requests", [])]
            or (r["head_branch"] == pr["head"]["ref"] and lo <= ts(r["created_at"]) <= hi)]
    return [r["conclusion"] for r in sorted(mine, key=lambda r: r["created_at"])
            if r["conclusion"] in ("success", "failure")]


def branch_ok(ref: str, who: str, created: str) -> bool:
    if who == "cloud":
        return bool(CLOUD_BRANCH.match(ref)) or created < CLOUD_BRANCH_RULE_FROM
    return bool(BRANCH.match(ref))


def pr_row(d: dict, runs: dict, owner_id: int, agent_id: str) -> dict | None:
    pr, commits, timeline = d["pr"], d["commits"], d["timeline"]
    who = actor(pr, commits, owner_id, agent_id)
    if who is None:
        return None
    body = pr["body"] or ""
    created = ts(pr["created_at"])
    merged = ts(pr["merged_at"])
    gate = runs_of(pr, runs.get("verify.yml", []))
    con = runs_of(pr, runs.get("contract.yml", []))
    after_open = sum(1 for c in commits if ts(c["commit"]["committer"]["date"]) > created + timedelta(minutes=2))
    force = sum(1 for e in timeline if e.get("event") == "head_ref_force_pushed")
    owner_touch = any(e.get("event") in ("commented", "reviewed")
                      and ((e.get("actor") or e.get("user") or {}).get("id") == owner_id)
                      for e in timeline) and who != "cloud"
    held = any(e.get("event") == "labeled" and e["label"]["name"] == contract.HOLD for e in timeline)
    lesson = LESSON.search(body)
    verdict = contract.VERDICT.findall(body)
    rf = review_facts(body)
    first_commit = min((ts(c["commit"]["author"]["date"]) for c in commits), default=None)
    regression = REGRESSION.search(body)
    return {
        "number": pr["number"], "actor": who, "title": pr["title"], "created": pr["created_at"],
        "week": created.strftime("%G-W%V"), "merged": pr["merged_at"],
        "state": "merged" if merged else pr["state"],
        "gate_runs": len(gate), "gate_failures": gate.count("failure"),
        "gate_first_pass": (gate[0] == "success") if gate else None,
        "contract_runs": len(con), "contract_failures": con.count("failure"),
        "contract_first_pass": (con[0] == "success") if con else None,
        "sections": all(re.search(rf"^##\s+{s}\b", body, re.M) for s in SECTIONS),
        "gate_lines": bool(GATE_LINE.search(body)),
        "verdict": bool(verdict),
        "lesson": bool(lesson),
        "lesson_slug": lesson.group(1) if lesson else "",
        "lesson_none": bool(lesson) and lesson.group(2).strip().lower().startswith("none"),
        "closes_issue": bool(CLOSES.search(body)),
        "regression_of": int(regression.group(1)) if regression else None,
        "title_ok": bool(TITLE.match(pr["title"])),
        "branch_ok": branch_ok(pr["head"]["ref"], who, pr["created_at"]),
        "important": rf["important"] if rf["tallied"] else None,
        "findings": rf["findings"], "repeats": rf["repeats"],
        "repeat_slugs": " ".join(rf["repeat_slugs"]),
        "commits": len(commits), "commits_after_open": after_open, "force_pushes": force,
        "rework": after_open + force + gate.count("failure"),
        "owner_intervened": owner_touch or held,
        "cycle_h": round((merged - created).total_seconds() / 3600, 2) if merged else None,
        "lead_h": round((merged - first_commit).total_seconds() / 3600, 2) if merged and first_commit else None,
        "files": d["files"],
    }


def mark_followups(rows: list[dict]) -> None:
    """`followed_by_fix`: a merged feat/refactor/perf PR that a fix PR merged
    within 7 days names in `Regression-of`, or, failing any such line, that a
    fix PR merged within 7 days shares a non-doc file with (a proxy that also
    counts planned follow-ups)."""
    merged = [r for r in rows if r["merged"]]
    named = {r["regression_of"] for r in merged if r["regression_of"]}
    for r in merged:
        r["regressed"] = r["number"] in named
        r["followed_by_fix"] = None
        code = {f for f in r["files"] if not DOC_PATH.search(f)}
        if not FIXES.match(r["title"]) or not code:
            continue
        t0 = ts(r["merged"])
        r["followed_by_fix"] = r["regressed"] or any(
            x["title"].startswith("fix") and t0 < ts(x["merged"]) <= t0 + timedelta(days=7)
            and code & set(x["files"]) for x in merged)


def rate(rows: list[dict], key: str, want=True) -> str:
    vals = [r[key] for r in rows if r.get(key) is not None]
    if not vals:
        return "–"
    return f"{100 * sum(1 for v in vals if v == want) / len(vals):.0f}%"


def mid(rows: list[dict], key: str, q: float = 0.5) -> str:
    vals = sorted(r[key] for r in rows if r.get(key) is not None)
    if not vals:
        return "–"
    return f"{vals[min(len(vals) - 1, int(q * len(vals)))]:.1f}" if q != 0.5 else f"{statistics.median(vals):.1f}"


def compliant(r: dict) -> bool:
    return r["sections"] and r["gate_lines"] and r["verdict"] and r["lesson"]


METRICS = [
    ("PRs", lambda g: str(len(g))),
    ("gate first-pass", lambda g: rate(g, "gate_first_pass")),
    ("gate failures / PR", lambda g: f"{statistics.mean(r['gate_failures'] for r in g):.2f}" if g else "–"),
    ("contract first-pass", lambda g: rate(g, "contract_first_pass")),
    ("first draft with an Important", lambda g: rate([{"x": r["important"] > 0 if r["important"] is not None else None} for r in g], "x")),
    ("Important / PR", lambda g: f"{statistics.mean(r['important'] for r in g if r['important'] is not None):.2f}"
        if any(r["important"] is not None for r in g) else "–"),
    ("escaped (feat fixed within 7 d)", lambda g: rate(g, "followed_by_fix")),
    ("named regressions", lambda g: str(sum(1 for r in g if r.get("regressed")))),
    ("process-compliant", lambda g: rate([{"x": compliant(r)} for r in g], "x")),
    ("naming-compliant", lambda g: rate([{"x": r["title_ok"] and r["branch_ok"]} for r in g], "x")),
    ("closes an issue", lambda g: rate(g, "closes_issue")),
    ("rework / PR (median)", lambda g: mid(g, "rework")),
    ("owner intervened", lambda g: rate(g, "owner_intervened")),
    ("created→merged h (median)", lambda g: mid(g, "cycle_h")),
    ("created→merged h (p90)", lambda g: mid(g, "cycle_h", 0.9)),
    ("first commit→merged h (median)", lambda g: mid(g, "lead_h")),
    ("REPEAT share of findings", lambda g: f"{100 * sum(r['repeats'] for r in g) / max(1, sum(r['findings'] for r in g)):.0f}%"
        if sum(r["findings"] for r in g) else "–"),
    ("Lesson other than none", lambda g: rate([{"x": not r["lesson_none"] if r["lesson"] else None} for r in g], "x")),
]


def table(groups: dict[str, list[dict]]) -> list[str]:
    out = ["| metric | " + " | ".join(groups) + " |", "|---" * (len(groups) + 1) + "|"]
    for name, fn in METRICS:
        out.append(f"| {name} | " + " | ".join(fn(g) for g in groups.values()) + " |")
    return out


def counts(rows: list[dict], key: str) -> str:
    c: dict[str, int] = {}
    for r in rows:
        for s in (r[key] or "").split():
            c[s] = c.get(s, 0) + 1
    return ", ".join(f"{k} {v}" for k, v in sorted(c.items(), key=lambda kv: -kv[1])[:8]) or "none"


def load_rows(cache: Path, agent_id: str) -> tuple[list[dict], dict]:
    meta = json.loads((cache / "meta.json").read_text())
    runs = {wf: json.loads((cache / f"runs-{wf}.json").read_text()) for wf in WORKFLOWS
            if (cache / f"runs-{wf}.json").exists()}
    rows = []
    for f in sorted((cache / "pr").glob("*.json")):
        row = pr_row(json.loads(f.read_text()), runs, meta["owner_id"], agent_id)
        if row:
            rows.append(row)
    mark_followups(rows)
    return rows, meta


def report(rows: list[dict], meta: dict, weeks: int) -> str:
    end = ts(meta["collected_at"])
    start = (end - timedelta(days=end.weekday(), weeks=weeks - 1)).strftime("%Y-%m-%d")
    window = [r for r in sorted(rows, key=lambda r: r["created"]) if r["created"] >= start]
    shown: dict[str, list[dict]] = {}
    for r in window:
        shown.setdefault(r["week"], []).append(r)
    by_actor = {a: [r for r in window if r["actor"] == a] for a in ("app", "cloud", "ci-agent")}
    by_actor = {a: g for a, g in by_actor.items() if g}
    out = [f"# Harness metrics, {meta['collected_at'][:10]}", "",
           f"Agent PRs created since {start}, the last {weeks} ISO weeks ({len(window)} PRs; repository {meta['repo']}); "
           "a week with no agent PR has no column. "
           "Definitions: docs/harness-metrics.md.", "", "## By week created", ""]
    out += table(shown)
    out += ["", "## By actor, same window", ""]
    out += table(by_actor)
    out += ["", "## Slugs, same window", "",
            f"- REPEAT findings: {counts(window, 'repeat_slugs')}",
            f"- Lesson lines: {counts(window, 'lesson_slug')}"]
    regressions = [r for r in window if r["regression_of"]]
    if regressions:
        out.append("- Named regressions: " + ", ".join(f"#{r['number']} fixes #{r['regression_of']}" for r in regressions))
    return "\n".join(out) + "\n"


def write_csv(rows: list[dict], path: str) -> None:
    keys = list(dict.fromkeys(k for r in rows for k in r if k != "files"))
    with open(path, "w", newline="", encoding="utf-8") as fh:
        w = csv.DictWriter(fh, keys, extrasaction="ignore")
        w.writeheader()
        w.writerows(sorted(rows, key=lambda r: r["number"]))


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--cache", default=".harness-metrics")
    sub = ap.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("collect", help="fetch agent PR evidence from GitHub into the cache")
    c.add_argument("--since", required=True, help="YYYY-MM-DD: PRs created on or after it")
    c.add_argument("--repo", default=os.environ.get("GH_REPO", "iengai/pbtb-rust"))
    r = sub.add_parser("report", help="print the Markdown report from the cache")
    r.add_argument("--weeks", type=int, default=6)
    r.add_argument("--csv", help="also write one row per agent PR here")
    a = ap.parse_args()
    cache = Path(a.cache)
    if a.cmd == "collect":
        return collect(a.repo, a.since, cache)
    rows, meta = load_rows(cache, os.environ.get("LOCAL_AGENT_USER_ID", "").strip())
    if a.csv:
        write_csv(rows, a.csv)
    sys.stdout.write(report(rows, meta, a.weeks))
    return 0


if __name__ == "__main__":
    sys.exit(main())
