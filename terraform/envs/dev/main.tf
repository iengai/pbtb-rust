terraform {
  required_version = ">= 1.13.0"
  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = "~> 6.28"
    }
  }

  # 远程状态存储：S3 后端（桶手工创建，不纳入本配置管理）
  # 使用 S3 原生锁 (use_lockfile)，无需 DynamoDB 锁表。
  # 注意：backend 块不支持变量插值，所有值必须写死。
  backend "s3" {
    bucket       = "pbtb-rust-tfstate-025418542265"
    key          = "envs/dev/terraform.tfstate"
    region       = "ap-northeast-1"
    profile      = "dev"
    encrypt      = true
    use_lockfile = true
  }
}

provider "aws" {
  region = var.region
  # 如果你使用了 profile：
  profile = var.profile
}

module "network" {
  source               = "../../modules/network"
  project              = var.project
  env                  = var.env
  region               = var.region
  vpc_cidr_block       = var.vpc_cidr_block
  azs                  = var.azs
  public_subnet_cidrs  = var.public_subnet_cidrs
  private_subnet_cidrs = var.private_subnet_cidrs
  tags                 = var.common_tags
  # Plain AL2023 arm64 (8 GB root), not the ECS-optimized image: the NAT is
  # not an ECS host, and its user_data installs docker itself. The ECS
  # image needs a 30 GB root volume (~$2.1/month extra).
  nat_ami = "ami-0d1f72b012ba277f5"

  nat_instance_type        = var.nat_instance_type
  nat_iam_instance_profile = aws_iam_instance_profile.telebot.name
  nat_user_data            = local.telebot_user_data

  # Maintenance-window egress. Off by default; see RUNBOOK.md.
  nat_standby_enabled       = var.nat_standby_enabled
  nat_standby_instance_type = var.nat_standby_instance_type
  nat_egress_active         = var.nat_egress_active
}

module "ecs" {
  source = "../../modules/ecs"

  project            = var.project
  env                = var.env
  common_tags        = var.common_tags
  private_subnet_ids = module.network.private_subnet_ids
  ecs_sg_id          = module.network.app_sg_id
  ec2_instance_type  = var.ecs_instance_type
  min_capacity       = var.min_size
  max_capacity       = var.max_size
  # The image the single ECS host currently runs. Changing it replaces that host
  # and every task on it; see the variable's own docs before touching it.
  ecs_ami = "ami-04e08e3365cdbba63"
}

module "task_base" {
  source = "../../modules/task-definitions/base"

  project     = var.project
  env         = var.env
  region      = var.region
  common_tags = var.common_tags
}

# Container image registries. passivbot-live pre-exists in AWS and is adopted
# into state (`import`) — never recreated.
# See terraform/envs/dev/RUNBOOK.md.
module "ecr" {
  source = "../../modules/ecr"
  tags   = var.common_tags

  repositories = {
    # Internal map key is left as `passivbot_v741` on purpose: it addresses the
    # imported live repo `passivbot-live` (force_delete=false). Renaming the key
    # would plan a destroy/recreate of that repo. The repo name is already
    # version-agnostic, so the key is just a stable internal handle.
    passivbot_v741 = {
      name                 = "passivbot-live" # pre-existing, non-conventional name
      image_tag_mutability = "MUTABLE"
      scan_on_push         = false # matches the live repo (clean import)
      force_delete         = false # live trading image — never auto-delete
    }
    # The pure-Rust runner image (runner/, built by the runner-image workflow),
    # selected per bot via the `rs` runtime; see var.passivbot_engines.
    pb_runner = {
      name                 = "pb-runner"
      image_tag_mutability = "MUTABLE"
      scan_on_push         = false
      force_delete         = false # live trading image — never auto-delete
      # Every build here pushes two immutable tags (`src-<line>-<hash>` +
      # `<line>-<git-sha>`, the runner-image workflow), so the repo would grow without a
      # bound. 20 images is well above the handful of builds between rollouts
      # and still leaves plenty of rollback targets; a task definition pins a
      # tag explicitly, so check what `passivbot_engines["8rs"].image_tag`
      # points at before ever lowering this.
      keep_last_images           = 20
      expire_untagged_after_days = 7
      # The moving tags of passivbot_engines' `rs` and `pbtb` lines: unpromoted builds
      # can push the live image past the newest 20. The paper-only lines
      # (`8rs-paper`, `9rs-paper`, `pbtb1-paper`) pin immutable tags instead,
      # protected here under the same names;
      # `pbtb1-16cac2a…` is the rollback build of `pbtb1-paper`;
      # `pbtb1-d48dc9d…` (engine 0.2.35) and `pbtb1-2aa32e9…` (0.2.33) are
      # the builds the bots on `pbtb1` run or go back to, kept whether or
      # not that tag sits on them. `rec` is the
      # market recorder's moving tag (market-recorder.tf).
      protected_tags = [
        "v810", "v900", "pbtb1", "rec",
        "v810-88eb836c66c8820c647f62413c4a2702e8e53278",
        "v900-88eb836c66c8820c647f62413c4a2702e8e53278",
        "pbtb1-2aa32e9832e4a1ac322f2ec64fb9e097d6eadb93",
        "pbtb1-d48dc9db9489175c293e357cdce5a7f11760790f",
        "pbtb1-16cac2a17f04bf5bbe7d827f0cf02402adec2dd8",
        "pbtb1-352867adf5265f882a7ac836f80a9c3302a54466",
      ]
    }
  }
}

