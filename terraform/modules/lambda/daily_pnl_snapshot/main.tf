// terraform/modules/lambda/daily_pnl_snapshot/main.tf
module "base" {
  source = "../base"

  project     = var.project
  env         = var.env
  common_tags = var.common_tags

  function_name  = "daily-pnl-snapshot"
  bootstrap_path = "${path.root}/../../../target/lambda/daily_pnl_snapshot/bootstrap"
  architecture   = "x86_64"
  code_s3_bucket = var.lambda_code_bucket

  # In-VPC so outbound Bybit calls egress via the NAT instance's fixed EIP (the
  # read-only keys are IP-whitelisted). S3/DynamoDB are reached over that same
  # egress; the volume is small, the five-minute trade refresh included.
  subnet_ids         = var.subnet_ids
  security_group_ids = var.security_group_ids

  # Routine runs are incremental (only new days since the stored state), so they
  # are quick; only a bot's FIRST run back-fills `backfill_days`. 900s (the Lambda
  # max) gives that first run headroom on an active account.
  timeout_seconds = 900
  memory_mb       = 256

  environment_variables = merge(
    var.environment_variables,
    {
      # The zip ships only the bootstrap, so all config comes from env.
      APP__DYNAMODB__REGION     = var.region
      APP__DYNAMODB__TABLE_NAME = var.dynamodb_table_name
      # Bot-configs bucket (holds api-keys.json). ENDPOINT_URL starting with
      # https://s3. tells the S3 client to use default AWS resolution.
      APP__S3__REGION           = var.region
      APP__S3__BUCKET_NAME      = var.config_bucket_name
      APP__S3__ENDPOINT_URL     = "https://s3.${var.region}.amazonaws.com"
      APP__BYBIT__BASE_URL      = var.bybit_base_url
      APP__BYBIT__BACKFILL_DAYS = tostring(var.backfill_days)
      # Where the per-bot return series (and private state) are written.
      APP__CHART__BUCKET_NAME = var.chart_bucket_name
      APP__CHART__KEY_PREFIX  = var.chart_key_prefix
      # Where the monthly job keeps the raw exchange history.
      APP__ARCHIVE__BUCKET_NAME = var.archive_bucket_name
    }
  )
}

# Enumerate bots (Scan, again at the end of a run to publish on current rows),
# read each bot's config-switch timeline (Query), and read each bot's account
# row (GetItem: only the operator's account has showcase artifacts).
resource "aws_iam_role_policy" "dynamodb" {
  name = "${var.project}-${var.env}-daily-pnl-snapshot-dynamodb"
  role = module.base.role_name

  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Sid      = "BotsTableRead"
        Effect   = "Allow"
        Action   = ["dynamodb:Scan", "dynamodb:Query", "dynamodb:GetItem"]
        Resource = var.dynamodb_table_arn
      }
    ]
  })
}

# Read each bot's api-keys.json from the bot-configs bucket; read/write the
# per-bot series, the recorded trades, the private incremental state and the private showcase copies
# on the separate chart bucket, write the public showcase artifacts, and
# remove a showcase artifact under its public prefix when a bot leaves the page.
resource "aws_iam_role_policy" "s3" {
  name = "${var.project}-${var.env}-daily-pnl-snapshot-s3"
  role = module.base.role_name

  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Sid      = "ReadApiKeys"
        Effect   = "Allow"
        Action   = ["s3:GetObject"]
        Resource = "arn:aws:s3:::${var.config_bucket_name}/*"
      },
      {
        # A paper bot's account is read from the bot's prefix: the engine's
        # fills are one object per day, found by listing, and a runtime's state
        # file the bot never wrote must read as NoSuchKey (an absence), not
        # AccessDenied (a fault).
        Sid      = "ListConfigs"
        Effect   = "Allow"
        Action   = ["s3:ListBucket"]
        Resource = "arn:aws:s3:::${var.config_bucket_name}"
      },
      {
        # GetObject is needed to read the accumulated per-bot state each run.
        Sid      = "ReadWriteChartData"
        Effect   = "Allow"
        Action   = ["s3:GetObject", "s3:PutObject"]
        Resource = "${var.chart_bucket_arn}/*"
      },
      {
        Sid      = "RemovePublicChartData"
        Effect   = "Allow"
        Action   = ["s3:DeleteObject"]
        Resource = "${var.chart_bucket_arn}/public/*"
      },
      {
        # ListBucket so a GetObject on a not-yet-existing state key returns a
        # clean 404 (NoSuchKey) rather than 403 — the first run then reads "no
        # state yet" as an absence, not a fault; the public prefix is listed to
        # find the artifacts of bots no longer public.
        Sid      = "ListChartBucket"
        Effect   = "Allow"
        Action   = ["s3:ListBucket"]
        Resource = var.chart_bucket_arn
      },
      {
        # No read and no delete: the job lists what a bot already has and
        # only adds months. Bucket versioning keeps any overwrite recoverable.
        Sid      = "WriteRawArchive"
        Effect   = "Allow"
        Action   = ["s3:PutObject"]
        Resource = "${var.archive_bucket_arn}/*"
      },
      {
        Sid      = "ListRawArchive"
        Effect   = "Allow"
        Action   = ["s3:ListBucket"]
        Resource = var.archive_bucket_arn
      }
    ]
  })
}

