// terraform/modules/lambda/task_state_change_handler/variables.tf
variable "project" {
  type        = string
  description = "Project name"
}

variable "env" {
  type        = string
  description = "Environment name"
}

variable "common_tags" {
  type        = map(string)
  default     = {}
  description = "Common tags"
}

variable "environment_variables" {
  type    = map(string)
  default = {}
}

variable "ecs_cluster_arn" {
  type        = string
  description = "ECS cluster ARN to filter ECS Task State Change events"
}

variable "ecs_region" {
  type        = string
  description = "ECS region for AWS SDK client"
}

variable "td_passivbot_by_engine" {
  type        = string
  description = "passivbot task definition per engine line, as <major>=<arn> pairs, comma-separated (envs/dev local.td_passivbot_by_engine). The restart launches on the line the bot's config targets."
}

variable "bot_config_bucket_name" {
  type        = string
  description = "Bucket holding <user_id>/<bot_id>/<bot_id>.json -- read on restart to pick the engine line"
}

variable "bot_config_bucket_arn" {
  type        = string
  description = "ARN of the bot-config bucket (GetObject grant)"
}

variable "passivbot_container_name" {
  description = "Container name for the passivbot task (must match the RunTask override)"
  type        = string
  default     = "passivbot-container"
}

variable "lambda_code_bucket" {
  type        = string
  description = "S3 bucket to store lambda zip for deployment"
}

variable "ecs_task_execution_role_arn" {
  type        = string
  description = "ECS task execution role ARN referenced by the task definition (executionRoleArn)"
}

variable "ecs_task_role_arn" {
  type        = string
  description = "ECS task role ARN referenced by the task definition (taskRoleArn)"
}

variable "dynamodb_table_arn" {
  type        = string
  description = "DynamoDB bots table ARN (Bot desired-state rows + observed-runtime rows)"
}

variable "telegram_token_param_name" {
  type        = string
  description = "SSM SecureString holding the telebot token, used to tell a bot's owner it stopped and was not relaunched"
}

variable "telegram_token_param_arn" {
  type        = string
  description = "ARN of telegram_token_param_name (GetParameter grant)"
}
