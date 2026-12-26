# dev runbook — NAT / telebot / passivbot operations

The NAT instance (`module.network.aws_instance.nat`, tag `Name=nat-instance`) is
**both** the telebot host **and** the sole egress for all trading traffic. Read
this before `terraform apply` on this env.

## Config model (who injects what)

- **NAT `user_data`** = NAT/host bootstrap only. **Zero app config.** It installs
  docker + `run-telebot.sh` + the `telebot.service` unit.
- **`run-telebot.sh`** reads all config from `/etc/telebot/telebot.env` and
  fetches the Telegram token from SSM (`/scalable-cluster/dev/telebot/teloxide-token`)
  at container start. Until that file exists it exits 1 and systemd retries (30s).
- **terraform** publishes the stable config to the `base-env` SSM String param
  (`/scalable-cluster/dev/telebot/base-env`) on every apply.
- **`telebot-deploy`** (GitHub Actions, manual) resolves the passivbot task-def
  ARN, composes `/etc/telebot/telebot.env` (base-env + that ARN), writes it to the
  NAT via SSM, and restarts telebot.

So: **terraform owns infra/stable config; telebot-deploy owns the app config that
lands on the host.** App/image/passivbot churn never touches the NAT lifecycle.

## ⚠️ Applying a change that alters `user_data` → the NAT is REPLACED

`aws_instance.nat` has `user_data_replace_on_change = true` and **no**
`ignore_changes`. Any change to the bootstrap script (or the AMI) makes
`terraform apply` **destroy + recreate** the NAT. During the relaunch + cloud-init
window **all trading egress is blackholed** (the private route + EIP re-attach to
the new instance in the same apply), and **telebot stays DOWN until the first
`telebot-deploy` writes `/etc/telebot/telebot.env`**, unless the
`telebot-webhook` lambda serves the bot (`pbtb_ops.py telegram-webhook status`).

Procedure **without** a standby NAT — this is the fallback, and it costs the
bots several minutes of blackholed egress. Prefer the standby procedure in the
next section, which costs seconds instead.

