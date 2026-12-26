variable "region" {
  type        = string
  description = "AWS region"
  default     = "ap-northeast-1"
}


variable "profile" {
  type        = string
  description = "AWS CLI profile"
}

variable "project" {
  type = string
}

variable "env" {
  type = string
}


variable "vpc_cidr_block" {
  type        = string
  description = "VPC CIDR Block"
}


variable "azs" {
  type        = list(string)
  description = "availability zones"
}


variable "public_subnet_cidrs" {
  type        = list(string)
  description = "public subnet CIDR list"
}


variable "private_subnet_cidrs" {
  type        = list(string)
  description = "private subnet CIDR list"
}

variable "common_tags" {
  description = "Common tags to apply to all resources"
  type        = map(string)
  default     = {}
}

variable "ecs_cluster_name" {
  description = "Name of the ECS cluster"
  type        = string
}

variable "ecs_instance_type" {
  description = "EC2 instance type for ECS container instances"
  type        = string
}

variable "min_size" {
  description = "Minimum number of EC2 instances in the auto scaling group"
  type        = number
}

variable "max_size" {
  description = "Maximum number of EC2 instances in the auto scaling group"
  type        = number
}

variable "passivbot_engines" {
  description = "One task definition per ENGINE LINE (and runtime) a bot may launch on, keyed by the config's config_version major plus an optional runtime suffix: \"7\", \"8\" are the Python passivbot image of that line, \"8rs\" the pb-runner (Rust) image of line 8, \"8rs-paper\" the pb-runner image only line 8's paper bots launch on, \"pbtb<major>\" a line of the self-built engine (engine/), launched for a config with a top-level engine object whatever the bot's runtime, \"pbtb<major>-paper\" the image only its paper bots launch on. From line 9 on and for the self-built engine a paper entry is optional: without it paper bots share the line's entry. A passivbot bot launches on the entry matching its config's line and its own runtime attribute (py default / rs), so a strategy validated on v7 keeps running the v7 image after v8 is rolled out, and only bots explicitly moved to rs use pb-runner. image_tag: tag in the image_repo ECR repo. image_repo: module.ecr key of the repo the image lives in (default the passivbot-live repo; \"pb_runner\" for rs entries). command: container command override (pb-runner takes \"--live\" to trade; without it it only plans and logs, except on a paper account, which always trades its simulated account); null leaves the image's own entrypoint. shared_closes: mount the host volume of 1m closes the line-9 rs bots share. memory: the task's hard limit in MiB, sized per entry. cpu: CPU units (1024 = one vCPU), a hard cap on EC2 from 128 up, only reserved below that. environment: extra container env for the line. family_suffix: defaults to \"-v<key>\"; the line that inherited the original, unsuffixed family sets \"\" so its running tasks and log group are untouched."
  type = map(object({
    image_tag     = string
    memory        = optional(number, 400)
    cpu           = optional(number, 128)
    environment   = optional(map(string), {})
    family_suffix = optional(string)
    image_repo    = optional(string, "passivbot_v741")
    command       = optional(list(string))
    shared_closes = optional(bool, false)
  }))

  # The keys are parsed verbatim by the telebot and the lambda
  # (`EngineTaskDefinitions::parse`); a key outside `<major>[rs]`,
  # `<major>rs-paper` and `pbtb<major>[-paper]` would pass
  # `terraform validate` and only fail at their config load, taking the
  # auto-restart lambda down. Reject it at plan time instead.
  validation {
    condition     = alltrue([for k in keys(var.passivbot_engines) : can(regex("^([0-9]+(rs(-paper)?)?|pbtb[1-9][0-9]*(-paper)?)$", k))])
    error_message = "passivbot_engines keys must be <major>[rs] (e.g. \"7\", \"8\", \"8rs\"), <major>rs-paper (e.g. \"8rs-paper\") or pbtb<major>[-paper] (e.g. \"pbtb1\", \"pbtb1-paper\"); the telebot and lambda parse the table with exactly that syntax."
  }

  validation {
    condition     = alltrue([for e in values(var.passivbot_engines) : contains(["passivbot_v741", "pb_runner"], e.image_repo)])
    error_message = "passivbot_engines[*].image_repo must be a module.ecr key: \"passivbot_v741\" or \"pb_runner\"."
  }
}

variable "passivbot_container_name" {
  description = "Container name for the passivbot task (must match the RunTask container override used by telebot + lambda)"
  type        = string
  default     = "passivbot-container"
}

variable "log_retention_days" {
  type = number
}

variable "s3_bucket_name" {
  description = "S3 bucket name suffix"
  type        = string
  default     = "bot-configs"
}

variable "nat_instance_type" {
  description = "EC2 instance type for the NAT instance (also hosts the telebot container)"
  type        = string
  default     = "t4g.micro"
}

