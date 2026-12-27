# ---------------------------------------------------------------------------
# What the Telegram bot's deployment leaves in place. The bot itself has no
# deployment (docs/deployment/telebot.md); this file holds the bot token the
# task-state lambda sends stop notifications with, the NAT host's role and
# user_data, and the GitHub OIDC provider the CI roles share.
#
# Cycle avoidance: anything feeding `module.network` (which `module.ecs` depends
# on) must not transitively depend on the network module. The ECS cluster ARN is
# therefore built from a known naming convention instead of `module.ecs`.
# ---------------------------------------------------------------------------

data "aws_caller_identity" "current" {}

locals {
  telebot_name        = "${var.project}-${var.env}-telebot"
  telebot_token_param = "/${var.project}/${var.env}/telebot/teloxide-token"

  # Built by convention (matches aws_ecs_cluster.main.name = "$${project}-$${env}-cluster")
  # to avoid a network -> ecs -> network dependency cycle.
  ecs_cluster_arn = "arn:aws:ecs:${var.region}:${data.aws_caller_identity.current.account_id}:cluster/${var.project}-${var.env}-cluster"

  # DynamoDB table created by module.dynamodb is "$${project}-$${env}-bots".
  dynamodb_table_name = "${var.project}-${var.env}-bots"
  dynamodb_table_arn  = "arn:aws:dynamodb:${var.region}:${data.aws_caller_identity.current.account_id}:table/${local.dynamodb_table_name}"

  s3_bucket_arn = "arn:aws:s3:::${module.s3_bucket.bucket_name}"

  # The NAT host's bootstrap. It still installs the telebot unit, which finds no
  # /etc/telebot/telebot.env on a new host and exits; the text stays as it is
  # because any change to user_data replaces the sole egress for trading traffic.
  telebot_user_data = templatefile("${path.module}/telebot-userdata.sh.tftpl", {
    nat_setup_script = file("${path.module}/../../modules/network/nat-userdata-al2023.sh")
  })
}

# --- Telegram bot token (set the real value out-of-band; never in TF state) ---
resource "aws_ssm_parameter" "telebot_token" {
  name        = local.telebot_token_param
  description = "TELOXIDE_TOKEN for the pbtb-rust telebot"
  type        = "SecureString"
  value       = "REPLACE_ME" # placeholder; set with: aws ssm put-parameter --overwrite ...

  lifecycle {
    ignore_changes = [value] # real value is managed out-of-band, not by Terraform
  }

  tags = var.common_tags
}

# --- IAM role / instance profile for the NAT host (SSM access to the host) ---
resource "aws_iam_role" "telebot" {
  name = "${local.telebot_name}-nat-role"

  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Action    = "sts:AssumeRole"
      Effect    = "Allow"
      Principal = { Service = "ec2.amazonaws.com" }
    }]
  })

  tags = var.common_tags
}

# SSM core (makes the host SSM-manageable)
resource "aws_iam_role_policy_attachment" "telebot_ssm_core" {
  role       = aws_iam_role.telebot.name
  policy_arn = "arn:aws:iam::aws:policy/AmazonSSMManagedInstanceCore"
}

resource "aws_iam_instance_profile" "telebot" {
  name = "${local.telebot_name}-nat-profile"
  role = aws_iam_role.telebot.name

  tags = var.common_tags
}

output "telebot_token_ssm_parameter" {
  description = "Set the real Telegram token here (SecureString)"
  value       = aws_ssm_parameter.telebot_token.name
}

# --- GitHub Actions OIDC provider, shared by every CI role ---
resource "aws_iam_openid_connect_provider" "github" {
  count          = var.github_oidc_provider_arn == "" ? 1 : 0
  url            = "https://token.actions.githubusercontent.com"
  client_id_list = ["sts.amazonaws.com"]
  # AWS no longer validates this for the GitHub provider, but the field is required.
  thumbprint_list = [
    "6938fd4d98bab03faadb97b34396831e3780aea1",
    "1c58a3a8518e8759bf075b76b750d4f2df264fcd",
  ]
  tags = var.common_tags
}

locals {
  github_oidc_arn = var.github_oidc_provider_arn != "" ? var.github_oidc_provider_arn : one(aws_iam_openid_connect_provider.github[*].arn)
}
