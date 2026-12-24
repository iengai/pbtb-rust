# AGENTS.md — working rules for pb-runner (`runner/`)

pb-runner lives in pbtb-rust under `runner/`. The root `AGENTS.md` and its
docs govern everything repo-wide: branch, commit and PR flow (`pbtb-ship`),
the verify gate, review passes, identity, deploys. This file adds only what
is specific to the runner. Paths below are relative to `runner/`.

This file is for AI agents (Claude Code etc.) and humans continuing the work
in a fresh session with no conversation history. Everything needed to resume
lives in `docs/`; nothing lives only in chat.

## Session protocol

1. Read `docs/STATUS.md` (current state, next action), then the phase in
   `docs/PLAN.md` it points at.
2. Work the phase. Tick checkboxes in `docs/PLAN.md` as items are verified,
   not when they are written.
3. Before ending: append a dated entry to `docs/STATUS.md` (what changed, what
   was verified, exact next action), and commit. A session that leaves
   `STATUS.md` stale has not finished.
4. New facts that change a decision go into `docs/DECISIONS.md` as a new
   entry (never silently edit an old one); the new entry names the entry
   and the statement it supersedes.
5. Reply to the user in Chinese. Docs and code comments in English.

## Map of sibling repositories (local paths on the dev machine)

| Path | What | Notes |
|---|---|---|
| `E:\projects\passivbot` | passivbot **v8.1.0** checkout, branch `v8.1.0-eval` at tag `v8.1.0` (commit `7af64f3e9`) | Upstream `enarjord/passivbot`. Has 3 uncommitted Windows patches (fcntl guard). Moves by tags only, never `git pull` master. `strategy_lab/` is gitignored research. |
| `E:\projects\pb-v900` | passivbot **v9.0.0** worktree with its own venv (tag `v9.0.0`, commit `ce9c2e4e1`) | Line 9 (D27). Run its Python from inside the worktree: the `E:\projects\passivbot` root carries a v8 extension. |
| `E:\projects\pb-v712` | passivbot **v7.12.0** checkout (commit `fc6b9e016`) | Matches the live v7 ECS image. Do not force-rebuild its Rust extension. |
| `E:\projects\pbtb-rust` | Control plane (`iengai/pbtb-rust`) | Telegram bot, ECS launch, Lambda, Terraform. Routes bots to a task-def family by `config_version` major (`domain/engine.rs`, `terraform/envs/dev/terraform.tfvars` `passivbot_engines`). Container contract in `deploy/passivbot-image/`. |
| `E:\projects\rs-bybit` | third-party Bybit v5 Rust SDK (1 star, unmaintained) | Reference only for signing / WS auth shape. Do not depend on it. |

Engine crate lives at `<passivbot checkout>/passivbot-rust/` in each line.
Every line (7, 8, 9) exposes `compute_ideal_orders_json` and `orchestrator::OrchestratorInput`;
line 9 also exposes the wrapper's input checks as `orchestrator_input::validate` (D27).

## Hard rules

- **Never** put trading API keys on the dev machine or in this repo. The only
  local key is the read-only abot key in `E:\projects\passivbot\api-keys.json`
  (entry `415196485`); S3 per-bot keys and config-embedded keys are
  IP-whitelisted trading keys and must not be used locally.
- **Never** deploy, restart, or stop live bots, apply Terraform, upload to the
  config S3 bucket, or start CodeBuild without an explicit instruction in the
  current session.
- **Never** modify strategy logic in `passivbot_rust`. Two kinds of engine
  change are allowed, on branch `pb-runner/rlib-<tag>` of the
  `iengai/passivbot` fork: build plumbing (make it usable as an rlib), and
  in-memory storage that keeps every evaluation output bit-identical. A
  storage patch is temporary: its DECISIONS entry names the upstream issue
  that retires it.
- Pin, do not track: passivbot by tag, ccxt Rust port by commit. Upgrades
  follow the procedure in `docs/PLAN.md` ("Upgrade procedure").
- AWS: `AWS_PROFILE=dev`; in Git Bash set `MSYS_NO_PATHCONV=1` for `aws logs`.
- `runner/` is its own Cargo workspace, not a member of the root crate: its
  `Cargo.lock` follows the engine tag's lock, it never enables
  `serde_json/float_roundtrip` (D8) while the root does, and it pins its own
  toolchain (`rust-toolchain.toml`). Run cargo from `runner/`. Never add it to
  a root `[workspace]`: feature unification would put `float_roundtrip` into
  the runner's tests.
- arm64 images: the root `runner-image` workflow (manual, from `main`); see
  `terraform/envs/dev/RUNBOOK.md` "pb-runner runtime".
- Long-running commands: the Bash tool caps background jobs at 10 min; launch
  longer jobs detached (`powershell Start-Process bash.exe <script>`).

## Quality gates

The root verify gate (`bash .github/scripts/gate.sh`) runs the runner's
gates whenever a branch touches `runner/`: fmt, clippy `-D warnings`, tests,
and `pb-diffcheck` over every committed recording set (0 failures).