# One task definition per passivbot engine line and runtime (see
# var.passivbot_engines). A bot is launched on the line its config targets and
# the runtime it is set to; mcp-http and the restart lambda both receive the
# whole table (local.td_passivbot_by_engine).
module "passivbot_task" {
  for_each = var.passivbot_engines
  source   = "../../modules/task-definitions/passivbot"

  project            = var.project
  env                = var.env
  region             = var.region
  common_tags        = var.common_tags
  execution_role_arn = module.task_base.task_execution_role_arn
  task_role_arn      = module.task_base.task_role_arn
  container_image    = "${module.ecr.repository_urls[each.value.image_repo]}:${each.value.image_tag}"
  command            = each.value.command
  memory             = each.value.memory
  cpu                = each.value.cpu
  # The self-built engine's paper line reads the turnover table in the market-data bucket.
  extra_environment = merge(each.value.environment, (startswith(each.key, "pbtb") && endswith(each.key, "-paper")) ? { MARKET_BUCKET = aws_s3_bucket.candles.bucket } : {})
  shared_closes     = each.value.shared_closes
  # coalesce() would skip an explicit "" (the original-family line), so test null.
  family_suffix      = each.value.family_suffix != null ? each.value.family_suffix : "-v${each.key}"
  log_retention_days = var.log_retention_days
  container_name     = var.passivbot_container_name

  s3_bucket_name = module.s3_bucket.bucket_name
}

locals {
  # "7=<arn>,8=<arn>,8rs=<arn>" -- what APP__ECS__TD_PASSIVBOT_BY_ENGINE carries;
  # the map key IS the table key (`<major>[rs]`, `<major>rs-paper` or
  # `pbtb<major>[-paper]`). HCL iterates a map in key order, so the string is stable
  # across applies.
  td_passivbot_by_engine = join(",", [
    for key, td in module.passivbot_task : "${key}=${td.task_definition_arn}"
  ])
}

# Preserve state across the module renames so the applies never read as a
# destroy+create of the wrapper. Chained: the pre-rename module became the single
# passivbot_task, which is now the "7" instance of the per-engine map -- the
# original family string is unchanged, so its running tasks are untouched.
moved {
  from = module.passivbot_v741_task
  to   = module.passivbot_task
}

moved {
  from = module.passivbot_task
  to   = module.passivbot_task["7"]
}

module "s3_bucket" {
  source = "../../modules/s3"

  project     = var.project
  env         = var.env
  common_tags = var.common_tags
  bucket_name = var.s3_bucket_name

  ecs_task_role_arn = module.task_base.task_role_arn
}

module "dynamodb" {
  source = "../../modules/dynamodb"

  project     = var.project
  env         = var.env
  common_tags = var.common_tags
}

module "lambda_task_state_change_handler" {
  source = "../../modules/lambda/task_state_change_handler"

  project     = var.project
  env         = var.env
  common_tags = var.common_tags

  environment_variables = {
    ENV = var.env
    # The lambda zip ships only the bootstrap (no config files), so DynamoDB
    # config must come from env. Point at the real regional table.
    APP__DYNAMODB__REGION     = var.region
    APP__DYNAMODB__TABLE_NAME = module.dynamodb.bots_table_name

    APP__SENTRY__DSN         = var.sentry_dsn
    APP__SENTRY__ENVIRONMENT = var.env

    # Who hears when an ECS service's task stops (the market recorder).
    APP__NOTIFY__SERVICE_ALERT_USER_ID = var.service_alert_user_id
  }

  ecs_region             = var.region
  ecs_cluster_arn        = module.ecs.cluster_arn
  td_passivbot_by_engine = local.td_passivbot_by_engine
  # The restart reads the bot's config to pick its engine line.
  bot_config_bucket_name = module.s3_bucket.bucket_name
  bot_config_bucket_arn  = "arn:aws:s3:::${module.s3_bucket.bucket_name}"
  # Pass the container name explicitly so the lambda's RunTask override targets
  # the same container as the task def + mcp-http (all from one source of truth).
  passivbot_container_name    = var.passivbot_container_name
  lambda_code_bucket          = module.lambda_code_bucket.bucket_name
  ecs_task_execution_role_arn = module.task_base.task_execution_role_arn
  ecs_task_role_arn           = module.task_base.task_role_arn
  dynamodb_table_arn          = module.dynamodb.bots_table_arn
  # Tells a bot's owner on Telegram when it stops and is not relaunched.
  telegram_token_param_name = aws_ssm_parameter.telebot_token.name
  telegram_token_param_arn  = aws_ssm_parameter.telebot_token.arn
}

module "lambda_code_bucket" {
  source = "../../modules/lambda/s3"

  common_tags = var.common_tags

  bucket_name = "${var.project}-${var.env}-lambda-code"
}