# passivbot v9 live image

The `linux/arm64` image of engine line 9 (`passivbot_engines["9"]`, ECR repo
`passivbot-live`, tag `v9.0.0-arm64`). Built like the v7/v8 image (see
`deploy/passivbot-image/README.md`); the build script selects this directory
for a `v9.*` tag.

| File | Purpose |
|------|---------|
| `Dockerfile.ecs` | upstream `Dockerfile_live`'s build (pinned Rust toolchain, schema in the wheel) plus awscli v2 and our entrypoint |
| `entrypoint.sh` | pulls config + api-keys from S3 (same paths and exit codes as v7/v8; 23 = prepare step failed, 24 = a paper bot's saved account unreadable), then `passivbot live configs/$BOT_ID.json -u $BOT_ID`, or for a paper bot `pbtb_paper.py` with the account synced to S3; restarts the passivbot process inside the task once a day at `PBTB_DAILY_RESTART_UTC` (default `22:00`, empty = off) |
| `pbtb_prepare.py` | drops the `pbtb`/`lab` blocks v9 would reject; switches a paper bot (key `paper`) to the simulated account; routes a Bybit Demo Trading key to the demo hosts |
| `pbtb_paper.py` | paper trading: passivbot's `fake` exchange account model on live Bybit public market data; account persisted to `paper_state.json` (S3 via the entrypoint) |
| `.dockerignore` | replaces upstream's, which would drop our scripts |

Demo trading and the other launch differences: `terraform/envs/dev/RUNBOOK.md`
-> "Line 9 (passivbot v9, Python)".