variable "telebot_image_tag" {
  description = "Image tag of the telebot image to provision on the NAT instance"
  type        = string
  default     = "latest"
}

variable "telebot_memory" {
  description = "Hard memory limit for the telebot container (docker --memory / --memory-swap)"
  type        = string
  default     = "256m"
}

variable "site_url" {
  description = "The web console (APP__TELEGRAM__SITE_URL): where the bot sends a sender no account has bound."
  type        = string
  default     = "https://iengai.github.io/pbtb-rust/"
}

variable "telegram_bot_username" {
  description = "The telebot's @username without the @ (APP__TELEGRAM__BOT_USERNAME), for the https://t.me/<username>?start=<token> deep link the web console hands out to bind a Telegram account. Empty hands out the token alone."
  type        = string
  default     = ""
}

variable "github_repo" {
  description = "GitHub repo (owner/name) allowed to assume the CI roles via OIDC"
  type        = string
  default     = "iengai/pbtb-rust"
}

variable "github_oidc_provider_arn" {
  description = "Existing GitHub OIDC provider ARN. Empty string = create the provider here."
  type        = string
  default     = ""
}
# ---- Temporary standby NAT (maintenance-window egress) ----
# Set both in terraform.tfvars, never with -var: every apply during the window
# must agree on them, or a scoped apply silently routes egress back onto the NAT
# it is busy destroying. Procedure: RUNBOOK.md, "Rebuilding the NAT without an
# egress outage".

variable "nat_standby_enabled" {
  description = "Create the temporary standby NAT instance. false outside a maintenance window."
  type        = bool
  default     = false
}

variable "nat_standby_instance_type" {
  description = "EC2 instance type for the standby NAT (packet forwarding only)"
  type        = string
  default     = "t4g.nano"
}

variable "nat_egress_active" {
  description = "Which NAT carries the private default route and the EIP: 'primary' or 'standby'"
  type        = string
  default     = "primary"
}

variable "mcp_http_enabled" {
  type        = bool
  default     = false
  description = <<-EOT
    Stand up the MCP Lambda Function URL. Off by default: the URL is open to the
    internet with a shared bearer as the only control, so it is created
    deliberately rather than carried along by an unrelated apply.
  EOT
}

variable "mcp_user_id" {
  type        = string
  default     = ""
  description = "The account the MCP endpoint's shared bearer acts as. Unused once mcp_issuer is set: each caller is then their own account."

  validation {
    condition     = !var.mcp_http_enabled || can(regex("^[0-9]+$", var.mcp_user_id))
    error_message = "mcp_user_id must be the numeric Telegram user id when mcp_http_enabled is true."
  }
}

variable "mcp_issuer" {
  type        = string
  default     = ""
  description = <<-EOT
    OAuth issuer whose tokens the MCP endpoint accepts, e.g.
    https://<project>.authkit.app. Empty keeps the shared-bearer transport, where
    one token stands for the whole deployment. Set, each caller is a person: the
    token's subject is resolved through the identity table and an unlinked
    subject is refused rather than given an account.
  EOT

  validation {
    condition     = var.mcp_issuer == "" || startswith(var.mcp_issuer, "https://")
    error_message = "mcp_issuer must be an https URL; tokens are only as trustworthy as the channel their keys arrive over."
  }
}

variable "link_client_id" {
  type        = string
  default     = ""
  description = <<-EOT
    OAuth client id for the account-linking flow. Empty hides the bot's "Link
    account" button and leaves the link routes unserved, so nobody is offered a
    dead end. Requires mcp_issuer: linking sends people there to authenticate,
    and the subject it records is the subject a token later presents.
  EOT
}

variable "sentry_dsn" {
  type        = string
  default     = ""
  sensitive   = true
  description = <<-EOT
    Where the binaries send ERROR events (APP__SENTRY__DSN). Empty leaves every
    binary logging only. Lives in the gitignored secrets.auto.tfvars: the key
    is not a credential, but anyone holding it can spend the project's event
    quota (the key is rate-limited on the Sentry side for that reason).
  EOT
}

variable "web_origins" {
  type        = list(string)
  default     = []
  description = <<-EOT
    Browser origins allowed to call the MCP function's REST surface (/api/v1),
    e.g. ["https://iengai.github.io"]. Empty leaves the Function URL without a
    CORS policy, so no browser page can call it at all; MCP clients and curl are
    unaffected either way. The bearer check inside the function is what
    protects the data; CORS only decides which pages a browser lets ask.
  EOT
}

variable "service_alert_user_id" {
  type        = string
  default     = ""
  description = <<-EOT
    The operator's user_id (the part after `user_id#` in its rows), whose
    Telegram chats hear when a task of an ECS service stops, such as the
    market recorder (market-recorder.tf). Empty sends no such message
    (APP__NOTIFY__SERVICE_ALERT_USER_ID of the task-state lambda).
  EOT
}