# Daily schedule. The handler acts only on detail-type "Scheduled Event"; any
# other invocation (e.g. the deploy smoke test) returns before any Bybit/S3 call.
resource "aws_cloudwatch_event_rule" "daily" {
  name                = "${var.project}-${var.env}-daily-pnl-snapshot"
  description         = "Daily trigger for the return-curve collector"
  schedule_expression = var.schedule_expression

  tags = var.common_tags
}

resource "aws_cloudwatch_event_target" "daily_to_lambda" {
  rule      = aws_cloudwatch_event_rule.daily.name
  target_id = "daily-pnl-snapshot"
  arn       = module.base.function_arn
}

resource "aws_lambda_permission" "allow_eventbridge_invoke" {
  statement_id  = "AllowExecutionFromEventBridgeDailySchedule"
  action        = "lambda:InvokeFunction"
  function_name = module.base.function_name
  principal     = "events.amazonaws.com"
  source_arn    = aws_cloudwatch_event_rule.daily.arn
}

# Monthly raw archive, on the same function. The constant input marks the job
# in `detail`; the handler routes on it and the daily rule's empty detail keeps
# the return-curve run.
resource "aws_cloudwatch_event_rule" "monthly_archive" {
  name                = "${var.project}-${var.env}-raw-archive"
  description         = "Monthly trigger for the raw exchange-history archive"
  schedule_expression = var.archive_schedule_expression

  tags = var.common_tags
}

resource "aws_cloudwatch_event_target" "monthly_archive_to_lambda" {
  rule      = aws_cloudwatch_event_rule.monthly_archive.name
  target_id = "raw-archive"
  arn       = module.base.function_arn
  input = jsonencode({
    "detail-type" = "Scheduled Event"
    source        = "aws.events"
    detail        = { job = "raw-archive" }
  })
}

resource "aws_lambda_permission" "allow_eventbridge_invoke_archive" {
  statement_id  = "AllowExecutionFromEventBridgeMonthlyArchive"
  action        = "lambda:InvokeFunction"
  function_name = module.base.function_name
  principal     = "events.amazonaws.com"
  source_arn    = aws_cloudwatch_event_rule.monthly_archive.arn
}

# The console's trade list of real accounts, every few minutes, and the daily
# BTC check behind its alerts, on the same function:
# only it leaves through the address the Bybit keys are bound to.
# A build without this job takes the event for the daily run, so the code
# ships before this rule is created, and the rule is disabled before the code
# is rolled back past it.
resource "aws_cloudwatch_event_rule" "live_fills" {
  name                = "${var.project}-${var.env}-live-fills"
  description         = "Refreshes the recorded trades of real accounts"
  schedule_expression = var.live_fills_schedule_expression

  tags = var.common_tags
}

resource "aws_cloudwatch_event_target" "live_fills_to_lambda" {
  rule      = aws_cloudwatch_event_rule.live_fills.name
  target_id = "live-fills"
  arn       = module.base.function_arn
  input = jsonencode({
    "detail-type" = "Scheduled Event"
    source        = "aws.events"
    detail        = { job = "live-fills" }
  })
}

resource "aws_lambda_permission" "allow_eventbridge_invoke_live_fills" {
  statement_id  = "AllowExecutionFromEventBridgeLiveFills"
  action        = "lambda:InvokeFunction"
  function_name = module.base.function_name
  principal     = "events.amazonaws.com"
  source_arn    = aws_cloudwatch_event_rule.live_fills.arn
}
