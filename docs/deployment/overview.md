# Deployment Overview

This system deploys through three independent surfaces. Each ships a different
piece, on a different mechanism, with a different blast radius. Know which one
you are touching before you touch it.

| Surface | What it ships | Mechanism | Touches the NAT? |
| --- | --- | --- | --- |
| Infra | All AWS resources (network, NAT, ECS, DynamoDB, S3, ECR, the Lambda's config/wiring) | `terraform` in `terraform/envs/dev` | Yes — a `user_data`/AMI change replaces it |
| Lambda code | `task_state_change_handler` bootstrap binary | `lambda-deploy` GitHub Actions workflow (`aws lambda update-function-code`, bypasses Terraform) | No |
| telebot | nothing: the Telegram bot has no deployment ([telebot](./telebot.md)) | — | No |
| Market recorder | `pbtb-rec` image (`pb-runner:rec`), one ECS service task | `recorder-image` (manual, moves `rec`), then the task's next start; the service itself is the targeted apply in `market-recorder.tf` | No |

Details per surface: [infra](./infra.md), [lambda](./lambda.md),
[telebot](./telebot.md). Environment-specific operational procedures:
[dev RUNBOOK](../../terraform/envs/dev/RUNBOOK.md).

## Golden safety rules

These are load-bearing. Read them before any deploy.

### 1. Never casually `terraform apply` the whole env

The NAT instance (`module.network.aws_instance.nat`, tag `Name=nat-instance`) is
the **sole egress for all trading traffic**. It carries
`user_data_replace_on_change = true` with no `ignore_changes`, so **any** change to
its bootstrap script or AMI makes `terraform apply` **destroy and recreate** it.

During the relaunch + cloud-init window all trading egress is blackholed (the
private route and EIP re-attach to the new instance in the same apply).

A `user_data`/AMI apply is a **maintenance-window operation**: quiesce trading
first (stop bots; nothing should need egress), apply, and verify egress before
resuming.

For everything else, **scope unrelated changes with `-target`** so an apply never
sweeps the NAT in by accident.

### 2. Build the Lambda bootstrap before any plan/apply in this env

The Lambda base module's `data.archive_file` (`terraform/modules/lambda/base/main.tf`)
zips each function's `target/lambda/<bin>/bootstrap` (`task_state_change_handler`,
`daily_pnl_snapshot`, `hl_candle_collector`, and `mcp_http` while it is enabled).
That data source is evaluated on **every** `terraform plan`, `apply`, or `import`
in `envs/dev` whose graph reaches the function; a scoped command needs only the
bootstraps of the modules its `-target`s reach. If one does not exist, the command
errors on the missing file. Build the Lambdas first.

### 3. Never let Terraform recreate the ECR repos

The image repos are managed by `module.ecr`; the live trading one was adopted into
state **without recreation**:

- `passivbot_v741` → `passivbot-live` (`scan_on_push=false`, `force_delete=false` —
  matches the live repo so the live trading image is never auto-deleted).

The live state references `module.ecr.*`, so the `module.ecr` code must be present
in **any** checkout used for `terraform apply`. If it is missing from config while
present in state, Terraform will try to **destroy and recreate** the repos —
destroying the live passivbot trading image. Apply only from a checkout that has
`module.ecr` (e.g. merge to `main` first). Never let Terraform recreate these repos.

## How each surface works

### Infra — Terraform (`terraform/envs/dev`)

State lives in the S3 backend (`bucket = pbtb-rust-tfstate-025418542265`,
`key = envs/dev/terraform.tfstate`, `region = ap-northeast-1`) with the S3-native
lock (`use_lockfile = true`, no DynamoDB lock table). Both the backend and the
provider use the `dev` AWS profile.

Terraform owns infrastructure and stable config: it registers passivbot task-def
revisions, and owns the Lambda's config/wiring (but not its code — see below).

### Lambda code — `lambda-deploy` workflow

`task_state_change_handler` ships code out-of-band via the `lambda-deploy` GitHub
Actions workflow (manual `workflow_dispatch`), **not** Terraform. The workflow
builds the bootstrap through the devcontainer's `lambda-export` Docker stage
(`rust:1.98-bookworm`, no symbol above GLIBC_2.34 = AL2023's glibc) and ships it with
`aws lambda update-function-code`. It never touches the env S3 state, the backend
lock, or the NAT.

Because of this, `aws_lambda_function.this` carries
`lifecycle { ignore_changes = [source_code_hash] }`: a CI-shipped binary is **not**
treated as drift and reverted on the next apply. To deploy Lambda code through
Terraform in an emergency, `-replace` the function.

## passivbot revision: every launcher in one apply

The restart lambda and `mcp-http` each carry the revisioned task-def ARNs baked at
`terraform apply`, and the apply that registers a revision deregisters the old one:
target both in it and check with `pbtb_ops.py engine-table-check`. See the
[dev RUNBOOK](../../terraform/envs/dev/RUNBOOK.md) for the full procedure.

## Recovery quick reference

- **Reverting a `user_data` change:** re-changes `user_data` → a second NAT
  replacement + egress blip. Maintenance window only.
