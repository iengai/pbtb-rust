## Why

If this started from an issue: `closes #<n>` (the merge closes it; `refs #<n>` when it only touches one).

A fix for what a recent PR broke names it on its own line: `Regression-of: #<n>` (docs/harness-metrics.md counts these).

## What

## Verification

Paste the `GATE …` lines from `bash .github/scripts/gate.sh`.

## Review

The tally line from each reviewer run (`pr-reviewer`; `comment-reviewer` / `architecture-reviewer` when the diff called for them), then one line per finding in `REVIEW.md`'s shape with `taken` or `overruled` at the end. Policy: `REVIEW.md`.

With no Important open, the verdict line for the head commit (the `contract` check reads it): `Review-verdict: pass @ <sha7> — pr-reviewer <tally>[, <reviewer> <tally>]`.

## Rollout

Only if the deployed shape changes: the order and the window (see the `pbtb-deploy` skill).

## Knowledge

- [ ] `AGENTS.md`, the `docs/` leaf for this area, and any skill this change makes stale are updated, or nothing described the old behaviour.
- `[cat:<slug>] Lesson: <what would have made this PR shorter or safer, one line>` — or `none`.
