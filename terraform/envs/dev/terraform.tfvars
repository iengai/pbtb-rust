project = "scalable-cluster"
env     = "dev"
region  = "ap-northeast-1"
profile = "dev"

vpc_cidr_block = "10.10.0.0/16"

azs = [
  "ap-northeast-1a",
  # "ap-northeast-1c"
]

public_subnet_cidrs = [
  "10.10.0.0/24",
  # "10.10.1.0/24"
]

private_subnet_cidrs = [
  "10.10.10.0/24",
  # "10.10.11.0/24"
]

common_tags = {
  Project = "scalable-cluster"
  Env     = "dev"
}

ecs_cluster_name  = "ecs-self-scaling-cluster"
ecs_instance_type = "t4g.medium"

# NAT instance is upsized to micro and also hosts the telebot container.
nat_instance_type = "t4g.micro"

# Temporary standby NAT. Steady state is false / "primary": no standby instance
# exists and nothing is billed for it. Flip these -- here, in this file, not with
# -var -- to carry trading egress across a NAT rebuild.
# Full procedure: RUNBOOK.md, "Rebuilding the NAT without an egress outage".
nat_standby_enabled = false
nat_egress_active   = "primary"

telebot_image_tag = "latest"

# GitHub repo allowed to assume the CI (build/deploy) roles via OIDC.
github_repo = "iengai/pbtb-rust"
min_size    = 0
max_size    = 3
# Engine lines bots may run on. "7" keeps the original family name (its live
# tasks and log group are untouched); "8" is a separate family. v8 memory is a
# provisional copy of v7's -- measure RSS after the first v8 bot start.
passivbot_engines = {
  "7" = { image_tag = "v7.12.0-arm64", memory = 400, family_suffix = "" }
  "8" = { image_tag = "v8.1.0-arm64", memory = 400 }
  # passivbot v9 (Python), deploy/passivbot-image-v9. memory 1536: a 17-coin
  # TM config reaches ~920 MiB RSS within 30 min of a restart and passes 1024
  # within the hour (the candle cache holds up to 200k 1m candles per symbol,
  # which coin HSL's 90-day window needs). Python tasks emit no mem heartbeat,
  # so `bot-status --memory` cannot size this line. cpu 512: at the default
  # 128 units the v9 process cannot finish its candle and HSL history refresh
  # inside passivbot's own fetch budgets, so its plan stays stale. The malloc
  # thresholds send HSL's large per-round temporaries to mmap, so freed heap
  # goes back to the OS instead of staying in RSS (~100 MiB on a 17-coin TM).
  # The image is v9.0.0 plus the iengai/passivbot patch that reads the quote
  # TTL from PASSIVBOT_LIVE_MARKET_SNAPSHOT_MAX_AGE_MS (upstream issue
  # enarjord/passivbot#2505). At the default 10 s the account refresh
  # here (11-16 s) outlives the planning quotes; with fallback EMAs the plan
  # cannot retry on fresh quotes, so the bot plans nothing, silently, until
  # restarted. PASSIVBOT_PLAN_STALL_EXIT_S makes a bot with no accepted plan
  # for that long exit 31, which the task-state lambda relaunches and reports.
  # The entrypoint restarts passivbot inside the task daily at 22:00 UTC: on
  # 512 units v9.0.0's loop slows from ~8 s to ~21 s within a day and late
  # signed requests then fail Bybit's recv_window.
  "9" = {
    image_tag = "v9.0.0-pbtb3-arm64"
    memory    = 1536
    cpu       = 512
    environment = {
      MALLOC_MMAP_THRESHOLD_                    = "131072"
      MALLOC_TRIM_THRESHOLD_                    = "131072"
      PASSIVBOT_LIVE_MARKET_SNAPSHOT_MAX_AGE_MS = "30000"
      PASSIVBOT_PLAN_STALL_EXIT_S               = "1800"
    }
  }
  # pb-runner (pure-Rust) image of line 8, used only by bots whose runtime is
  # `rs` (/runtime <bot_id> rs). Enabled 2026-09-08: the image is in the
  # pb-runner ECR repo and the telebot + lambda binaries that parse `8rs` are
  # live (an older lambda binary given a table with this key fails at config
  # load).
  #
  # `v810` is a MOVING tag, unlike every other line here, and that is the
  # point: the passivbot images are cut once per upstream release, but
  # pb-runner is our own code and ships fixes far more often. The tag names
  # the passivbot VERSION LINE the image serves (v8.1.0); the runner-image
  # workflow re-points it on a promote, and ECS re-pulls it on
  # every task start, so shipping a fix is a build plus a bot restart -- no
  # apply here, no telebot-deploy. What still belongs in terraform is a new
  # version line (a v8.2.0 runner: its own tag, its own entry).
  #
  # The cost is that this file no longer records which build is running.
  # `pb-runner` logs `build=<git sha>` on its first line for that, and every
  # build also keeps an immutable `v810-<git sha>` tag to roll back to (RUNBOOK
  # "pb-runner runtime").
  #
  # 64 MiB measured, not guessed: the live bots peak at 29-37 MiB RSS, so it
  # keeps at least 1.7x. cpu 32: CPU, not memory, is what fills a host (see
  # `pbtb1`). A live bot averages an estimated 15-20 units and starts at 50-60
  # (host CPU around starts, 2026-12-24); below 128 the value is reserved for
  # placement without capping the start.
  "8rs" = { image_tag = "v810", memory = 64, cpu = 32, family_suffix = "-v8-rs", image_repo = "pb_runner", command = ["--live"] }
  # pb-runner image for line 8's paper bots (API key `paper`), which launch
  # only from here (`EngineLine::keeps_paper_apart`). An immutable tag, so a
  # build made for paper bots never moves `v810`; a new build is a new tag here
  # and in `pb_runner.protected_tags` (main.tf). No `--live`: a paper bot
  # trades its simulated account regardless (runner D45), and a real key could
  # only plan. Sized as `8rs`: hyperionx-paper peaks at 19 MiB (2026-12-24).
  "8rs-paper" = { image_tag = "v810-88eb836c66c8820c647f62413c4a2702e8e53278", memory = 64, cpu = 32, family_suffix = "-v8-rs-paper", image_repo = "pb_runner" }
  # pb-runner image of line 9 (`v900`, moving like `v810`). With `--live` a
  # bot with a real key trades it, while a paper bot (API key `paper`) trades
  # its simulated account regardless (runner D35, D53). 384 MiB is about twice
  # what a live bot's shadow peaked at (174 MB with 17 coins, 2026-12-24).
  # Paper bots launch here only while there is no `9rs-paper` entry.
  "9rs" = { image_tag = "v900", memory = 384, shared_closes = true, family_suffix = "-v9-rs", image_repo = "pb_runner", command = ["--live"] }
  # The build line 9's rs paper bots launch on, pinned like `8rs-paper`, so an
  # update for them never moves `v900`. It mounts the same shared closes.
  "9rs-paper" = { image_tag = "v900-88eb836c66c8820c647f62413c4a2702e8e53278", memory = 384, shared_closes = true, family_suffix = "-v9-rs-paper", image_repo = "pb_runner" }
  # The self-built engine's line 1 (engine/crates/engine-live, built by the
  # engine-image workflow into the pb-runner repo under the moving tag
  # `pbtb1`). Launched for a config with `engine: {name: "pbtb", major: 1}`,
  # whatever the bot's runtime. It trades paper accounts (API key `paper`),
  # and a real key only under a config with `live.real_money` (else exit 24).
  # 48 MiB measured, not guessed: a
  # strategy naming its symbols fetches only those, and toptrading-paper (3
  # symbols) runs at 10 MB cgroup / 21.6 MiB peak RSS (heartbeat `mem_mb`,
  # 2026-12-16), so 48 keeps 2x over the peak. A whole-market strategy (all
  # ~846 perps warmed up) needs about 128 and does not fit this line.
  # cpu 32: it wakes once a minute, and CPU, not memory, is what fills a host:
  # at the default 128, 16 such tasks reserve all of a t4g.medium's CPU and
  # 768 MiB of its memory.
  "pbtb1" = { image_tag = "pbtb1", memory = 48, cpu = 32, family_suffix = "-pbtb1", image_repo = "pb_runner" }
  # The build the line's paper bots launch on, pinned like `8rs-paper`, so an
  # update for them never moves `pbtb1`.
  "pbtb1-paper" = { image_tag = "pbtb1-88eb836c66c8820c647f62413c4a2702e8e53278", memory = 48, cpu = 32, family_suffix = "-pbtb1-paper", image_repo = "pb_runner" }
}

