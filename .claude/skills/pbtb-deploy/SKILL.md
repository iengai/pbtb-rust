---
name: pbtb-deploy
description: Roll a change out in the right order: the restart or collector lambda, passivbot task definitions / engine lines, passivbot images, the site. Use on deploy / apply / rollout, when a merged change touches terraform, a workflow, an env variable or a Dockerfile, or adds an engine line.
---

# pbtb deploy

The RUNBOOK (`terraform/envs/dev/RUNBOOK.md`) is the source of truth for
*why*; this skill is the executable order. Before and after every rollout run
`python scripts/ops/pbtb_ops.py deploy-audit` — its `findings` list is the
definition of "in sync".

## Which mechanism for which component

| Component | Mechanism | Account / tool |
|---|---|---|
| restart lambda code | `gh workflow run lambda-deploy.yml --ref main` | local agent App |
| collector lambda code | `gh workflow run daily-pnl-snapshot-deploy.yml --ref main` | local agent App |
| candle collector lambda code | `gh workflow run lambda-deploy.yml --ref main -f target=hl-candle-collector` | local agent App |
| lambda env / IAM, task definitions | `terraform -chdir=terraform/envs/dev apply -target=… -auto-approve` — **always scoped**; a blanket apply reaches the NAT instance, whose replacement blackholes all trading egress (AGENTS.md invariant) | the owner, `AWS_PROFILE=dev` |
| passivbot image | `python scripts/build_passivbot_image.py --tag vX.Y.Z-arm64 --no-wait`, then `pbtb_ops.py codebuild-log <build-id>` | dev profile; source at `E:/projects/passivbot` checked out at that tag |
| mcp-http lambda code | `gh workflow run lambda-deploy.yml --ref main -f target=mcp-http` | local agent App |
| web console (site) | `gh workflow run pages-publish.yml --ref main` (also on every push to main touching `site/`; the showcase is not in the build, the pages read it from the showcase CDN, so a switch or a collector run needs no publish) | local agent App |

## The coupling rule (read twice)

A session deploys a binary only when nothing it ships waits on an apply: if
the merged change, or any undeployed commit on main for that binary, changes
`terraform/` or the `APP__*` keys a binary reads, the session deploys nothing
coupled to it and hands the whole order below to the owner in the PR's
Rollout section; the apply is the owner's.

Every launcher holds its own copy of the passivbot task-definition table, baked at
`terraform apply`: **target all of them in the apply that changes a line.**

When a change alters the *shape* of the env a binary reads (a renamed or new
`APP__*` key), the old binary with the new env — or the new binary with the old
env — fails at config load. Sequence such changes back-to-back, and know the
window: between the apply and `lambda-deploy`, OOM auto-restarts silently stop
and a Restart leaves its bot Enabled · Stopped.

```
merge → scoped terraform apply → lambda-deploy
```

A new optional attribute on the bot row is erased by any deployed binary that
saves the whole row (`BotRepository::save` is a `PutItem` of the fields that
binary knows). Every binary whose use cases call it (grep `bots.save(` under
`src/usecase/` and follow the use case to its composition root; today
`-f target=mcp-http`) ships before the attribute's first write.

A new *value* of an attribute every reader parses (an `Exchange` variant, a
`runtime`) is the reverse: an old binary reads the row as `CorruptRecord`, and a
`find_all` reader (the collector) then fails its whole run. Every reader of bot
rows — `daily-pnl-snapshot-deploy`, `lambda-deploy`, `-f
target=mcp-http` — ships before any writer can produce the value.

If `lambda-deploy` fails mid-window, mitigate immediately: put the key the old
binary needs back with `aws lambda update-function-configuration --environment
file://<full map>` (it replaces the whole map — fetch it first), smoke, fix the
build, deploy, then `terraform apply -target=module.lambda_task_state_change_handler -target=module.lambda_mcp_http`
to remove the key again. Verify after each step with `smoke-lambda task-state`.

## Before you apply

1. Read-only plan with the exact `-target` set you will apply. Quote the
   `Plan: X to add, Y to change, Z to destroy` line. **Z must be 0** unless the
   destroy is the point. Task definitions "updated in-place" keep their revision;
   a "must be replaced" on a family running live bots is a stop-and-think.
2. If the plan errors with *Moved resource instances excluded by targeting*,
   add the listed addresses — the migration apply for a `for_each` conversion
   must include the whole module.
3. An env map shown as `(known after apply)` is the ARN of a resource being
   created in the same apply, not a dropped key — but confirm the keys after.
4. A launcher's target drags the passivbot task definitions into the plan. Their
   presence is expected; what each is changing *to* is not — a stale image tag in
   `terraform.tfvars` once turned such a plan into a rollback of the rs line to a
   build six hours older. Read every passivbot line before typing yes.

## After you apply / deploy

- `python scripts/ops/pbtb_ops.py deploy-audit` → no findings.
- `python scripts/ops/pbtb_ops.py smoke-lambda task-state` → 200, no FunctionError.
- Running bots: `bot-status all --memory` — the count of RUNNING tasks did not
  change, and no task is above 85% of its limit. Only pb-runner (rs) tasks have
  a figure; a Python task reads `(no mem heartbeat)`, which is not a pass.

## Rolling back

Who may roll back without asking is docs/governance.md § Autonomy tiers; this
is the order.

