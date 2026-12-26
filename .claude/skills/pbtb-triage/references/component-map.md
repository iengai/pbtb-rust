# Component map (dev, account 025418542265, ap-northeast-1, `AWS_PROFILE=dev`)

Read the row for the component involved. Every "quirk" here has already cost a
debugging session; they are not hypothetical. How a component is rolled out
lives elsewhere: the `pbtb-deploy` skill for the order and the commands,
`docs/deployment/` for the why; the "Deployed by" column only names the path.

| Component | Runs where | Deployed by | Logs / evidence | Drift to check | Quirks |
|---|---|---|---|---|---|
| **telebot** (Telegram control plane) | systemd docker service `telebot` on the **NAT/EC2 host** (`tag:Name=nat-instance`). **Not in ECS** — no ECS service/task-def exists for it. | `telebot-build` then `telebot-deploy` (docs/deployment/telebot.md) | `pbtb_ops.py telebot-logs --app` (docker logs over SSM) for the application; without `--app` it reads journald, which holds only the wrapper: docker login, image pull, `Starting Telegram bot...`. A `ref: xxxxxxxx` in Telegram is the redaction id logged next to the real error (`interface/telegram/redaction.rs`). | Running image digest vs ECR `:latest`; `telebot.env` has `APP__ECS__TD_PASSIVBOT_BY_ENGINE` and it matches the latest task-def revisions (`deploy-audit` does both). | Any row kept beside the bots in a `user_id#…` partition needs a `<kind>#` sort key (docs/data-model.md, "Row shapes and the readers"); a binary built before `is_bot_row` fails the whole tenant list on a shape it was not taught, so deploy before writing a new one. |
| **telebot-webhook** (the same bot, pushed to) | Lambda outside the VPC behind a Function URL Telegram calls. Serves the bot when the webhook is set; the container above is then disabled. | `lambda-deploy -f target=telebot-webhook`; scoped `terraform` for env/IAM (docs/deployment/telebot.md) | `pbtb_ops.py lambda-logs telebot-webhook`; `telegram-webhook status` shows who serves, the queue and the last delivery error | `engine-table-check` | A polling container deletes the webhook when it starts, so starting `telebot` on the host by hand takes the bot away from the function. An update is claimed before it is carried out: one cut off by a crash is dropped, not repeated. |
| **passivbot bots** | ECS tasks on `scalable-cluster-dev-cluster`, one per bot, **task-def family per engine line**: `…-passivbot` (v7), `…-passivbot-v8` (v8). Launched by telebot Run and by the restart lambda via `RunTask` with `USER_ID`/`BOT_ID` overrides; a Restart is a `StopTask` with reason `restart requested` that the lambda relaunches. | Task-defs by scoped `terraform`, images by CodeBuild (`pbtb-deploy`) | Container logs: `/ecs/scalable-cluster-dev/passivbot` (v7) / `…/passivbot-v8` (v8), stream `passivbot/passivbot-container/<task-id>`. Memory: pb-runner's 60 s `heartbeat` line, `mem_mb` (cgroup usage minus inactive file cache), in the task's own log stream — `bot-status --memory`. Container Insights is **off** on the cluster, so Python tasks have **no** memory figure. | Task revision vs latest; **usage vs the latest revision's hard limit**; config `config_version` vs the family it runs on. | The ECS container host is **not SSM-managed** (`docker stats` impossible). A task keeps running on a deregistered/older revision until restarted — the limit change only bites at restart. |
| **restart lambda** `task-state-change-handler` | Lambda, triggered by ECS task state-change events. Reads bot desired state (DynamoDB), the bot's config (S3, for the engine line), relaunches enabled bots stopped by OOM, by a line 9 plan-stall exit 31 (with a Telegram notice) or by a Restart (`stoppedReason` starts with `restart requested`) behind a CAS start lock. | `lambda-deploy` for code, scoped `terraform` for env/IAM (docs/deployment/lambda.md) | `/aws/lambda/scalable-cluster-dev-task-state-change-handler` (`pbtb_ops.py lambda-logs task-state`). `smoke-lambda task-state` invokes with an ignored event: 200 + no FunctionError proves the binary cold-starts and parses its env. | `CodeSha256` vs the last green `lambda-deploy`; env keys vs what the binary version expects (`deploy-audit`). | **Env and binary are coupled**: a terraform apply that changes env shape must be followed by `lambda-deploy` immediately (and vice-versa); in the window the old binary fails at config load and OOM restarts silently stop (a Restart then leaves the bot Enabled · Stopped). Mitigation pattern: temporarily add the old key back with `update-function-configuration`, then let terraform remove it. |
| **collector lambda** `daily-pnl-snapshot` | Lambda in VPC (egress via NAT EIP — Bybit keys are IP-whitelisted), EventBridge cron 01:00 UTC; on the same function, the monthly raw archive (03:00 UTC on the 2nd, input `detail.job = "raw-archive"`) and the real accounts' trade list, balance and positions (every 5 minutes, `detail.job = "live-fills"`, log `live trades refreshed`). | `daily-pnl-snapshot-deploy` (`pbtb-deploy`) | `/aws/lambda/scalable-cluster-dev-daily-pnl-snapshot`. Real run needs a `Scheduled Event` payload; anything else hits the guard and returns. | Chart files in `s3://scalable-cluster-dev-return-charts/charts/` refreshed today? `_state/` present per exchange bot (a paper bot has none: its curve is rebuilt from its paper records in the config bucket each run, so its failures are S3 read/parse errors, never Bybit)? `public/index.json` refreshed, one `public/bots/<id>.json` per showcase bot? After the 2nd: last month's `s3://scalable-cluster-dev-exchange-archive/<user_id>/<bot_id>/bybit/{transaction-log,executions}/<YYYY-MM>.jsonl` per Bybit bot; a `raw archive finished` log with `pending > 0` needs another invoke with the rule's input. | Bybit calls only work from the NAT EIP — a local probe returns `retCode 10010 Unmatched IP`; that is expected, not a key problem. Hyperliquid reads have no IP whitelist: public `POST https://api.hyperliquid.xyz/info` queries keyed by the account address, so a local probe works (take only `wallet_address` from `api-keys.json`, never print the file). A Hyperliquid bot is still skipped (`no api keys stored; skipping`) unless its `api-keys.json` holds both `wallet_address` and `private_key`. |
| **candle collector lambda** `hl-candle-collector` | Lambda **outside** the VPC (the candle query is public; no NAT), EventBridge cron 00:15 UTC. Stores each complete UTC day of Hyperliquid 1m candles still in the 5000-candle reach (~3.5 days) for every coin a `predefined/` Hyperliquid template approves. | `lambda-deploy -f target=hl-candle-collector` for code, scoped `terraform` (`terraform/envs/dev/hl-candles.tf`) for env/IAM | `/aws/lambda/scalable-cluster-dev-hl-candle-collector` (`pbtb_ops.py lambda-logs hl-candles`). A real run needs a `Scheduled Event` payload; anything else hits the guard and returns. An `ERROR` "gap is permanent" names a day that fell out of reach before it was stored. | Yesterday's `s3://scalable-cluster-dev-market-data/hyperliquid/1m/<COIN>/<YYYY-MM-DD>.json` present per coin? | A day missed for more than ~3 days cannot be refetched: Hyperliquid no longer serves it. The lab reads the bucket through `scripts/hl_candles_pull.py`. |
| **web console (site)** | GitHub Pages, source = **GitHub Actions** (`pages-publish.yml`, on push to main touching `site/`, and dispatch). Code and committed template backtests; the showcase (`/p`, `/p/bots/:id`, the live runs on `/configs/:name`) is fetched at run time from the showcase CDN over the chart bucket's `public/` prefix (docs/data-model.md); a tenant's own curves reach the browser through `GET /api/v1/bots/{id}/returns` and `GET /api/v1/overview` after sign-in. | `pages-publish` (`pbtb-deploy`) | Workflow run logs; `curl https://iengai.github.io/pbtb-rust/templates/index.json`, `curl -sI https://d1rxu490g9jchv.cloudfront.net/index.json` for the showcase, `…/templates/audience.json` for the published templates (a retire the public catalogue does not show: the overlay's `published` still names it). | Pages `build_type` must be `workflow`. The workflow has no AWS access; the CDN reads the bucket through its origin access control alone (`showcase-cdn.tf`). | The old `gh-pages` branch is unused; pushing to it changes nothing. A stale *curve* is the collector, not the site. |
| **CI (GitHub Actions)** | `telebot-build` (push), `telebot-deploy`, `lambda-deploy` (restart lambda, mcp-http, candle collector), `daily-pnl-snapshot-deploy`, `pages-publish`, `incident-intake`, `incident-diagnose`, `issue-fix` (dispatch/schedule/issue label). | — | `gh run view <id> --log \| grep …`. OIDC roles per workflow; env-scoped jobs need `environment:<name>` in the role trust. | Secrets present (`gh secret list`); a `workflow_dispatch` workflow must exist on **main** to be dispatchable at all (404 otherwise). | A session dispatches as the local agent App (docs/agents.md § Local agents); when a dispatch fails to authenticate, `python scripts/ops/agent_identity.py status` names the check that does not hold. Builds use `rust:1.98-bookworm` (no symbol above GLIBC_2.34, exactly AL2023's glibc); the builder installs only `ca-certificates` — everything is rustls, do not re-add libssl-dev (its security-suite pool file 404s from GitHub's CDN edge). |
| **CodeBuild** `pbtb-passivbot-image-builder` | arm64 fleet, builds `deploy/passivbot-image-v<major>/Dockerfile.ecs` when that directory exists for the tag's major, else `deploy/passivbot-image/`. The v9 image exits 23 when `pbtb_prepare.py` fails and logs `PAPER bot` for a paper bot (simulated account in `<uid>/<bot_id>/paper_state.json`) and `bybit DEMO TRADING key` for a demo-routed bot. It restarts passivbot inside the task daily at `PBTB_DAILY_RESTART_UTC` (default 22:00 UTC; log `daily restart: ...`). | `scripts/build_passivbot_image.py` | `pbtb_ops.py codebuild-log <build-id>` — the CLI's JSON for this log is often corrupt; the script salvages it. | — | The slim runtime stage has **no compiler**: any Python dep without an aarch64 wheel must be wheel-built in stage 1 (`pip wheel -r requirements-live.txt`). |
| **DynamoDB** `scalable-cluster-dev-bots` | single table: `pk=user_id#<uid>`, `sk=<bot_id>` (bot), `ecs_task_metadata#<bot_id>` (runtime/lock), `config_switch#<bot_id>#<ts>` (timeline). | terraform | `bot-status` renders all three per bot. | — | Condition-expression/CAS changes are only validated against **dynamodb-local** (`cargo test --test botrepository_test` in the dev container); in-memory mocks pass silently. |
| **Bot configs** | `s3://scalable-cluster-dev-bot-configs/<uid>/<bot_id>/<bot_id>.json` (+ `api-keys.json`); templates under `predefined/<id>.json`, opaque ids like `tpl-bzwt9jn2` named by `pbtb.title` (docs/config-transfer.md); an old name in a stored config resolves via `scripts/template_naming.py`. | telebot Choose-config (`ApplyTemplateUseCase`) | `bot-status` shows `config_version`, template, engine line. S3 versioning holds history. | Engine line = top-level `engine` object ⇒ `pbtb<major>`; else `config_version` major; absent → shape (`bot.<side>.risk` ⇒ v8); unparseable → Run refused. | Choosing a config does **not** restart the bot; it takes effect on the next Run, Restart or auto-restart. |

## Error intake (Sentry) and automatic diagnosis

Every binary above reports its `tracing::error!` events to Sentry (org `pbtb`,
project `pbtb-rust`, region `https://de.sentry.io`) when `APP__SENTRY__DSN` is
set; `WARN`/`INFO` lines ride along as breadcrumbs. An event carries the tags
`component` (the binary), `ref_id` (the same id Telegram shows), `release`
(`pbtb-rust@<crate version>`) and `environment`. The `incident-intake`
workflow files one Incident issue per unresolved Sentry issue (labels
`incident` + `source:agent`, body marker `<!-- sentry:<id> -->`), so an issue
with that marker started life in Sentry: open the permalink in the Symptom
block for the full event and its breadcrumbs before reaching for the log
groups. Sentry is the grouped view, not the primary evidence; the log line
with the unredacted chain is still where the component's "Logs / evidence"
column points. `python scripts/ops/sentry_issues.py list` prints what is
unresolved (needs `SENTRY_AUTH_TOKEN`).

The `incident-diagnose` workflow runs this skill's loop as Claude Code
headless (DeepSeek's `deepseek-flash` behind its Anthropic-compatible
endpoint), read-only by its hook, and posts a "🤖 Diagnosis" comment on the
issue. What it can see is the `gh-diagnose` IAM role: `bot-status` (rows
without keys), `deploy-audit` (the NAT host shows as *not probed*: no SSM),
`lambda-logs`, the Sentry event, the checkout. Treat its comment as a first pass with
evidence to re-run, not as the finding; it cannot see the telebot host and
it never runs a trading action. Re-run by hand:
`gh workflow run incident-diagnose.yml -f issue_number=<n>`.

The `issue-fix` workflow (`scripts/ops/fix_issue.py`) is the next tier:
labelling an issue `agent:fix` whose autonomy field grants a PR runs Claude
Code headless (DeepSeek's `deepseek-flash` behind its Anthropic-compatible
endpoint) to write a failing test, fix it, run the gate and open
`fix/issue-<n>` as a PR with `closes #<n>`; it has no AWS credentials, the model
runs in a job with a read-only token, and the script's hook keeps it from
workflows, terraform, hooks, `.git`, `.cargo` and the scripts behind these
workflows. The job's "Harness trail" step prints the commands the hook saw. A run that
ends without a PR says why in a comment on the issue (no red test seen,
gate red, human-owned path) and shows red in Actions. Re-run:
`gh workflow run issue-fix.yml -f issue_number=<n>` (`-f dry_run=true`
prints the PR in the log instead).

## Tooling quirks (Windows host)

- Prefix AWS CLI calls that take `/aws/...` or `/scalable-cluster/...` paths with
  `MSYS_NO_PATHCONV=1` in Git Bash, or call from Python (`pbtb_ops.py` does).
- The AWS CLI is Python on a cp932 console: run it with `PYTHONUTF8=1`
  (`pbtb_ops.py` does) or it dies mid-output on logs with box-drawing or emoji
  characters and what reaches you looks like corrupt JSON.
- Bash-tool quirks (heredocs, `set -e`, console encoding) are in
  `.claude/CLAUDE.md`, which every Claude Code session loads.
- Docker Desktop drops out intermittently; the dev container `app-node` (and
  `dynamodb-local`) come back with it. Host `cargo` works for check/clippy/test as
  an early signal; `rust-toolchain.toml` pins host and container to one version.
