"""harness_metrics reads the PR record the way docs/harness-metrics.md defines each metric.

    python -m unittest scripts/ops/tests/test_harness_metrics.py
"""
from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import harness_metrics as hm  # noqa: E402

OWNER, APP = 1, 4242

BODY = """## Why

closes #12

## What

x

## Verification

GATE fmt: ok

## Review

pr-reviewer: 2 important, 1 nit, 0 pre-existing
- [cat:row-shape] Important src/a.rs:1 — wrong projection — taken
- [Nit · stale-doc · REPEAT] doc drifted — taken
comment-reviewer: 0 important

Review-verdict: pass @ abcdef1 — pr-reviewer 0 important, 1 nit, 0 pre-existing

## Knowledge

- `[cat:scope] Lesson: split the PR earlier`
"""


def record(number=1, user_id=APP, login="agent[bot]", kind="Bot", ref="feat/x", body=BODY,
           title="feat: x", created="2026-12-07T00:00:00Z", merged="2026-12-07T01:00:00Z",
           commits=(("2026-12-06T23:00:00Z", "feat: x"),), timeline=(), files=("src/a.rs",)) -> dict:
    return {"pr": {"number": number, "user": {"id": user_id, "login": login, "type": kind},
                   "head": {"ref": ref}, "body": body, "title": title, "state": "closed",
                   "created_at": created, "merged_at": merged, "closed_at": merged, "updated_at": created},
            "commits": [{"commit": {"message": m, "author": {"date": d}, "committer": {"date": d}}} for d, m in commits],
            "timeline": list(timeline), "files": list(files)}


def run(number, conclusion, at, ref="feat/x"):
    return {"pull_requests": [{"number": number}], "head_branch": ref, "created_at": at, "conclusion": conclusion}


def row(d, runs=None, agent=str(APP)):
    return hm.pr_row(d, runs or {}, OWNER, agent)


class ActorTest(unittest.TestCase):
    def test_the_app_by_id(self):
        self.assertEqual(row(record())["actor"], "app")

    def test_any_bot_counts_as_the_app_when_the_id_is_unset(self):
        self.assertEqual(row(record(user_id=77), agent="")["actor"], "app")

    def test_a_cloud_session_through_the_owners_account(self):
        self.assertEqual(row(record(user_id=OWNER, login="o", kind="User", ref="claude/t"))["actor"], "cloud")

    def test_the_owners_own_pr_is_not_counted(self):
        self.assertIsNone(row(record(user_id=OWNER, login="o", kind="User", body="hand-made")))

    def test_the_fix_agent(self):
        d = record(user_id=5, login="github-actions[bot]", ref="fix/issue-9")
        self.assertEqual(row(d)["actor"], "ci-agent")

    def test_dependabot_is_not_counted(self):
        self.assertIsNone(row(record(user_id=6, login="dependabot[bot]"), agent=""))


class BodyTest(unittest.TestCase):
    def test_the_template_lines(self):
        r = row(record())
        self.assertTrue(r["sections"] and r["gate_lines"] and r["verdict"] and r["lesson"] and r["closes_issue"])
        self.assertEqual((r["lesson_slug"], r["lesson_none"]), ("scope", False))

    def test_tallies_count_but_the_verdict_line_does_not(self):
        self.assertEqual(row(record())["important"], 2)

    def test_findings_and_repeats(self):
        r = row(record())
        self.assertEqual((r["findings"], r["repeats"], r["repeat_slugs"]), (2, 1, "stale-doc"))

    def test_no_tally_is_unknown_not_zero(self):
        self.assertIsNone(row(record(body="## Review\n\nlooked fine"))["important"])

    def test_a_lesson_of_none(self):
        self.assertTrue(row(record(body="- `[cat:other] Lesson: none`"))["lesson_none"])

    def test_a_cloud_branch_before_the_rule_is_not_a_naming_fault(self):
        r = row(record(user_id=OWNER, login="o", kind="User", ref="claude/project-thread-x1"))
        self.assertTrue(r["branch_ok"])

    def test_a_cloud_branch_after_the_rule_names_its_change(self):
        cloud = dict(user_id=OWNER, login="o", kind="User", created="2026-12-16T09:00:00Z")
        self.assertTrue(row(record(ref="claude/fix-rate-limit", **cloud))["branch_ok"])
        self.assertFalse(row(record(ref="claude/project-thread-x1", **cloud))["branch_ok"])


class RunsTest(unittest.TestCase):
    def test_gate_first_pass_and_failures(self):
        runs = {"verify.yml": [run(1, "success", "2026-12-07T00:30:00Z"), run(1, "failure", "2026-12-07T00:10:00Z"),
                               run(2, "failure", "2026-12-07T00:05:00Z", ref="other")]}
        r = row(record(), runs)
        self.assertEqual((r["gate_runs"], r["gate_failures"], r["gate_first_pass"]), (2, 1, False))

    def test_no_run_is_unknown(self):
        self.assertIsNone(row(record())["gate_first_pass"])

    def test_rework_counts_commits_after_open_and_force_pushes(self):
        d = record(commits=(("2026-12-06T23:00:00Z", "feat: x"), ("2026-12-07T00:30:00Z", "review: nit")),
                   timeline=[{"event": "head_ref_force_pushed"}])
        r = row(d)
        self.assertEqual((r["commits_after_open"], r["force_pushes"], r["rework"]), (1, 1, 2))

    def test_an_owner_comment_on_an_app_pr_is_an_intervention(self):
        d = record(timeline=[{"event": "commented", "actor": {"id": OWNER}}])
        self.assertTrue(row(d)["owner_intervened"])


class FollowupTest(unittest.TestCase):
    def rows(self, fix_body="", fix_files=("src/a.rs",), merged="2026-12-09T00:00:00Z"):
        feat = row(record(number=1))
        fix = row(record(number=2, title="fix: y", body=fix_body, files=fix_files,
                         created="2026-12-08T00:00:00Z", merged=merged))
        hm.mark_followups([feat, fix])
        return feat

    def test_a_fix_on_the_same_file_within_a_week(self):
        self.assertTrue(self.rows()["followed_by_fix"])

    def test_a_fix_after_a_week_does_not_count(self):
        self.assertFalse(self.rows(merged="2026-12-20T00:00:00Z")["followed_by_fix"])

    def test_a_named_regression(self):
        feat = self.rows(fix_body="## Why\n\nRegression-of: #1\n", fix_files=("src/b.rs",))
        self.assertTrue(feat["regressed"] and feat["followed_by_fix"])


class ReportTest(unittest.TestCase):
    def test_the_report_renders_a_column_per_week(self):
        rows = [row(record(number=1)), row(record(number=2, created="2026-12-01T00:00:00Z"))]
        hm.mark_followups(rows)
        out = hm.report(rows, {"collected_at": "2026-12-08T00:00:00Z", "repo": "o/r"}, 2)
        self.assertIn("| metric | 2026-W49 |", out)
        self.assertIn("| PRs | 2 |", out)


if __name__ == "__main__":
    unittest.main()