1. Pause/*quiesce* trading (stop bots; nothing should need egress).
2. `terraform apply` (scoped if possible, e.g. `-target=module.network.aws_instance.nat`
   plus `aws_ssm_parameter.telebot_base_env` and the engine-table consumers that
   come with it, see "Every consumer goes in the same apply"). This rebuilds the NAT and
   (re)publishes base-env.
3. **Immediately** run the **telebot-deploy** workflow (tag `latest`,
   `passivbot_revisions=latest`). This writes the env file and brings telebot up.
   If the `telebot-webhook` lambda was serving the bot, run
   `pbtb_ops.py telegram-webhook on` afterwards.
4. Verify telebot is running and egress works before resuming trading.

> The **first** application of the config-decoupling refactor is exactly this:
> it changes `user_data`, so it triggers one NAT rebuild. Treat it as the above.

## Rebuilding the NAT without an egress outage (standby NAT)

**Run it with `python scripts/ops/nat_rebuild.py`.** That script is the eight
steps below, with every check between them enforced instead of eyeballed: each
apply is planned to a file, the plan's resource actions are compared against
exactly what that step is allowed to do, and only the checked plan is applied. A
mismatch aborts before anything is touched. `--dry-run` rehearses the preflight
and the first plan; `--from <n>` resumes after an abort.

Read the rest of this section anyway. The script encodes the procedure, not the
reasoning, and an abort hands the window back to you at whatever step failed.

`terraform.tfvars` carries two switches that put a throwaway NAT in front of the
rebuild:

| Variable | Steady state | Purpose |
|---|---|---|
| `nat_standby_enabled` | `false` | Whether `module.network.aws_instance.nat_standby` exists (a `t4g.nano`, ~$0.0042/hr, billed only while it is up) |
| `nat_egress_active` | `"primary"` | Which NAT carries the private default route **and** the EIP: `"primary"` or `"standby"` |

The standby runs the plain `nat-userdata-al2023.sh` — NAT only, **no telebot, no
app config** — so it never inherits the churn that forces the primary to be
replaced. It is tagged `…-nat-standby`, deliberately not `nat-instance`, so the
telebot-deploy role (which scopes `ssm:SendCommand` by `Name = nat-instance`)
can never land a deploy on it.

**Edit these in `terraform.tfvars`, never pass them with `-var`.** Every apply in
the window has to agree on them; a scoped apply that forgets `-var
nat_egress_active=standby` re-points the default route at the primary NAT that
same apply is busy destroying — the exact outage this is meant to avoid.

### What this does and does not cover

- **Covered:** trading egress. The bots keep their route out for the whole
  rebuild, through the same whitelisted address.
- **Not covered:** telebot. It lives on the primary NAT and stays **down** from
  the moment that instance is replaced until `telebot-deploy` writes
  `/etc/telebot/telebot.env` on the new host. Auto-restart (the lambda) is
  unaffected — it does not run on the NAT.
- **Residual gap:** the exchange API keys are IP-whitelisted, so the EIP has to
  move with the route. Moving it is a disassociate + associate, which leaves a
  **few seconds** where egress exits via a non-whitelisted address and the
  exchange rejects the call — passivbot retries through it. That happens twice
  per window (out to the standby, back to the primary). Seconds of rejected
  calls, versus minutes of a black hole.
- **Logs go quiet for ~15 min after the first flip.** Long-lived connections in
  flight at the flip (the awslogs driver's PutLogEvents keep-alive) become
  zombies: the far end silently drops a flow it does not know, so the client
  retransmits until `tcp_retries2` gives up (~15.5 min), then reconnects and
  backfills. On 2026-12-02 IncomingLogEvents for the task groups was 0 from
  07:41 to 07:57 UTC while every bot kept cycling (one `network` error per bot
  per flip, then normal); awslogs is non-blocking, so nothing stalled. Judge
  the bots by event-time log density after the backfill, or by ECS host
  NetworkOut, not by "no logs in the last 90 s" right after a flip.

### What the first real run of this hit (2026-09-08)

The window below was written before it had ever been run end to end. Three
things went wrong; all three are fixed, and the last one is the reason to read
this section rather than trust the script blindly.

1. **Step 2 raced the SSM agent.** Step 1 creates the standby, step 2 sends it
   a command, and an instance that has just booted is not yet a valid
   `SendCommand` target -- the agent registers tens of seconds after the API
   calls the instance running, and until then SSM answers `InvalidInstanceId:
   Instances not in a valid state for account`. That is every cold start, so
   the window aborted at step 2 every time. `pbtb_ops.ssm()` now waits for
   `PingStatus == Online` first.

2. **Step 3 could never pass its own gate.** The route and the EIP association
   choose their target through `local.active_nat_instance_id`, which names
   BOTH instances, and terraform's dependency graph is static -- so
   `-target`ing either of them always drags `aws_instance.nat` into the plan.
   While that instance has a pending replacement -- the only situation this
   whole window exists for -- the flip therefore cannot plan as "move the
   route and the EIP", and the gate correctly refuses to apply a plan that
   would move egress and destroy the egress host in one shot, with no ordering
   guarantee between the two.

   The way through is to hide the pending change for the duration of the flip:
   put `lifecycle { ignore_changes = [user_data] }` on `aws_instance.nat`,
   run step 3 (which then plans as exactly one route update plus one EIP
   association replacement), and **remove it again before step 5**, which is
   the step that is supposed to replace the instance. `ignore_changes` cannot
   take a variable, so this is a literal edit, added and removed inside the
   window. Do not commit it.

   The standby reads the same `var.nat_ami` and `nat-userdata-al2023.sh`, so
   the mirror case hits step 7: after an AMI or NAT-script change the flip
   back drags a standby replacement, and the gate refuses it (2026-12-02, AMI
   change). Put the same literal `ignore_changes` (`[ami]` or `[user_data]`)
   on `aws_instance.nat_standby` for step 7 and remove it before step 8.

3. **An abort before an apply left `terraform.tfvars` lying.** Each step writes
   the switches and then gates the plan, so a gate rejection leaves the file
   describing an intent that was never applied -- and the script said "tfvars
   is left at ... on purpose: it has to keep describing reality", which was
   then false. A file reading `standby` while the EIP is still on the primary
   is exactly the state this document warns about: the next apply re-points
   the default route at a NAT it is busy destroying. The abort path now reads
   the EIP holder from AWS and rewrites the switches to match.

Also found, and not caused by the window: telebot could not start on the
rebuilt host, because `main` carried the app change that made
`telegram.allowed_user_ids` a required config field while the base-env that
supplies `APP__TELEGRAM__ALLOWED_USER_IDS` had not been applied. The old
container kept running, so nothing surfaced it until a fresh host had to start
one. If step 6 fails with a config error, check that the deployed telebot
image and the applied base-env come from the same commit.

### Procedure

1. **Bring the standby up, without touching the live path.** In
   `terraform.tfvars` set `nat_standby_enabled = true`, leave
   `nat_egress_active = "primary"`:
   ```bash
   AWS_PROFILE=dev terraform apply -target=module.network.aws_instance.nat_standby
   ```
   Expected: `1 to add, 0 to change, 0 to destroy`. Live traffic is untouched —
   the route and the EIP have not moved.

2. **Verify the standby actually forwards before trusting it with the bots.**
   It is in the public subnet with a public IP, so SSM reaches it directly:
   ```bash
   STANDBY=$(AWS_PROFILE=dev aws ec2 describe-instances --region ap-northeast-1 \
     --filters "Name=tag:Name,Values=scalable-cluster-dev-nat-standby" \
               "Name=instance-state-name,Values=running" \
     --query 'Reservations[].Instances[].InstanceId' --output text)
   AWS_PROFILE=dev aws ssm send-command --region ap-northeast-1 \
     --instance-ids "$STANDBY" --document-name AWS-RunShellScript \
     --parameters 'commands=["cloud-init status --wait","sysctl net.ipv4.ip_forward","iptables -t nat -S POSTROUTING"]'
   ```
   The id comes from the tag, not from `terraform output`: every apply in this
   procedure is `-target`ed, and a targeted apply does not evaluate the module's
   outputs, so `nat_standby_instance_id` stays absent from state for the whole
   window. Same reason the EIP checks below use `describe-addresses`.
   Read the result with `aws ssm get-command-invocation --command-id <id>
   --instance-id "$STANDBY"`.
   **Do not proceed** unless `cloud-init status` is `done`, `ip_forward = 1`,
   and `POSTROUTING` carries a `-j MASQUERADE` rule.

3. **Flip egress onto the standby.** Set `nat_egress_active = "standby"`:
   ```bash
   AWS_PROFILE=dev terraform apply \
     -target=module.network.aws_route.private_nat \
     -target=module.network.aws_eip_association.nat
   ```
   Expected: the route is an **in-place** update (one atomic `ReplaceRoute`) and
   the EIP association is replaced. This is the few-second gap.

4. **Confirm the bots are out through the standby.** First, that the EIP
   actually landed on it:
   ```bash
   AWS_PROFILE=dev aws ec2 describe-addresses --region ap-northeast-1 \
     --filters "Name=tag:Name,Values=scalable-cluster-dev-nat-eip" \
     --query 'Addresses[0].{ip:PublicIp,instance:InstanceId}' --output table
   ```
   `instance` must be `$STANDBY`. Then, on the standby host itself:
   `curl -s https://checkip.amazonaws.com` must return that same address, and
   `iptables -t nat -L POSTROUTING -n -v` must show climbing counters — that is
   the private subnet's traffic actually traversing it.

5. **Now do the real NAT change.** The primary is rebuilt while the bots keep
   trading through the standby:
   ```bash
   AWS_PROFILE=dev terraform apply \
     -target=module.network.aws_instance.nat \
     -target=aws_ssm_parameter.telebot_base_env \
     -target=module.lambda_task_state_change_handler \
     -target=module.lambda_mcp_http \
     -target=module.lambda_telebot_webhook
   ```

6. **Bring telebot back.** Wait for the new primary's cloud-init, then run the
   **telebot-deploy** workflow (`tag=latest`, `passivbot_revisions=latest`).
   If the `telebot-webhook` lambda was serving the bot, this takes it over: run
   `pbtb_ops.py telegram-webhook on` afterwards. Verify telebot responds in Telegram.

7. **Flip back.** Set `nat_egress_active = "primary"` and re-run the step-3
   apply. Same few-second gap; confirm with the step-4 `describe-addresses` that
   `instance` is the primary NAT again, and that the private route table's
   `0.0.0.0/0` points at its ENI:
   ```bash
   AWS_PROFILE=dev aws ec2 describe-route-tables --region ap-northeast-1 \
     --route-table-ids rtb-025d0f9c32fa2562b \
     --query 'RouteTables[0].Routes[?DestinationCidrBlock==`0.0.0.0/0`]' --output table
   ```

8. **Destroy the standby — do not skip this.** Set
   `nat_standby_enabled = false`:
   ```bash
   AWS_PROFILE=dev terraform apply -target=module.network.aws_instance.nat_standby
   ```
   Expected: `0 to add, 0 to change, 1 to destroy`. Commit the tfvars back to the
   steady state (`false` / `"primary"`) so the next apply from a clean checkout
   does not resurrect it — or, worse, find the route pointed at an instance that
   no longer exists.

### If the rebuild goes wrong

Egress is already on the standby, so there is no rush: the bots are trading.
Leave `nat_egress_active = "standby"` and fix the primary at your own pace. The
standby is a `t4g.nano` running the same NAT rules, so it is a fine place to sit
for hours — it just costs pennies and leaves telebot down.

The one state to never leave behind is `nat_standby_enabled = false` while
`nat_egress_active = "standby"`; the module rejects that combination at plan
time rather than letting an apply delete the instance the default route points
at.

## Gateway endpoints: what does NOT go through the NAT

`module.network` attaches S3 and DynamoDB **gateway** endpoints to the private
route table. They are free, have no ENI, and are just prefix-list routes, so the
private subnets reach those two services without touching the NAT at all. That
covers bot config reads/writes, and -- because ECR serves image layers from S3
in-region -- every task's image pull.

What still needs the NAT: the exchange traffic, and the ECR / SSM / CloudWatch
Logs **APIs**. Those are only available as interface endpoints, which are billed
per hour per AZ, so they stay on the NAT.

Live since 2026-09-08: `vpce-0d24d23bf675f9383` (S3, `pl-61a54008`) and
`vpce-0a9d864e72f78a498` (DynamoDB, `pl-78a54011`), both `active` in
`rtb-025d0f9c32fa2562b`. The six running bots did not restart when they landed.

Two things to know before touching them:

- **Adding or removing an endpoint rewrites the private route table.** In-flight
  S3/DynamoDB connections break at that moment. Bots read their config at start,
  so in practice this is a non-event -- but do not do it in the same apply as
  anything else time-critical.
- **No endpoint policy is set, so the default full-access policy applies. Do not
  narrow it casually.** ECR image pulls resolve to S3 buckets owned by AWS, not
  by this account; a policy scoped to the bot-config bucket would break every
  task launch with an opaque pull error.

## Normal operations (no NAT impact)

- **Ship a new telebot build:** push to `main` → `telebot-build` builds+pushes →
  run **telebot-deploy** (`tag=latest`). Re-pulls the image + rewrites env + restart.
- **Roll telebot back to an older image:** telebot-deploy with `tag=<git-sha>`.
- **Bump a passivbot line:** edit that line's `image_tag` in `var.passivbot_engines` → scoped `terraform apply`
  (registers a new task-def revision; the lambda picks it up at apply) → **then run
  telebot-deploy** (`passivbot_revisions=latest`) so telebot also launches the new
  revision. See the divergence rule below.

## passivbot engine lines: which image a bot launches on

A bot never launches on "the passivbot image". It launches on the task
definition registered for the **engine line its config targets**: the major of
the config's `config_version` (`v7.12.0` -> 7, `v8.1.0` -> 8). A legacy config
with no stamp is classified by shape (only the v8 schema nests
`bot.<side>.risk`); a stamp that is present but unparseable is refused, never
guessed. A config with a top-level `engine: {"name": "pbtb", "major": N}`
object is a line of the self-built engine (`engine/`) instead and launches on
the `pbtbN` entry whatever the bot's runtime. Rationale: a strategy is only proven on the engine it was validated on
-- v8 broke the v7 schema, and a migrated config is not the same strategy.

Both launchers route this way, so they can never disagree:
- telebot **Run** (`StartBotUseCase`) and the **Choose config** confirmation
  (which refuses a config whose line has no registered image),
- the lambda **auto-restart** (`ReconcileStoppedTaskUseCase`), which reads the
  bot's current config from the config bucket.

Source of truth: `var.passivbot_engines` in `terraform.tfvars` -> one task-def
family per line (`…-passivbot` for the inherited "7" line, `…-passivbot-v8`, ...)
-> `local.td_passivbot_by_engine` = `7=<arn>,8=<arn>` (plus `8rs=<arn>` per
"pb-runner runtime" below).

Two consumers still resolve that table from **different** sources -- same
sync rule as before, now per line:
- **lambda**: `APP__ECS__TD_PASSIVBOT_BY_ENGINE`, revisioned ARNs baked at
  `terraform apply`.
- **telebot**: **telebot-deploy** reads the families from base-env
  (`PBTB_PASSIVBOT_FAMILIES`) and resolves each to its current revision
  (`passivbot_revisions=latest`), or pins a line (`7=12,8=latest`).

**Rule: every passivbot apply is followed by a telebot-deploy.** A deliberate
telebot-only pin knowingly diverges from the lambda until the next apply.

**Every consumer goes in the same apply, and the result is checked.** The
consumers are every block that reads `module.passivbot_task` directly or through
a local; `python scripts/ops/engine_consumers.py` lists them. The apply that
registers a new revision deregisters the old one, so a consumer left out keeps
launching an INACTIVE revision. A target drags in what it depends on, so an
apply of any one consumer re-registers a pending task-definition change too:
the `guard-shell` hook refuses, from an agent session, an apply that targets a
passivbot line, a consumer or any block reading one without every consumer. After the apply,
`python scripts/ops/pbtb_ops.py engine-table-check --skip-telebot` must exit 0;
after the `telebot-deploy`, the same command without `--skip-telebot`. A
revision deregistered by hand is checked first:
`engine-table-check --deregister <family>:<rev> && aws ecs deregister-task-definition …`.

### First apply of the per-engine split

The migration from the single `module.passivbot_task` to the per-line map is
carried by chained `moved` blocks. Terraform refuses a targeted plan that leaves
a moved instance out, so this one apply must target the whole map, not a single
line:

`terraform apply -target=module.passivbot_task -target=module.lambda_task_state_change_handler -target=module.lambda_mcp_http -target=module.lambda_telebot_webhook -target=aws_ssm_parameter.telebot_base_env`

Expected: 3 to add (the "8" family + log group, the lambda's config-read
policy), 3 to change (the "7" task definition -- only its `Version` tag, family
and revision untouched; the lambda env; the base-env parameter), 0 to destroy.
Then `telebot-deploy` (`passivbot_revisions=latest`).

Both binaries change shape with this apply: the lambda now reads
`APP__ECS__TD_PASSIVBOT_BY_ENGINE` (+ `APP__S3__*`), telebot reads the same
table. An old binary with the new env -- or the new binary with the old env --
fails at config load. So do it back-to-back: merge (telebot-build pushes the new
`:latest`) -> this apply -> `telebot-deploy` -> `lambda-deploy`. Until
lambda-deploy lands, an OOM in that window is not auto-restarted (telebot Run
still works once telebot-deploy is done).

### Adding an engine line (e.g. v9)

1. Build + push the image: `python scripts/build_passivbot_image.py --tag v9.0.0-arm64`.
2. Add `"9" = { image_tag = "v9.0.0-arm64", memory = <measured MiB> }` to
   `passivbot_engines`. Do NOT set `family_suffix = ""` -- that is reserved for
   the one line that inherited the original family.
3. Scoped apply -- the new family, the lambda (bakes the table), and the telebot
   base-env parameter in `telebot.tf` (carries the families):
   `terraform apply -target='module.passivbot_task["9"]' -target=module.lambda_task_state_change_handler -target=module.lambda_mcp_http -target=module.lambda_telebot_webhook -target=aws_ssm_parameter.telebot_base_env`.
   Never a blanket apply (see the NAT section above). Then
   `pbtb_ops.py engine-table-check --skip-telebot`.
4. `telebot-deploy` with `passivbot_revisions=latest`, then `pbtb_ops.py engine-table-check`.
5. Only templates stamped `config_version: v9.x` will launch on it; every
   existing bot keeps its line until its config is switched.

Memory: size each line from its own observed RSS. The v8 entry starts as a copy
of v7's 400 MB -- measure after the first v8 bot start and adjust.

### Line 9 (passivbot v9, Python)

Built from `deploy/passivbot-image-v9/` (the build script picks the directory
by the tag's major) out of a checkout of `iengai/passivbot` branch
`claude/project-thread-4r98yy` (upstream v9.0.0 plus our patches, one commit
each, each naming its upstream issue):
`python scripts/build_passivbot_image.py --tag v9.0.0-pbtb<N>-arm64 --passivbot-dir <checkout> --no-wait`.
Bump `<N>` per patch set; the line's `image_tag` names it. Patches:

- `pbtb1`: the quote TTL (`live_market_snapshot_max_age_ms`, hard 10 s
  upstream) reads `PASSIVBOT_LIVE_MARKET_SNAPSHOT_MAX_AGE_MS` (clamped
  5-60 s, logged once as `[config] market snapshot max age`); line 9 sets
  30 s. The same TTL bounds the account surfaces (balance, positions, open
  orders), so an exchange-side change with no fill event (a manual close)
  can stay unseen up to 30 s; the quote-reuse fetch TTL stays 5 s.
  enarjord/passivbot#2505.
- `pbtb2`: `PASSIVBOT_PLAN_STALL_EXIT_S` (seconds, at least 600, off when
  unset; line 9 sets 1800) starts a watchdog thread that exits **31** once no
  ordinary plan was accepted for that long, three times that before the first
  plan (logged `ordinary planning stalled past the watchdog limit`). The
  task-state lambda relaunches exit 31 through the start lock and sends a
  Telegram notice.
- `pbtb3`: no passivbot patch; the image's entrypoint gains the daily
  restart below (pbtb-rust #334).

Same S3 contract as the v7/v8 image; what differs at launch:

- **Daily restart.** The entrypoint stops passivbot with SIGTERM once a day
  at `PBTB_DAILY_RESTART_UTC` (HH:MM UTC, default `22:00`; empty = off) and
  starts it again inside the same task from the already-prepared files (log
  lines `daily restart: ...`; ~3.5 min without planning, resting orders stay
  on Bybit). v9.0.0's loop slows from ~8 s to ~21 s within a day on 0.5 vCPU
  and late signed requests then fail as InvalidNonce. Not a task stop: no
  lambda, no start lock, no Telegram notice.
- v9 refuses unknown config keys, so `pbtb_prepare.py` drops the top-level
  `pbtb` and `lab` blocks from the task's local copy (S3 keeps them).
- The telebot writes v9 paths for v9 configs (`live.account.user`,
  `live.account.leverage` as an integer, `bot.<side>.risk.total_wallet_exposure_limit_ratio`,
  `live.modes.<side>`); a v8 path in a v9 config would stop it at validation.
- **Paper bots.** A Bybit bot added with API key `paper` (secret: the
  starting balance in USDT, e.g. `1000`; anything else means 1000) has no
  exchange account. `pbtb_prepare.py` switches it to passivbot's `fake`
  exchange and the entrypoint runs `pbtb_paper.py`: live Bybit market data
  through the public API, a simulated account (fill rule in its docstring;
  no funding, no liquidation, no partial fills), log line `PAPER bot`. The
  account is `s3://<bucket>/<user>/<bot>/paper_state.json`, uploaded each
  minute it changes and at exit; delete it to start the account over.
- **Bybit Demo Trading.** `pbtb_prepare.py` probes the bot's key on
  api.bybit.com and api-demo.bybit.com. A key only the demo host accepts is a
  Demo Trading key, and the task is pointed at the demo hosts (log line
  `bybit DEMO TRADING key`). A paper bot is therefore just a bot added with a
  Demo Trading key: nothing to toggle, and a live key can never end up on
  demo. Demo keys come from the Bybit site in Demo Trading mode (avatar ->
  API); one demo account per bot, since bots on one account share positions.
  The telebot's own balance/PnL views read api.bybit.com and show nothing for
  a paper or demo bot.
- Memory is 1536 MiB, sized on a 17-coin TM config. Python tasks emit no
  mem heartbeat, so `bot-status --memory` cannot check this line. The ECS
  pool takes at most two Python bots at once.
- The line's task env carries glibc `MALLOC_MMAP_THRESHOLD_` and
  `MALLOC_TRIM_THRESHOLD_` (`passivbot_engines["9"].environment`). They return
  HSL's freed per-round temporaries to the OS; the 1536 MiB figure assumes them.

### pb-runner runtime (`rs`): the pure-Rust image of a line

A line can carry a second image: the pure-Rust runner (`runner/`), which
embeds the same passivbot engine crate and speaks the same container contract
(env `BUCKET`/`USER_ID`/`BOT_ID`, downloads `<user>/<bot>/<bot>.json` +
`api-keys.json` from S3 itself, exit codes 10/20/21/22). Which image a bot
launches on is a **per-bot attribute**, `runtime` on the bot row (`py`
default, `rs`), set in Telegram with `/runtime <bot_id> rs` (back with
`/runtime <bot_id> py`, shown by State and `/runtime <bot_id>`). The attribute
is read at launch, so a change applies on the next Run; rollback is flipping it
back and restarting. Both launchers (Run and the lambda auto-restart) route on
`(config line, runtime)`, and a bot set to `rs` whose line has no `rs` entry
gets a user-facing refusal (at `/runtime`, at "Choose config", and at Run)
rather than silently launching the Python image.

A paper bot (API key `paper`) on a line before 9 is routed apart: it runs on
`rs` and launches only from the line's `<major>rs-paper` entry, never from
`8rs`, whose `v810` tag live bots re-pull on every start. With no such entry it
is refused at the same three places. From line 9 on, and on the self-built
engine's lines, the paper entry (`9rs-paper`, `pbtb1-paper`) is optional: with
one, paper bots launch from it and never follow the tag live bots pull;
without, they share the line's entry. A paper entry pins an immutable
`<line tag>-<git sha>` tag: to ship a paper build, run `runner-image`
(`engine-image` for `pbtb1-paper`) without `promote`, set the tag in
`terraform.tfvars` and in `pb_runner.protected_tags`, then apply as in step 4
with the entry's `module.passivbot_task["<key>"]` and
`module.ecr.aws_ecr_lifecycle_policy.this["pb_runner"]`, and run step 5.

Table key syntax: `<major>[rs]` -- `8` is the Python image of line 8, `8rs`
the pb-runner image of line 8; `<major>rs-paper` -- its image for paper bots;
`pbtb<major>` -- the self-built engine's line, `pbtb<major>-paper` its
image for paper bots. `var.passivbot_engines` keys are the table keys.

1. Build + push the image: add the line to the `runner-image` workflow's
   `line` choice and its resolve step, then run it from `main` (`gh workflow
   run runner-image.yml --ref main -f line=<major>`). It builds on a native
   arm64 GitHub runner and pushes to this ECR repo via the OIDC role in
   `pb-runner-ci.tf`. The ECR repo is `module.ecr` key `pb_runner` (name
   `pb-runner`), applied like the other repos: `terraform apply
   -target='module.ecr'`.
2. Uncomment the `"8rs"` entry in `passivbot_engines` (`terraform.tfvars`):
   `image_repo = "pb_runner"`, `family_suffix = "-v8-rs"`, `command =
   ["--live"]` -- pb-runner only trades with `--live`; without it it plans and
   logs, except on a paper account. Memory starts at a placeholder (96 MiB, target <= 64) -- measure after
   the first `rs` bot start and adjust.
3. Get the new binaries live BEFORE `8rs` enters the table: merge to main
   (telebot-build pushes the new `:latest` image), then run `lambda-deploy.yml`.
   The new parser reads the old table (`7=…,8=…`) fine, so this step is safe on
   its own; the reverse is not: an old lambda binary given a table with `8rs`
   fails at config load (`EngineTaskDefinitions::parse` on key `8rs`) and
   never boots, taking auto-restart down silently. Step 4's scoped apply bakes
   the table into the lambda env, so the binary must already be there. Note
   this ordering is the OPPOSITE of "First apply of the per-engine split":
   there env and binary changed shape together, so they had to be
   back-to-back; here only the table gains a key the new binary already
   understands.
4. Scoped apply, as for a new line:
   `terraform apply -target='module.passivbot_task["8rs"]' -target=module.lambda_task_state_change_handler -target=module.lambda_mcp_http -target=module.lambda_telebot_webhook -target=aws_ssm_parameter.telebot_base_env`.
5. `telebot-deploy` with the post-merge image tag (`latest`, or that merge's
   SHA) and `passivbot_revisions=latest` (pins accept the same keys: `8rs=3`).
   An older telebot image fails the same way the old lambda does once the
   families contain `8rs`.
6. Move one bot: `/runtime <bot_id> rs`, Stop, Run; watch
   `/ecs/<project>-<env>/passivbot-v8-rs`. Roll back with `/runtime <bot_id> py`
   + restart. Every other bot keeps `py` until moved.

Rollback of the table itself: re-comment `8rs` in `terraform.tfvars` and
re-run the step-4 apply to return the table to the old shape. Only valid while
no bot's `runtime` is still `rs` -- such a bot would be refused at Run and by
the auto-restart, so flip every `rs` bot back to `py` first.

#### The `pb-runner-image` environment (one-time, before the role apply)

`gh_pb_runner_build` trusts tokens of jobs that run in the GitHub environment
`pb-runner-image`, so the environment's branch policy is the boundary: GitHub
creates a missing environment the first time a job names it, with no branch
policy, and any branch could then assume the role and move `v810`. Create it
first, as the owner:

```
gh api -X PUT repos/iengai/pbtb-rust/environments/pb-runner-image \
  --input - <<<'{"deployment_branch_policy":{"protected_branches":false,"custom_branch_policies":true}}'
gh api -X POST repos/iengai/pbtb-rust/environments/pb-runner-image/deployment-branch-policies \
  -f name=main -f type=branch
gh secret set PB_RUNNER_BUILD_ROLE_ARN --env pb-runner-image \
  --body "$(terraform -chdir=terraform/envs/dev output -raw pb_runner_gh_build_role_arn)"
```

Check: `gh api repos/iengai/pbtb-rust/environments/pb-runner-image/deployment-branch-policies`
lists `main` and nothing else.

#### Shipping a pb-runner fix (no terraform)

The steps above are for adding a **version line**. Within a line, `8rs`
points at the moving tag `v810`, so a fix ships without touching terraform:

1. Run `runner-image` from `main` with `promote` on (`gh workflow run
   runner-image.yml --ref main -f line=8 -f promote=true`). It pushes
   `src-v810-<hash>` and `v810-<git sha>`, compares the new binary's sha256
   with the one `v810` serves, and re-points `v810` only when they match or
   `accept_binary_change=true` says the change is the point (a fix always
   needs it). Without `promote` it builds and compares, nothing live moves.
2. Restart the bot from Telegram (Stop, then Run). ECS re-pulls the tag on
   every task start (the agent's default `ECS_IMAGE_PULL_BEHAVIOR`), so the
   new task comes up on the new image. No apply, no `telebot-deploy` -- the
   task definition revision does not change.
3. Confirm what actually started: `pb-runner` logs
   `pb-runner starting version=… engine_line=8 build=<git sha>` as its first
   line. That log is the only record of which build a container ran, because
   the tag has usually moved on by the time anyone asks.

Consequences worth knowing before using this:

- **A crash-restart also picks up the newest image.** The auto-restart
  lambda relaunches the same task definition, which resolves `v810` afresh.
  A bot that dies after a build comes back on the new build, not the one it
  was running. Leave `promote` off if that is not what you want.
- **Rollback** is re-pointing the tag at an older build, which every build
  leaves behind as an immutable `v810-<git sha>` tag (older builds carry a
  bare `<git sha>` tag). Copy the manifest inside the registry, so `v810`
  lands on the same digest (`batch-get-image | put-image` stores a second,
  near-identical image instead):
  ```
  REPO=<account>.dkr.ecr.ap-northeast-1.amazonaws.com/pb-runner
  docker buildx imagetools create --tag "$REPO:v810" "$REPO:v810-<old sha>"
  ```
  then restart the bot. The repo keeps the newest 20 images
  (`keep_last_images`), so a build older than that is gone -- rebuild from
  the commit instead.
- **Terraform still owns the line.** Memory, command, family and the engine
  table are unchanged by any of this; only the image contents move.

### Retiring a line

Only once no bot config targets it (check `config_version` across
`<user_id>/<bot_id>/<bot_id>.json`). Remove the map entry and apply. Deregistering
a task definition does NOT stop tasks already running on it; they just can no
longer be (re)launched -- so drain first.

### Retiring a shadow run

A shadow (`passivbot_shadows`, `passivbot-shadow.tf`) sits beside a bot on the
py runtime; once that bot runs rs it is retired. The order:

1. Stop its task by hand (`aws ecs stop-task`, a human's command; nothing else
   stops a shadow, and the task-state lambda skips its events).
2. Remove the map entry, then `terraform state rm
   'module.passivbot_shadow["<key>"].aws_cloudwatch_log_group.main'` so the
   parity evidence in the log group is kept.
3. Apply `-target='module.passivbot_shadow["<key>"]'`: the plan must be `1 to
   destroy`, the task definition only.

Retention expires the events but never deletes the group, so a retired shadow
leaves an empty, unmanaged group named `/ecs/scalable-cluster-dev/passivbot-v<major>-rs-shadow-<key>`.
Those outside state today: `abot`, `dollardigger_v8ref`, `sisyphus`, `xxbot`. Re-adding a
shadow under one of those keys fails to create its group: `terraform import`
the group first, or delete it once its evidence is no longer needed.

## ECR repositories (module.ecr)

> ⚠️ **STATE/CODE COUPLING:** the live dev state already references
> `module.ecr` (the migration below was performed). The `module.ecr` code must
> be present in **any** checkout used for `terraform apply`, or terraform will see
> `module.ecr.*` in state but not in config and try to **destroy/recreate** the
> repos (telebot has `force_delete=true`; passivbot-live holds the live trading
> image). **Merge this branch before applying from `main`.**

Both image repos are managed by `module.ecr`:
- `telebot` → `scalable-cluster-dev-telebot` (scan-on-push, `force_delete=true`).
- `passivbot_v741` → `passivbot-live` (`scan_on_push=false`, `force_delete=false` —
  matches the live repo so the live trading image is never auto-deleted). The map
  key keeps the legacy `passivbot_v741` name on purpose: renaming it would plan a
  destroy/recreate of the imported `passivbot-live` repo. It is decoupled from the
  task-def family (now version-agnostic `…-passivbot`) and the image tag.

Both **pre-existed** and were adopted into state **without recreation** (done
2026-06-20):
```
terraform state mv 'aws_ecr_repository.telebot' 'module.ecr.aws_ecr_repository.this["telebot"]'
terraform import 'module.ecr.aws_ecr_repository.this["passivbot_v741"]' passivbot-live
```
`terraform plan -target=module.ecr` then showed `0 to destroy` (only a benign
in-place tag addition on passivbot-live). If you ever rebuild state from scratch,
re-run those two commands. **Never** let terraform recreate these repos.

The passivbot image is composed as
`module.ecr.repository_urls["passivbot_v741"]:${var.passivbot_engines[<major>].image_tag}`. To
ship a new passivbot build: push the image to `passivbot-live` under a new tag, set
that line's `image_tag` in `passivbot_engines` (tfvars), scoped `terraform apply` (registers a new task-def
revision), then run **telebot-deploy** (the passivbot sync rule above).

> NOTE: `terraform plan/apply/import` here evaluates the lambda's `archive_file`
> data source, which needs `target/lambda/task_state_change_handler/bootstrap` to
> exist (built separately). Build the lambda first, or the command errors on a
> missing file.

## Lambda (task-state-change-handler) deploy

The `task_state_change_handler` Lambda ships code out-of-band, like telebot — via the
**lambda-deploy** GitHub Actions workflow (manual `workflow_dispatch`), NOT terraform.
It builds the bootstrap through the devcontainer's `lambda-export` Docker stage
(`rust:1.98-bookworm`, no symbol above GLIBC_2.34 = AL2023's glibc) and ships it with
`aws lambda update-function-code`. It never touches the env S3 state, the backend
lock, or the NAT.

- **One-time bootstrap** (creates the deploy role + wires the secret):
  ```
  AWS_PROFILE=dev terraform apply \
    -target=aws_iam_role.gh_lambda_deploy \
    -target=aws_iam_role_policy.gh_lambda_deploy \
    -target=module.lambda_task_state_change_handler \
    -target=module.lambda_mcp_http \
    -target=module.lambda_telebot_webhook \
    -target=aws_ssm_parameter.telebot_base_env
  ```
  Then set GitHub secret `AWS_LAMBDA_DEPLOY_ROLE_ARN` from the
  `lambda_task_state_change_gh_deploy_role_arn` output. As with any apply here, the
  lambda `archive_file` needs `target/lambda/task_state_change_handler/bootstrap` to
  exist — build it first.
- **Ship new lambda code:** run the **lambda-deploy** workflow. It verifies CodeSha256
  and smoke-invokes a benign non-ECS event (ignored → 200, never launches a task).
- **Drift:** `aws_lambda_function.this` carries `ignore_changes = [source_code_hash]`,
  so `terraform apply` does NOT revert CI-shipped code. To deploy lambda code through
  terraform in an emergency, `-replace` the function.

## Recovery

- **telebot down, egress fine:** just re-run **telebot-deploy** (no NAT impact).
  This is the default fix — do NOT revert+apply.
- **Reverting the decoupling commit** re-changes `user_data` → a **second** NAT
  replacement + egress blip. Only do this in a maintenance window, rarely.

## Recommended

Add a "telebot container down" alarm (e.g. on the absence of telebot logs / a
heartbeat) so a forgotten `telebot-deploy` step surfaces instead of failing silent.
