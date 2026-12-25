variable "project" {
  description = "Project name"
  type        = string
}

variable "env" {
  description = "Environment name"
  type        = string
}

variable "region" {
  description = "AWS region"
  type        = string
}

variable "common_tags" {
  description = "Common tags for all resources"
  type        = map(string)
  default     = {}
}

variable "execution_role_arn" {
  description = "ECS task execution role ARN"
  type        = string
}

variable "task_role_arn" {
  description = "ECS task role ARN"
  type        = string
}

variable "container_name" {
  description = "Container name"
  type        = string
  default     = "passivbot-container"
}

variable "container_image" {
  description = "Container image URI"
  type        = string
  default     = "your-registry/passivbot:v7.12.0-arm64"
}

variable "log_retention_days" {
  description = "CloudWatch log retention in days"
  type        = number
  default     = 30
}

variable "port_mappings" {
  description = "Container port mappings"
  type = list(object({
    containerPort = number
    hostPort      = number
    protocol      = string
  }))
  default = [{
    containerPort = 8080
    hostPort      = 0
    protocol      = "tcp"
  }]
}

variable "s3_bucket_name" {
  description = "S3 bucket name for file downloads"
  type        = string
}

variable "family_suffix" {
  description = "Appended to the task-definition family (and log group) so each passivbot engine line has its own family, e.g. \"-v8\". The line that inherited the original family keeps \"\"."
  type        = string
  default     = ""
}

variable "command" {
  description = "Container command override (the `command` of the container definition). null keeps the image's own entrypoint/cmd, as the passivbot image needs; the pb-runner image takes [\"--live\"] to trade (without it it only plans and logs, except on a paper account)."
  type        = list(string)
  default     = null
}

# USER_ID / BOT_ID are normally injected per launch by RunTask (telebot, and
# the restart lambda), so the definition carries the placeholder "required".
# A SHADOW task is the exception: it must carry them in the definition itself
# and be launched with NO overrides, because the restart lambda identifies a
# bot solely from the override environment
# (task_state_change_handler/event_handler.rs:52-88) and skips a task that has
# none. Launched with overrides instead, a shadow would register itself as the
# bot's current task -- the real bot's later stop would then read as
# superseded and go unrestarted, and an OOM of the shadow would relaunch it
# through the bot's own (live) engine line.
variable "user_id" {
  description = "USER_ID baked into the container definition; leave at \"required\" for a task launched with RunTask overrides."
  type        = string
  default     = "required"
}

variable "bot_id" {
  description = "BOT_ID baked into the container definition; leave at \"required\" for a task launched with RunTask overrides."
  type        = string
  default     = "required"
}

variable "extra_environment" {
  description = "Extra container environment for this engine line, name => value (e.g. glibc malloc tuning for a Python line)."
  type        = map(string)
  default     = {}
}

variable "cpu" {
  description = "CPU units for this engine line (1024 = one vCPU). From 128 up it is a hard cap on EC2, so a line whose process is CPU-bound at startup needs more than the default; below 128 it is only reserved."
  type        = number
  default     = 128
}

variable "memory" {
  description = "Task-level hard memory limit (MiB) for this engine line. Sized per engine: a newer passivbot can have a different RSS profile, so it must not inherit another line's number blindly."
  type        = number
  default     = 400
}

variable "shared_closes" {
  description = "Mount the host's volume of finalized 1m closes, which pb-runner's line-9 bots share so that a start does not download 90 days of them (runner D55)."
  type        = bool
  default     = false
}