1. **Before every deploy**, keep the baseline: `deploy-audit` (its findings,
   and each lambda's `sha=`) and `bot-status all` (the RUNNING count). A check "fails" only against this
   baseline: a standing finding is not a regression.
2. **When a check in "After you apply / deploy" fails**, file an Incident first
   (`gh issue create --label incident,source:agent`, at *Diagnose only*, with
   the failing output): the revert PR carries `refs #<incident>`, never
   `closes`, since `contract` fails a PR closing an issue below a merge tier.
3. `python scripts/ops/pbtb_ops.py rollback-plan <pr>`
   prints the revert range and the redeploys, or exits 2 with why an agent may
   not do it alone: a revert range it cannot verify, terraform, a code-owned
   path, a stored-shape or env-shape change, a ticked invariant, a revert of a
   revert, or a lambda a later commit changed (its redeploy would ship that commit too).
   A rollback is a rollout to an older binary: the coupling rule above holds
   for every commit it takes back, not only the reverted PR's, and state a binary reads and writes back (the collector's `_state/`)
   is a stored shape like a bot row.
4. The revert, as `rollback-plan` prints it, through pbtb-ship (gate, review,
   verdict line, PR, auto-merge). After it merges: every lambda the plan
   lists, in its order; the site rides the push. `rollback-plan` refuses a
   lambda a later commit changed, since `lambda-deploy` builds main's head.
5. Re-run the checks against the baseline and put the result on the Incident.

## Rebuilding the NAT (sole egress)

Any change to the NAT `user_data` or AMI replaces `module.network.aws_instance.nat`
— the one host all trading egress leaves through. Never let that land in a
blanket apply.

Since the standby NAT exists, the outage is optional. Set
`nat_standby_enabled = true` in `terraform.tfvars` (**edit the file — never pass
these with `-var`**, or a later scoped apply in the window routes egress back
onto the instance it is destroying), then:

```
apply -target=module.network.aws_instance.nat_standby     # 1 to add; live path untouched
  → verify cloud-init done + ip_forward=1 + MASQUERADE present, over SSM
  → nat_egress_active = "standby"; apply -target=…aws_route.private_nat -target=…aws_eip_association.nat
  → apply -target=module.network.aws_instance.nat
  → nat_egress_active = "primary"; re-apply the route + EIP pair
  → nat_standby_enabled = false; apply -target=…aws_instance.nat_standby   # 1 to destroy
```

The exchange API keys are IP-whitelisted and the EIP has to move with the route,
so each flip has a **few-second** window where egress leaves via a
non-whitelisted address and the exchange **rejects** (does not time out) — twice
per window. That is the cost; the alternative is minutes of blackholed egress.

Do not skip the teardown: leaving the standby up bills a `t4g.nano` forever, and
leaving `nat_egress_active = "standby"` in a merged tfvars points the default
route at an instance the next clean apply will not create. Full step-by-step,
with the expected plan at each step: RUNBOOK, "Rebuilding the NAT without an
egress outage".

## Adding a passivbot engine line (e.g. v9)

1. Build + push the image (CodeBuild). Task-def registration does not validate
   that the image exists; a launch would fail at pull.
2. Add `"9" = { image_tag = "v9.0.0-arm64", memory = <measured MiB> }` to
   `passivbot_engines` in `terraform.tfvars`. Never set `family_suffix = ""` —
   that is reserved for the line that inherited the original family.
3. `terraform apply -target='module.passivbot_task["9"]' -target=module.lambda_task_state_change_handler -target=module.lambda_mcp_http`.
   The targets are every consumer of the engine table:
   `python scripts/ops/engine_consumers.py` lists them, and the `guard-shell`
   hook refuses an apply that targets a passivbot line, a consumer or a block
   reading one without all of them (a target drags a pending task-definition change in). Then
   `python scripts/ops/pbtb_ops.py engine-table-check` must exit 0. An
   `rs` line's moving image tag, or the tag a `-paper` line pins, also goes
   into `pb_runner.protected_tags` (`main.tf`), applied with
   `-target='module.ecr.aws_ecr_lifecycle_policy.this["pb_runner"]'`.
   No code change and no `lambda-deploy` are needed: the launchers read the table from env.
4. Nothing launches on the new line until a config stamped `config_version: v9.x`
   is chosen for a bot and that bot is Stop/Run.

A self-built engine line (`pbtb<major>`) follows the same steps; its image is
built by `gh workflow run engine-image.yml --ref main -f promote=true` (the
first promote also needs `-f accept_binary_change=true`), into the
`pb_runner` repo under the moving tag `pbtb<major>`. Its bots launch from a
config carrying `engine: {name: "pbtb", major}`.

Changing an existing line's `memory` or `image_tag` registers a new revision
and deregisters the old one, so it needs the same targets as step 3; a new
`-paper` tag also needs its lifecycle-policy target. A launcher left out keeps the old ARN and every
Run / Restart through it fails with `TaskDefinition is inactive`;
`engine-table-check` exits 1 naming the stale launcher and its `-target`. A
revision deregistered by hand goes through the same check, which the hook
enforces: `engine-table-check --deregister <family>:<rev> && aws ecs
deregister-task-definition --task-definition <family>:<rev>`.

Memory per line: size from the line's own observed RSS (`bot-status --memory`
after warm-up and after a day), not by copying another line's number. A task on
an older revision that already exceeds the latest revision's limit will OOM on
its next restart — raise the limit before that restart, not after.
