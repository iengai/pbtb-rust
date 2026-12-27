# ---------------------------------------------------------------------------
# Market data recorder (engine/crates/engine-recorder, binary `pbtb-rec`).
#
# One always-on task on the shared ECS pool that keeps the Bybit and
# Hyperliquid data that cannot be downloaded later (liquidations, ticker and
# asset-context snapshots, order book depth, the Hyperliquid leaderboard and
# its top accounts' positions) as gzip JSON lines under `live/` in the
# market-data bucket (hl-candles.tf). It trades nothing and holds no keys; its
# egress is the NAT, whose IP the live bots share, so its Bybit REST use stays
# near a tenth of the per-IP limit, and its order book requests stop for 15
# minutes when Bybit reports a rate limit.
#
# Kept alive by the service (desired_count 1: ECS starts a new task whenever
# one stops) and by the binary, which exits when a required dataset goes
# silent or uploads keep failing. The task is launched with no RunTask
# overrides, so the restart lambda and telebot never see it.
#
# The image is `pb-runner:rec`, moved by the recorder-image workflow; build it
# before the first apply. Apply (owner-run; the module.ecr change is only the
# lifecycle policy protecting `rec`, check the plan says so):
#   terraform apply \
#     -target=module.ecr \
#     -target=aws_cloudwatch_log_group.market_recorder \
#     -target=aws_iam_role.market_recorder \
#     -target=aws_iam_role_policy.market_recorder \
#     -target=aws_ecs_task_definition.market_recorder \
#     -target=aws_ecs_service.market_recorder
# ---------------------------------------------------------------------------

locals {
  market_recorder_name   = "${var.project}-${var.env}-market-recorder"
  market_recorder_prefix = "live/"
}

resource "aws_cloudwatch_log_group" "market_recorder" {
  name              = "/ecs/${var.project}-${var.env}/market-recorder"
  retention_in_days = var.log_retention_days
  tags              = var.common_tags
}

# A role of its own: the shared task role can read bot configs and API keys,
# which the recorder never needs.
resource "aws_iam_role" "market_recorder" {
  name = local.market_recorder_name
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { Service = "ecs-tasks.amazonaws.com" }
      Action    = "sts:AssumeRole"
    }]
  })
  tags = var.common_tags
}

resource "aws_iam_role_policy" "market_recorder" {
  name = "put-live-market-data"
  role = aws_iam_role.market_recorder.id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect   = "Allow"
      Action   = ["s3:PutObject"]
      Resource = "${aws_s3_bucket.candles.arn}/${local.market_recorder_prefix}*"
    }]
  })
}

resource "aws_ecs_task_definition" "market_recorder" {
  family                   = local.market_recorder_name
  network_mode             = "bridge"
  requires_compatibilities = ["EC2"]
  cpu                      = 128
  # The daily Hyperliquid leaderboard download (tens of MB of JSON) is the
  # peak; the rest of the day the process holds well under 64 MiB.
  memory             = 192
  execution_role_arn = module.task_base.task_execution_role_arn
  task_role_arn      = aws_iam_role.market_recorder.arn

  container_definitions = jsonencode([{
    name      = "recorder"
    image     = "${module.ecr.repository_urls["pb_runner"]}:rec"
    cpu       = 128
    essential = true
    logConfiguration = {
      logDriver = "awslogs"
      options = {
        awslogs-group         = aws_cloudwatch_log_group.market_recorder.name
        awslogs-region        = var.region
        awslogs-stream-prefix = "recorder"
      }
    }
    environment = [
      { name = "BUCKET", value = aws_s3_bucket.candles.bucket },
      { name = "PREFIX", value = local.market_recorder_prefix },
    ]
    # Room for the final flush on SIGTERM.
    stopTimeout = 60
  }])

  tags = var.common_tags
}

resource "aws_ecs_service" "market_recorder" {
  name            = local.market_recorder_name
  cluster         = module.ecs.cluster_arn
  task_definition = aws_ecs_task_definition.market_recorder.arn
  desired_count   = 1
  # Never two recorders at once: both would write every object twice.
  deployment_minimum_healthy_percent = 0
  deployment_maximum_percent         = 100

  capacity_provider_strategy {
    capacity_provider = "${var.project}-${var.env}-ec2-capacity-provider"
    weight            = 1
  }

  tags = var.common_tags
}
