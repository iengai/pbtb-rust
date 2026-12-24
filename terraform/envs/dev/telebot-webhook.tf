// terraform/envs/dev/telebot-webhook.tf
//
// The Telegram bot as a Lambda behind a Function URL. Telegram pushes each
// update to it, so the bot needs no host of its own and stays off the NAT
// instance, the sole egress for trading traffic.
//
// Applying this serves nobody yet: Telegram pushes here only once the webhook
// is set (docs/deployment/telebot.md § Switching between the two).
//
// The URL is open to the internet (Telegram cannot sign requests for IAM). What
// admits a request is the secret Telegram sends with every update, compared
// inside the function before anything is read from the body.

locals {
  telebot_webhook_secret_param = "/${var.project}/${var.env}/telebot/webhook-secret"
}

resource "aws_ssm_parameter" "telebot_webhook_secret" {
  name        = local.telebot_webhook_secret_param
  description = "Secret Telegram sends with every update pushed to the telebot webhook"
  type        = "SecureString"
  value       = "REPLACE_ME" # placeholder, refused by the function; set with: pbtb_ops.py telegram-webhook new-secret

  lifecycle {
    ignore_changes = [value] # real value is managed out-of-band, not by Terraform
  }

  tags = var.common_tags
}

module "lambda_telebot_webhook" {
  source = "../../modules/lambda/base"

  project     = var.project
  env         = var.env
  common_tags = var.common_tags

  function_name  = "telebot-webhook"
  bootstrap_path = "${path.root}/../../../target/lambda/telebot_webhook/bootstrap"
  architecture   = "x86_64"
  code_s3_bucket = module.lambda_code_bucket.bucket_name

  # Above the 30 s a handler may run (HANDLER_DEADLINE), with room for a cold
  # start and the sender lookup before it: a Run cut off between its start-lock
  # claim and the task-id attach leaves the bot `starting` until the claim is
  # stale.
  timeout_seconds = 60
  # CPU follows memory, and a cold start is mostly TLS handshakes and SDK setup.
  memory_mb = 512

  environment_variables = {
    ENV = var.env

    APP__SENTRY__DSN         = var.sentry_dsn
    APP__SENTRY__ENVIRONMENT = var.env

    APP__DYNAMODB__REGION     = var.region
    APP__DYNAMODB__TABLE_NAME = module.dynamodb.bots_table_name

    APP__S3__REGION       = var.region
    APP__S3__BUCKET_NAME  = module.s3_bucket.bucket_name
    APP__S3__ENDPOINT_URL = "https://s3.${var.region}.amazonaws.com"

    APP__ECS__REGION                      = var.region
    APP__ECS__CLUSTER_ARN                 = module.ecs.cluster_arn
    APP__ECS__TD_PASSIVBOT_BY_ENGINE      = local.td_passivbot_by_engine
    APP__ECS__TD_PASSIVBOT_CONTAINER_NAME = var.passivbot_container_name

    APP__TELEGRAM__SITE_URL             = var.site_url
    APP__TELEGRAM__TOKEN_PARAM          = local.telebot_token_param
    APP__TELEGRAM__WEBHOOK_SECRET_PARAM = local.telebot_webhook_secret_param
  }
}

resource "aws_lambda_function_url" "telebot_webhook" {
  function_name      = module.lambda_telebot_webhook.function_name
  authorization_type = "NONE"
}

# The InvokeFunction half of a public function URL, limited to calls that arrive
# through the URL; mcp-http.tf says why both halves are needed.
resource "aws_lambda_permission" "telebot_webhook_invoke" {
  statement_id             = "FunctionURLInvokeAllowPublicAccess"
  action                   = "lambda:InvokeFunction"
  function_name            = module.lambda_telebot_webhook.function_name
  principal                = "*"
  invoked_via_function_url = true
}

resource "aws_iam_role_policy" "telebot_webhook_app" {
  name = "${var.project}-${var.env}-telebot-webhook-app"
  role = module.lambda_telebot_webhook.role_name

  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Sid    = "DynamoDB"
        Effect = "Allow"
        Action = [
          "dynamodb:GetItem", "dynamodb:PutItem", "dynamodb:UpdateItem",
          "dynamodb:DeleteItem", "dynamodb:Query"
        ]
        Resource = [local.dynamodb_table_arn, "${local.dynamodb_table_arn}/index/*"]
      },
      {
        Sid    = "S3Configs"
        Effect = "Allow"
        Action = [
          "s3:GetObject", "s3:GetObjectVersion", "s3:ListBucket",
          "s3:PutObject", "s3:DeleteObject"
        ]
        Resource = [local.s3_bucket_arn, "${local.s3_bucket_arn}/*"]
      },
      {
        Sid      = "EcsRunTasks"
        Effect   = "Allow"
        Action   = ["ecs:RunTask", "ecs:StopTask", "ecs:DescribeTasks", "ecs:ListTasks"]
        Resource = "*"
        Condition = {
          ArnEquals = { "ecs:cluster" = local.ecs_cluster_arn }
        }
      },
      {
        Sid      = "EcsDescribe"
        Effect   = "Allow"
        Action   = ["ecs:DescribeTaskDefinition", "ecs:DescribeClusters"]
        Resource = "*"
      },
      {
        Sid      = "PassTaskRoles"
        Effect   = "Allow"
        Action   = "iam:PassRole"
        Resource = [module.task_base.task_execution_role_arn, module.task_base.task_role_arn]
        Condition = {
          StringEquals = { "iam:PassedToService" = "ecs-tasks.amazonaws.com" }
        }
      },
      {
        Sid      = "ReadOwnParameters"
        Effect   = "Allow"
        Action   = ["ssm:GetParameter"]
        Resource = [aws_ssm_parameter.telebot_token.arn, aws_ssm_parameter.telebot_webhook_secret.arn]
      },
      {
        Sid      = "DecryptParameters"
        Effect   = "Allow"
        Action   = ["kms:Decrypt"]
        Resource = "*"
        Condition = {
          StringEquals = { "kms:ViaService" = "ssm.${var.region}.amazonaws.com" }
        }
      }
    ]
  })
}

output "telebot_webhook_url" {
  description = "Where Telegram pushes updates; registered by `pbtb_ops.py telegram-webhook on`"
  value       = aws_lambda_function_url.telebot_webhook.function_url
}