# pb-runner shadow runs (P5.2): dry-run tasks watching a live bot's account,
# config and key, planning what they would do and logging only. See
# passivbot-shadow.tf for why they are not engine entries and must be launched
# without RunTask overrides.
#
# A shadow runs the pb-runner image of its `line` ("8rs" default, or "9rs"),
# which refuses a config of another line at startup. A shadow is only worth running beside a bot on the py
# runtime; once that bot runs rs, its shadow is rs-against-rs and comes out of
# this map.
passivbot_shadows = {
  # rs against py on one shared v8 config: paper2 runs runtime=py.
  #
  # paper2's account is small (~42 USDT), so its orders sit near the exchange
  # minimum. That is a property of the account, not of either runtime.
  paper2 = { user_id = "5351347639", bot_id = "467146583" }
}

log_retention_days = 30

s3_bucket_name = "bot-configs"

# --- MCP endpoint -----------------------------------------------------------
# A Lambda Function URL open to the internet. With an issuer set there is no
# shared bearer at all: every caller presents a token from AuthKit, and a
# subject with no identity row is refused rather than given an account.
# mcp_user_id lives in the gitignored allowlist tfvars.
mcp_http_enabled = true
mcp_issuer       = "https://growing-starlight-99-staging.authkit.app"

# The OAuth *client* half, used only by the account-linking flow. The secret is
# not here: Terraform holds the SSM parameter, never its value.
link_client_id = "client_01M221M345JQQ6ASA7X68S5ZT4"

# The web console's origin. Only pages served from here may call /api/v1 from a
# browser; the bearer check is what guards the data.
web_origins = ["https://iengai.github.io"]

# The bot the console's "Bind Telegram" deep link opens (t.me/<username>?start=<token>).
telegram_bot_username = "fkkkkkbot"
