# Symptom playbooks

Each playbook is the shortest path from the symptom to a confirmed cause. Run the
commands; do not paraphrase them from memory.

## telegram-ref

Telegram replied `❌ Something went wrong while <action>. (ref: 8-hex)`.

1. `python scripts/ops/pbtb_ops.py telebot-logs --grep <ref> --since 2h`
   → the unredacted `ERROR … ref_id="<ref>"` line and its source chain.
2. Classify the logged error:
   - `corrupt persisted record: bot row … did not parse` → a row type the running
     binary does not know. Check `deploy-audit` for a stale telebot, and whether
     anyone wrote new row kinds (`config_switch#`, …) recently. Fix = deploy the
     binary that skips them (`telebot-deploy`), not deleting rows.
   - `DynamoDB … AccessDenied` / `ValidationException` → IAM or a condition
     expression; reproduce with `cargo test --test botrepository_test` against
     dynamodb-local before touching prod.
   - `ecs run_task failed` → see **bot-not-running**.
3. `telebot-logs --env-dump` shows the non-secret env the host actually runs
   with; compare with what the binary version expects (`APP__ECS__TD_PASSIVBOT_BY_ENGINE`
   since #34).

## telegram-no-reply

The bot answers nothing, or answers some presses and not others. Three of the
four boundaries involved are outside this codebase, so work outward from the
client rather than starting at the server.

1. **Was the message ever delivered?** A 🕐 beside the user's message in their
   screenshot means their Telegram *client* never got it to the server: no
   update exists, the bot cannot have seen it, and nothing arrives later — which
   is why this failure produces no backlog. Only ✓✓ messages are the bot's
   responsibility. Ask which icon the unanswered ones carry **before** opening
   anything server-side.
2. **Who serves the bot?** `pbtb_ops.py telegram-webhook status`. A webhook URL
   means the `telebot-webhook` lambda: read the pending count and last delivery
   error it prints, then `lambda-logs telebot-webhook` for step 4's INFO lines
   (a 401 there is a secret mismatch: `lambda-deploy` target=telebot-webhook so
   the function rereads it, then `telegram-webhook on`).
   Skip step 3. No URL and a disabled unit means nobody serves it: `on` or `off`.
3. **Is the container still polling?** Measure the socket, not the log:
   ```
   PID=$(docker inspect -f '{{.State.Pid}}' telebot)
   nsenter -t $PID -n ss -tani | grep -A1 149.154
   ```
   A healthy 10s cycle adds exactly ~131 to `bytes_sent` and ~325 to
   `bytes_received` every 10 seconds; a larger receive means a real update
   arrived. **Never infer polling from `409 TerminatedByOtherGetUpdates`** — a
   host-side `getUpdates` against a provably healthy bot produced zero conflicts
   in three tries, so its absence proves nothing, and its presence is often your
   own probe's doing. `getUpdates?offset=-1` is not a read: it acknowledges
   and drops every update queued before it; to peek without consuming, omit
   the offset (`limit=3&timeout=0`). `getWebhookInfo.pending_update_count`
   stays 0 for a long-polling bot and says nothing about who is consuming.
4. **Did an update reach a handler?** `pbtb_ops.py telebot-logs --app` (docker
   logs) — application logs are NOT in journald, which is what the command
   reads without `--app`, so that view looks convincingly empty. Every received
   update is one INFO line from
   the `middlewares::install` inspector; compare that count against the number
   of ✓✓ messages the user sent.
5. **Did a handler wedge?** `with_deadline` logs
   `handler <name> exceeded 30s and was abandoned`. teloxide processes one
   chat's updates strictly in order, so a single stuck handler silences the
   whole bot and looks exactly like a dead process.
6. Only now suspect the deployment: `deploy-audit`, the image tag, the env.

## bot-not-running

1. `python scripts/ops/pbtb_ops.py bot-status <bot_id> --memory` — read
   `enabled`, `runtime`, whether a task exists, its family/revision, and ATTENTION.
2. No task but `runtime=starting` and `enabled=true`: the launch is in flight or
   the lock is stale. Check `telebot-logs --grep <bot_id>` for the Run and
   `lambda-logs task-state --pattern <bot_id>`.
3. Task exists but keeps stopping: read the container log of the LAST stopped
   task (`aws ecs list-tasks --desired-status STOPPED --family <family>` → stream
   `passivbot/passivbot-container/<task-id>` in the family's log group). Exit 137
   with a non-UserInitiated stop code is OOM → compare `bot-status --memory`
   against the family's limit (rs tasks only; a Python task has no memory
   figure, so judge it by the exit code and the stop reason alone).
4. Run was refused with a `⚠️` message naming an engine line: that is the
   routing gate working — the config's `engine` object or `config_version` targets a line with no
   registered image. Either the template is wrong or `passivbot_engines` needs the
   line (see pbtb-deploy "Adding an engine line"). A paper bot on a line before
   9 needs the line's `rs-paper` entry and runtime `rs`.

## no-auto-restart

A bot OOM-stopped and nothing relaunched it; or Restart was tapped and the bot
sits Enabled · Stopped (or `🛑 Stopping` for ten minutes).

1. `python scripts/ops/pbtb_ops.py lambda-logs task-state --since 2h --pattern "?ERROR ?Failed ?panic"`.
2. `Failed to load configs` / missing field → **env/binary skew** (see the lambda
   row in the component map). Mitigate by restoring the key the old binary needs
   (`update-function-configuration` with the FULL variable map), then deploy the
   right binary, then `terraform apply -target=module.lambda_task_state_change_handler -target=module.lambda_mcp_http -target=module.lambda_telebot_webhook -target=aws_ssm_parameter.telebot_base_env`
   to drop the key.
3. `SkippedNotEnabled` → the user turned the bot off; correct behaviour.
4. `SkippedSuperseded` → the row has moved past the stopped task: a duplicate or
   late STOPPED (correct behaviour), or the task of a launch whose id was not
   attached yet. In the second case `bot-status <id>` shows `runtime=starting`
   with no live task: a Run reclaims it once the claim is 600 s old. A
   `runtime=running` row whose task ECS no longer knows needs a Stop or Restart
   (the Run answers AlreadyRunning); the rule and its cost are in
   docs/architecture.md § Stale-lock reclaim.
5. `SkippedNotRestartable` after a Restart → the STOPPED line above it shows the
   `stoppedReason`; `restart requested` there with this outcome means the
   Lambda predates the rule (`deploy-audit`, then `lambda-deploy`). Any other
   reason is a stop something else issued (an operator's console stop, the
   Lambda's own fail-safe), which is final by design.
6. Nothing logged at all → check the EventBridge rule still targets the function
   and the function has the ECS `RunTask` + `iam:PassRole` policy. A row stuck
   `stopping` with no STOPPED line is a lost event: Run works again after 600 s.
7. `python scripts/ops/pbtb_ops.py smoke-lambda task-state` must return 200.

## ci-red

1. `gh run view <run-id> -R iengai/pbtb-rust --log | grep -E "##\[error\]|error:|E: |404" | tail`.
2. A Debian `404 Not Found` on a `.deb` from `deb.debian.org`: `curl -sI <that URL>`
   from THIS machine. If it is 200 here, the runner's CDN edge has a stale
   negative cache — retrying rarely helps; remove the dependency on that package
   instead (the builder needs only `ca-certificates`).
3. `Could not assume role with OIDC` → the role trust `sub` does not match: jobs
   with `environment:` present `repo:<repo>:environment:<name>`, others
   `repo:<repo>:ref:refs/heads/<branch>`. Fix the trust in terraform, apply the
   role only (`-target=aws_iam_role.<name>`).
4. `workflow … not found on the default branch` → `workflow_dispatch` needs the
   file on main; merge first.
5. CodeBuild: `python scripts/ops/pbtb_ops.py codebuild-log <build-id>`; look at the
   FAILED phase message first, then the tail. `gcc is not installed` in the
   runtime stage → a dependency without an aarch64 wheel; wheel-build it in stage 1.

## deployed-behind-main

A merge deploys nothing here: `lambda-deploy`, `daily-pnl-snapshot-deploy` and
`telebot-deploy` are `workflow_dispatch`, and a lambda's env comes from a
scoped `terraform apply`. Before reading code:

1. `python scripts/ops/pbtb_ops.py deploy-audit` → each lambda's `sha=` and
   `modified=` against the merge time of the commit in question; a modified
   time before the merge is the whole cause (#82).
2. `gh run list --workflow=lambda-deploy.yml --limit 3` (and the other two)
   → whether anyone dispatched the rollout at all.
3. If the change was an env key: `aws lambda get-function-configuration
   --function-name <fn> --query Environment` → whether the apply ran; the
   rollout order and its window are the `pbtb-deploy` skill's.

## site-stale

1. A stale *curve* is the collector, not the site: `lambda-logs daily-pnl --since 1d`
   and `aws s3 ls s3://scalable-cluster-dev-return-charts/charts/<user_id>/` timestamps.
   The API reads that object as-is (`GET /api/v1/bots/{id}/returns`), so a 404 there, or a
   `returns` of `null` in `GET /api/v1/overview`, means the collector never wrote the bot.
2. A stale *page*: `gh run list -R iengai/pbtb-rust --workflow=pages-publish.yml --limit 3`;
   `gh api repos/iengai/pbtb-rust/pages --jq .build_type` must be `workflow`.
3. A stale *showcase* (`/p`, `/p/bots/:id`, the live runs on `/configs/:name`): the pages read it from the
   showcase CDN, `curl -sI https://d1rxu490g9jchv.cloudfront.net/index.json` (`Last-Modified`, `Cache-Control: public, max-age=30`).
   `aws s3 ls s3://scalable-cluster-dev-return-charts/public/ --recursive` timestamps: a switch rewrites its bot's file
   and `index.json` at once, the collector all of them at 01:00 UTC (docs/data-model.md, S3 (return curves)). A switch
   answering `published: false` for a shown bot means it has no `showcase/bots/<id>.json` yet: no collected curve.

## engine-routing

1. `bot-status <bot_id>` — compare `cfg-engine` (what the config targets) with the
   task-def family the task runs on. A mismatch is normal between choosing a config
   and the next Stop/Run; it is a bug only if a *fresh* launch landed on the wrong
   family.
2. `deploy-audit` — the engine table in each launcher lambda (task-state, mcp-http)
   and on the telebot host must all match the latest revisions; a stale table launches an old revision.
3. Confirm the config itself: `aws s3 cp s3://scalable-cluster-dev-bot-configs/<uid>/<bot>/<bot>.json - | head -c 400`
   → a top-level `engine` object routes to `pbtb<major>`; else `config_version`. No stamp is legal (legacy) and routes by shape.
