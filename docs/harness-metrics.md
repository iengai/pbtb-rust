# Harness metrics

How well agents work under the harness ([governance.md](governance.md), `REVIEW.md`, the skills, the gate and `contract`), measured per PR from the repository's GitHub record. `scripts/ops/harness_metrics.py` computes them; the `harness-metrics` workflow posts the report every Monday as a comment on the issue *Harness metrics (weekly)*, with the per-PR CSV as the run's artifact.

```
python scripts/ops/harness_metrics.py collect --since 2026-11-01   # into .harness-metrics/
python scripts/ops/harness_metrics.py report --weeks 6 --csv prs.csv
```

## What counts

Agent PRs only, in three groups, because each is bound by different checks:

- **app**: the local agent App (`LOCAL_AGENT_USER_ID`).
- **cloud**: a Claude Code cloud session acting through the owner's account; `contract.cloud_session` decides it, so the report and the check agree. Its branch keeps the `claude/` prefix and is named `claude/<type>-<summary>` ([conventions.md](conventions.md) § Branch Naming); a cloud PR opened before that rule (before 2026-12-16) counts as compliant.
- **ci-agent**: `issue-fix`'s `fix/issue-<n>` PRs.

The owner's own PRs and dependabot's are left out. A PR belongs to the ISO week it was opened.

## The metrics

| Area | Metric | Definition | Read it as |
|------|--------|------------|------------|
| Quality | gate first-pass | the first finished `verify` run on the PR succeeded | the gate was run locally before the push |
| Quality | gate failures / PR | failed `verify` runs over the PR's life | |
| Quality | contract first-pass | the first finished `contract` run succeeded | the verdict line was right the first time |
| Quality | first draft with an Important | the Review section's tallies (not the `Review-verdict` line) sum to 1 or more Important | defects the self-review caught; unknown when the PR has no tally |
| Quality | escaped | a merged `feat`/`refactor`/`perf` PR that a `fix` PR merged within 7 days names in `Regression-of: #<n>`, or shares a non-doc file with | the file-overlap half is a proxy that also counts planned follow-ups; named regressions are the exact count |
| Process | process-compliant | the five template sections, a `GATE` line, a `Review-verdict` line and a `Lesson` line are all there | |
| Process | naming-compliant | the title follows conventions.md, and the branch too except for a cloud session | |
| Process | closes an issue | the body says `closes #<n>` | how much work enters through an issue |
| Effort | rework / PR | commits pushed after the PR opened, force pushes, failed gate runs | `review:` nit commits count too |
| Effort | owner intervened | the owner commented on, reviewed or put `hold` on an app or ci-agent PR | |
| Effort | created→merged, first commit→merged | hours, median and p90 | a session runs the gate and review before it opens the PR, so the PR's own span is short |
| Learning | REPEAT share of findings | finding lines in the Review section marked REPEAT, over all finding lines | falls when a correction moved into its layer works |
| Learning | Lesson other than none | | the slug counts under the tables show which slugs recur |

## Using it

- Compare a week with the weeks before it, and a harness change (a commit to `AGENTS.md`, `REVIEW.md`, a skill, the gate or `contract`) with the weeks after it; a single week of a few PRs says little.
- A slug that keeps coming back as REPEAT after its rule was written is a candidate for the gate or a hook (conventions.md § Knowledge placement), not for more text.
- A `fix` PR that repairs what a recent PR broke says so on its own line in **Why**: `Regression-of: #<n>`.
