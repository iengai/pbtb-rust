---
name: pbtb-triage
description: Debug this trading system before proposing any fix: a Telegram error with a "ref:" id, a bot not running or restarting in a loop, a red GitHub Actions or CodeBuild run, the restart lambda not restarting bots, a stale return-curve site — even from only a screenshot or a log line.
---

# pbtb triage

Every incident so far in this project had the same shape: the code was fine,
the cost was **re-discovering where things live** and **finding the drift**
between what is deployed and what the repo/terraform say. This skill front-loads
both so you spend your time on the actual cause.

## The loop

1. **Locate the component** — read [references/component-map.md](references/component-map.md)
   for the one involved. It says where it runs, where its logs are, how to reach
   them, and which quirks will otherwise cost you 20 minutes (telebot is NOT in
   ECS; the ECS host is NOT SSM-managed; Git Bash mangles `/aws/...` paths).
2. **Get the primary evidence** — the line with the real cause, not the symptom.
   A Telegram "ref: xxxxxxxx" is a redaction id; the matching line in
   `docker logs telebot` on the NAT host holds the unredacted error (journald
   carries only the wrapper's output). Use the scripts, not ad-hoc CLI:
   ```
   python scripts/ops/pbtb_ops.py telebot-logs --app --grep <ref>
   python scripts/ops/pbtb_ops.py lambda-logs task-state --pattern "?ERROR ?panic"
   python scripts/ops/pbtb_ops.py codebuild-log <build-id>
   ```
3. **Check for drift before theorising** — run
   `python scripts/ops/pbtb_ops.py deploy-audit` and
   `python scripts/ops/pbtb_ops.py bot-status all --memory`.
   Read the `findings` / `ATTENTION` sections. Four of the last five root causes
   were drift: a two-month-old telebot binary reading rows it did not understand,
   a lambda whose env changed under an old binary, a CDN edge caching a 404, a
   new upstream dependency the image had no compiler for.
4. **Confirm the hypothesis with a direct probe**, never by inference:
   `curl` the failing URL from *this* machine, `smoke-lambda`, read the exact
   env key, describe the exact task definition. "Probably" is not a finding.
5. **If there is live impact, mitigate first, then root-fix, then remove the
   mitigation** — and verify after each of the three steps. Example that
   worked: put the old env key back so the old lambda binary loads (minutes),
   fix the build (an hour), then let `terraform apply` drop the key again.
   Do not let a mitigation silently become the fix.
6. **Record what was non-obvious**: when the incident issue closes, one line in
   the matching section of [references/symptom-playbooks.md](references/symptom-playbooks.md)
   (a new section when no symptom matches) saying what to check first next
   time, as a command — `gh issue view <n> --comments`, take "Trigger vs cause"
   from the 🤖 Diagnosis, write the check. The narrative stays on the issue;
   the closing comment links the PR that added the line, or says `nothing new`.
   A change to how a component is operated goes to the component map or RUNBOOK.

## Symptom router

| Symptom | Start here |
|---|---|
| Telegram shows `❌ … (ref: xxxxxxxx)` | [playbook: telegram-ref](references/symptom-playbooks.md#telegram-ref) |
| The bot answers nothing, or answers some presses and not others | [playbook: telegram-no-reply](references/symptom-playbooks.md#telegram-no-reply) |
| A bot is not running / keeps restarting / "Run" does nothing | [playbook: bot-not-running](references/symptom-playbooks.md#bot-not-running) |
| A bot stopped (OOM) or was Restarted, and did not come back | [playbook: no-auto-restart](references/symptom-playbooks.md#no-auto-restart) |
| GitHub Actions or CodeBuild is red | [playbook: ci-red](references/symptom-playbooks.md#ci-red) |
| A deployed binary or env is behind what main says | [playbook: deployed-behind-main](references/symptom-playbooks.md#deployed-behind-main) |
| A return curve is stale, or the console shows wrong data | [playbook: site-stale](references/symptom-playbooks.md#site-stale) |
| A bot launched on the wrong passivbot engine, or was refused | [playbook: engine-routing](references/symptom-playbooks.md#engine-routing) |
| An issue labelled `source:agent` whose Symptom links a Sentry permalink | [component map: Error intake](references/component-map.md#error-intake-sentry), then the row for its `component` tag |
| "Everything looks fine but I want to be sure" | `deploy-audit` + `bot-status all --memory`, then stop |

## Judgement rules

- **A finding must be reproducible from a command in the report.** Show the
  command and the line it produced; the user should be able to re-run it.
- **Distinguish the trigger from the root cause.** "I wrote 24 new rows" was the
  trigger; "the running binary predates the code that skips those rows" was the
  cause; the fix was deploying, not deleting rows. Say which is which.
- **Memory is a first-class signal.** A task on an older, roomier task-def
  revision that already uses more than the latest revision's limit will OOM on
  its next restart — `bot-status --memory` flags exactly this, for pb-runner
  (rs) tasks: they report `mem_mb` on their heartbeat, and nothing samples a
  Python task's memory. Treat it as an incident waiting to happen, not trivia.
- **Read-only until you have the cause.** Every script here is read-only except
  `smoke-lambda`, whose event the handler discards by design. Do not restart,
  redeploy, or delete anything as a diagnostic step.
- **Calibrate a probe before believing it, and keep its side effects out of
  the evidence.** A `409` this project's own `getUpdates` probe provoked was
  read as proof the bot was polling; a healthy bot turned out to emit none, so
  the criterion was worthless in both directions. The general rules for this
  are in the `debugging-evidence` skill — load it when an investigation gets
  past its second hypothesis.
- **Two failures with the same message are still two hypotheses.** The lambda
  build 404 looked like "Debian EOL"; a curl from another network showed the file
  served fine — the fix was removing an unneeded package, not switching mirrors.

## Report format

```
## 症状
## 根因（trigger vs cause）
## 证据（命令 + 输出行）
## 影响范围
## 已做的止血 / 修复 / 待撤的止血
## 验证
## 记录（memory / RUNBOOK 更新）
```
