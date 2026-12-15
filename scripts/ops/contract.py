"""The `contract` check: whether an agent PR may merge.

  contract.py check --pr N       (CI; env GH_TOKEN, GH_REPO, LOCAL_AGENT_USER_ID)

An agent PR is one the local agent App authored (matched by its numeric user
id, LOCAL_AGENT_USER_ID; unset fails every PR), or one the owner's account
authored from a cloud session: its head branch starts `claude/`, its body
carries the Claude Code footer or the project attribution marker, or one of its
last 100 commits carries a `Claude-Session:` or `Co-Authored-By: Claude`
trailer (cloud_session). An agent PR passes only when all of these hold; every
other PR passes, since a person merges it (docs/governance.md § Autonomy
tiers):

  - its body carries `Review-verdict: pass @ <sha>` naming pr-reviewer, with
    every tally on the line at 0 important, for the PR's head commit or for an
    ancestor of it when every later commit is by the PR's author (for a cloud
    PR, the owner's account or a commit carrying a `Claude-Session:` trailer,
    since a cloud session commits under its own identity), has a subject starting
    `review:`, and changes only files the reviewed diff already changed (a fix for a
    finding the review raised needs no second review), and GitHub's compare of
    those commits fits in one read;
  - the owner has not held it: no `hold` label on it, and the owner's last
    `hold` event on it is not an add. The label must exist and be older than
    the PR, and every label event must fit in one read: deleting and
    recreating the label strips it without an event, and a flood of events
    would push the owner's out of view;
  - every issue it closes asks for a merge tier, was opened by a member or the
    App, and was last edited by its author or the owner, so the tier read is
    the one its author chose.

The verdict line is written by the session that wrote the code: it records
that the review ran on this commit, not that someone else approved it; the
`review:` commits after it are the session's word that they only take what the
review asked for.
The workflows, this script and what it imports, the hooks and settings that
refuse an agent's commands, and the App's identity need the owner's approval,
and that is `.github/CODEOWNERS` under the ruleset's code-owner review, not
this script: a PR can rewrite this file or its workflow, and its own run would
use them.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import fix_issue  # noqa: E402

HOLD = "hold"
CLOUD_BRANCH = "claude/"
CLOUD_BODY = re.compile(r"claude-projects-attribution|Generated (?:by|with) \[Claude Code\]")
CLOUD_TRAILER = re.compile(r"^(?:Claude-Session:|Co-Authored-By: Claude\b)", re.M | re.I)
COMMITS = 100
REVIEW_FIX = re.compile(r"^review: ")
REVIEWER = "pr-reviewer"
VERDICT = re.compile(r"^Review-verdict:\s*pass\s*@\s*([0-9a-f]{7,40})\b(.*)$", re.M)
TALLY = re.compile(r"(\d+) important\b|no important findings", re.I)
EVENTS = 100
# A compare lists at most this many files; a list at the cap may hide one the
# review did not cover. Its commits list is capped too, and `total_commits`
# says when it was.
COMPARE_FILES = 300

ACTOR = "... on User { databaseId } ... on Bot { databaseId }"
QUERY = f"""
query($owner: String!, $name: String!, $pr: Int!) {{
  repository(owner: $owner, name: $name) {{
    owner {{ ... on User {{ databaseId }} ... on Organization {{ databaseId }} }}
    holdLabel: label(name: "{HOLD}") {{ createdAt }}
    pullRequest(number: $pr) {{
      body headRefOid headRefName baseRefOid createdAt
      commits(last: {COMMITS}) {{ nodes {{ commit {{ message }} }} }}
      author {{ {ACTOR} }}
      labels(first: 50) {{ nodes {{ name }} }}
      timelineItems(itemTypes: [LABELED_EVENT, UNLABELED_EVENT], last: {EVENTS}) {{
        filteredCount
        nodes {{
          __typename
          ... on LabeledEvent {{ label {{ name }} actor {{ {ACTOR} }} }}
          ... on UnlabeledEvent {{ label {{ name }} actor {{ {ACTOR} }} }}
        }}
      }}
      closingIssuesReferences(first: 20) {{
        nodes {{ number body authorAssociation author {{ {ACTOR} }} editor {{ {ACTOR} }} }}
      }}
    }}
  }}
}}
"""


def actor_id(node: dict | None) -> object:
    return (node or {}).get("databaseId")


def changed_paths(compared: dict) -> set[str]:
    """Every path a compare touched; a rename counts its old path too, or a
    `review:` commit could move an unreviewed file onto a reviewed one."""
    paths = set()
    for f in compared.get("files", []):
        paths.add(f["filename"])
        if f.get("previous_filename"):
            paths.add(f["previous_filename"])
    return paths


def cloud_session(pr: dict) -> bool:
    """Whether a PR came from a Claude Code cloud session, which acts through
    the owner's account: the branch it must push to, the footer and marker
    its PR body carries, or the trailers its commits carry."""
    if (pr.get("headRefName") or "").startswith(CLOUD_BRANCH):
        return True
    if CLOUD_BODY.search(pr.get("body") or ""):
        return True
    return any(CLOUD_TRAILER.search(n["commit"]["message"] or "")
               for n in ((pr.get("commits") or {}).get("nodes") or []))


def followup_problem(sha: str, head: str, after: dict, reviewed: set[str], author_id: str,
                     cloud: bool = False) -> str:
    """Why the commits after the reviewed one are not review fixes, or "".

    `after` is GitHub's compare of the reviewed commit with the head; `reviewed`
    the files the reviewed diff (merge base to the reviewed commit) changed.
    """
    if after.get("status") not in ("ahead", "identical"):
        return f"the review verdict is for {sha}, which is not an ancestor of the head {head[:7]}: review again"
    listed = after.get("commits", [])
    if after.get("total_commits", len(listed)) > len(listed):
        return (f"{after['total_commits']} commits follow the reviewed one, more than GitHub lists "
                f"({len(listed)}): review again")
    if len(after.get("files", [])) >= COMPARE_FILES:
        return f"the commits after the review change {COMPARE_FILES} files or more, as many as GitHub lists, so one may be unseen: review again"
    for c in after.get("commits", []):
        by_author = str((c.get("author") or {}).get("id")) == author_id
        by_session = cloud and CLOUD_TRAILER.search(c["commit"]["message"] or "") is not None
        if not (by_author or by_session):
            return f"{c['sha'][:7]} after the reviewed commit is not by the PR's author: review the new commits"
        if not REVIEW_FIX.match(c["commit"]["message"]):
            return (f"{c['sha'][:7]} after the reviewed commit is not a `review:` fix: "
                    f"review the new commits and update the line")
    outside = sorted(changed_paths(after) - reviewed)
    if outside:
        return (f"commits after the review change files it did not cover "
                f"({', '.join(outside[:3])}{', …' if len(outside) > 3 else ''}): review again")
    return ""


def verdict_problem(body: str, head: str, followups=None) -> str:
    """Why the body's review verdict does not clear the head commit, or "".

    `followups(sha)` judges the commits between a reviewed ancestor and the
    head (followup_problem); without it only the head itself is cleared.
    """
    found = VERDICT.findall(body or "")
    if not found:
        return "no `Review-verdict: pass @ <sha>` line: run the review passes (pbtb-ship) and add it"
    sha, rest = found[-1]
    if not head.startswith(sha):
        if followups is None:
            return f"the review verdict is for {sha}, the head is {head[:7]}: review the new commits and update the line"
        problem = followups(sha)
        if problem:
            return problem
    if REVIEWER not in rest:
        return f"the review verdict does not name {REVIEWER}"
    tallies = TALLY.findall(rest)
    if not tallies:
        return "the review verdict carries no tally"
    if any(n and int(n) for n in tallies):
        return "the review verdict counts an important finding"
    return ""


def hold_problem(pr: dict, owner: object, label: dict | None) -> str:
    if label is None:
        return f"the repository has no `{HOLD}` label, so no hold can be seen: recreate it"
    if label["createdAt"] > pr["createdAt"]:
        return f"the `{HOLD}` label is newer than this PR, so an earlier hold may be gone: the owner merges it"
    timeline = pr["timelineItems"]
    if timeline["filteredCount"] > len(timeline["nodes"]):
        return f"more than {EVENTS} label events, so the owner's could be out of view: the owner merges it"
    if any(n["name"] == HOLD for n in pr["labels"]["nodes"]):
        return f"the `{HOLD}` label is on: the owner merges it"
    owner_events = [e for e in timeline["nodes"]
                    if (e.get("label") or {}).get("name") == HOLD and actor_id(e["actor"]) == owner]
    if owner_events and owner_events[-1]["__typename"] == "LabeledEvent":
        return f"the owner's `{HOLD}` label was removed by someone else"
    return ""


def issue_problem(issue: dict, owner: object) -> str:
    n = issue["number"]
    tier = fix_issue.tier_field(issue["body"] or "")
    if not fix_issue.tier_allows_merge(tier):
        return f"#{n} asks for *{tier or 'no tier'}*, not a merge tier"
    author = actor_id(issue["author"])
    if not fix_issue.trusted(issue["authorAssociation"], author):
        return f"#{n} was opened by someone outside the repository ({issue['authorAssociation']})"
    editor = actor_id(issue["editor"])
    if editor is not None and editor not in (author, owner):
        return f"#{n} was last edited by someone other than its author or the owner, so its tier is not the author's"
    return ""


def agent_pr(repo: dict, agent_id: str) -> bool:
    pr, author = repo["pullRequest"], actor_id(repo["pullRequest"]["author"])
    if str(author) == agent_id:
        return True
    return author is not None and author == actor_id(repo["owner"]) and cloud_session(pr)


def problems(repo: dict, agent_id: str, followups=None) -> list[str]:
    """Everything that stops this PR merging; empty when it may."""
    pr, owner = repo["pullRequest"], actor_id(repo["owner"])
    if not agent_id:
        return ["LOCAL_AGENT_USER_ID is unset, so no PR can be told apart from the agent's"]
    if not agent_pr(repo, agent_id):
        return []
    found = [verdict_problem(pr["body"], pr["headRefOid"], followups), hold_problem(pr, owner, repo["holdLabel"])]
    found += [issue_problem(i, owner) for i in pr["closingIssuesReferences"]["nodes"]]
    return [p for p in found if p]


def fetch(repo_name: str, pr: int) -> dict:
    owner, name = repo_name.split("/", 1)
    out = subprocess.run(
        ["gh", "api", "graphql", "-f", f"query={QUERY}", "-F", f"owner={owner}", "-F", f"name={name}", "-F", f"pr={pr}"],
        check=True, capture_output=True, text=True, encoding="utf-8",
    ).stdout
    return json.loads(out)["data"]["repository"]


def compare(repo_name: str, base: str, head: str) -> dict:
    out = subprocess.run(["gh", "api", f"repos/{repo_name}/compare/{base}...{head}"],
                         check=True, capture_output=True, text=True, encoding="utf-8").stdout
    return json.loads(out)


def github_followups(repo_name: str, pr: dict, agent_id: str):
    author_id = str(actor_id(pr["author"]))
    cloud = author_id != agent_id

    def judge(sha: str) -> str:
        after = compare(repo_name, sha, pr["headRefOid"])
        reviewed = changed_paths(compare(repo_name, pr["baseRefOid"], sha))
        return followup_problem(sha, pr["headRefOid"], after, reviewed, author_id, cloud)
    return judge


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    check = sub.add_parser("check", help="exit 1 when an agent PR may not merge")
    check.add_argument("--pr", type=int, required=True)
    a = ap.parse_args()
    repo_name, agent_id = os.environ["GH_REPO"], os.environ.get("LOCAL_AGENT_USER_ID", "").strip()
    repo = fetch(repo_name, a.pr)
    found = problems(repo, agent_id, github_followups(repo_name, repo["pullRequest"], agent_id))
    for p in found:
        print(f"::error::{p}")
    print("contract: " + ("; ".join(found) if found else "clear"))
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
