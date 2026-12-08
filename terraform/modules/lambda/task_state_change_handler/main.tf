// terraform/modules/lambda/task_state_change_handler/main.tf
module "base" {
  source = "../base"

  project     = var.project
  env         = var.env
  common_tags = var.common_tags

  function_name  = "task-state-change-handler"
  bootstrap_path = "${path.root}/../../../target/lambda/task_state_change_handler/bootstrap"
  architecture   = "x86_64"
  code_s3_bucket = var.lambda_code_bucket

  environment_variables = merge(
    var.environment_variables,
    {
      APP__ECS__REGION                      = var.ecs_region
      APP__ECS__CLUSTER_ARN                 = var.ecs_cluster_arn
      APP__ECS__TD_PASSIVBOT_BY_ENGINE      = var.td_passivbot_by_engine
      APP__ECS__TD_PASSIVBOT_CONTAINER_NAME = var.passivbot_container_name
      # Bot-config bucket: the restart reads the bot's config for its engine line.
      APP__S3__REGION       = var.ecs_region
      APP__S3__BUCKET_NAME  = var.bot_config_bucket_name
      APP__S3__ENDPOINT_URL = "https://s3.${var.ecs_region}.amazonaws.com"
      # The parameter name, not the token; read at cold start.
      APP__NOTIFY__TELEGRAM_TOKEN_PARAM = var.telegram_token_param_name
    }
  )
}

# Allow this Lambda to run ECS tasks and pass the task roles.
resource "aws_iam_role_policy" "ecs_run_task" {
  name = "${var.project}-${var.env}-task-state-change-handler-ecs-run-task"
  role = module.base.role_name

  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Sid    = "EcsRunTask"
        Effect = "Allow"
        Action = [
          "ecs:RunTask",
          "ecs:DescribeTasks",
          "ecs:DescribeTaskDefinition",
          "ecs:DescribeClusters"
        ]
        Resource = "*"
      },
      {
        Sid    = "PassEcsTaskRoles"
        Effect = "Allow"
        Action = [
          "iam:PassRole"
        ]
        Resource = [
          var.ecs_task_execution_role_arn,
          var.ecs_task_role_arn
        ]
        Condition = {
          StringEquals = {
            "iam:PassedToService" = "ecs-tasks.amazonaws.com"
          }
        }
      }
    ]
  })
}

# DynamoDB: read Bot desired-state and read/write observed-runtime rows; Query
# lists the account's identity rows to find the Telegram chats a stop
# notification goes to.
# UpdateItem is required by the OOM-restart path: reconcile_stopped_task claims the
# restart via the CAS lock (try_acquire_restart / attach_started_task /
# release_start), all of which are update_item. Without it those ops fail with
# AccessDenied (surfaced only as a generic "service error"), so a memory-related
# stop never auto-restarts and the runtime row is left stuck on `running`.
resource "aws_iam_role_policy" "dynamodb" {
  name = "${var.project}-${var.env}-task-state-change-handler-dynamodb"
  role = module.base.role_name

  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Sid      = "BotsTableRW"
        Effect   = "Allow"
        Action   = ["dynamodb:GetItem", "dynamodb:PutItem", "dynamodb:UpdateItem", "dynamodb:Query"]
        Resource = var.dynamodb_table_arn
      }
    ]
  })
}

# Bot configs: the restart path reads <user_id>/<bot_id>/<bot_id>.json to route
# the relaunch to the engine line the config targets. Read-only, this bucket only.
resource "aws_iam_role_policy" "bot_config_read" {
  name = "${var.project}-${var.env}-task-state-change-handler-bot-config-read"
  role = module.base.role_name

  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Sid      = "ReadBotConfig"
        Effect   = "Allow"
        Action   = ["s3:GetObject"]
        Resource = "${var.bot_config_bucket_arn}/*"
      }
    ]
  })
}

# The telebot token, read once at cold start for stop notifications.
resource "aws_iam_role_policy" "telegram_token_read" {
  name = "${var.project}-${var.env}-task-state-change-handler-telegram-token"
  role = module.base.role_name

  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Sid      = "ReadToken"
        Effect   = "Allow"
        Action   = ["ssm:GetParameter"]
        Resource = var.telegram_token_param_arn
      },
      {
        Sid      = "DecryptToken"
        Effect   = "Allow"
        Action   = ["kms:Decrypt"]
        Resource = "*"
        Condition = {
          StringEquals = { "kms:ViaService" = "ssm.${var.ecs_region}.amazonaws.com" }
        }
      }
    ]
  })
}

resource "aws_cloudwatch_event_rule" "ecs_task_state_change" {
  name        = "${var.project}-${var.env}-ecs-task-state-change"
  description = "Trigger task-state-change-handler on ECS task state change"

  event_pattern = jsonencode({
    "source" : ["aws.ecs"],
    "detail-type" : ["ECS Task State Change"],
    "detail" : merge(
      {
        "clusterArn" : [var.ecs_cluster_arn]
      },
      { "lastStatus" : ["RUNNING", "STOPPED"] }
    )
  })

  tags = var.common_tags
}

resource "aws_cloudwatch_event_target" "ecs_task_state_change_to_lambda" {
  rule      = aws_cloudwatch_event_rule.ecs_task_state_change.name
  target_id = "task-state-change-handler"
  arn       = module.base.function_arn
}

resource "aws_lambda_permission" "allow_eventbridge_invoke" {
  statement_id  = "AllowExecutionFromEventBridgeEcsTaskStateChange"
  action        = "lambda:InvokeFunction"
  function_name = module.base.function_name
  principal     = "events.amazonaws.com"
  source_arn    = aws_cloudwatch_event_rule.ecs_task_state_change.arn
}
