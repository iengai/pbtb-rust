# CloudWatch Log Group for this task type
resource "aws_cloudwatch_log_group" "main" {
  name              = "/ecs/${var.project}-${var.env}/passivbot${var.family_suffix}"
  retention_in_days = var.log_retention_days

  tags = merge(
    var.common_tags,
    {
      Name     = "${var.project}-${var.env}-passivbot${var.family_suffix}-logs"
      TaskType = "passivbot"
    }
  )
}

locals {
  closes_volume = "${var.project}-${var.env}-closes"
  # Created in the pb-runner image (runner/docker/Dockerfile).
  closes_dir = "/var/cache/pb-closes"
  closes_mount = var.shared_closes ? {
    mountPoints = [{ sourceVolume = local.closes_volume, containerPath = local.closes_dir, readOnly = false }]
  } : {}
}

# ECS Task Definition for Bot Processor
resource "aws_ecs_task_definition" "main" {
  family                   = "${var.project}-${var.env}-passivbot${var.family_suffix}"
  network_mode             = "bridge"
  requires_compatibilities = ["EC2"]
  # On EC2 the task-level cpu is a hard cap (CFS quota), not only a reservation,
  # and ECS takes no less than 128 there. A smaller value is set on the container
  # alone: reserved for placement, a weight under contention, uncapped otherwise.
  cpu = var.cpu < 128 ? null : var.cpu
  # Task-level hard limit, set per engine line. The v7 line's 400 MB came from an
  # observed peak (incl. startup) of ~357 MB on the heaviest bot (dual-sided
  # DollarDigger): ~12% headroom while keeping placement dense (~9 tasks/host on the
  # 3835 MiB t4g.medium). With task-level memory set, ECS reserves THIS value for
  # scheduling, so there is no overcommit.
  memory             = var.memory
  execution_role_arn = var.execution_role_arn
  task_role_arn      = var.task_role_arn

  # A Docker volume rather than a host path: a new one takes the ownership of
  # the image's directory, which the nonroot pb-runner must be able to write.
  # It outlives its tasks, not its host.
  dynamic "volume" {
    for_each = var.shared_closes ? [1] : []
    content {
      name = local.closes_volume
      docker_volume_configuration {
        scope         = "shared"
        autoprovision = true
        driver        = "local"
      }
    }
  }

  # `command` is merged in only when set: a null value would still be emitted
  # as `"command": null` and read as a diff against the registered definition.
  container_definitions = jsonencode([
    merge({
      name      = var.container_name
      image     = var.container_image
      cpu       = var.cpu
      essential = true
      # No container-level memory/memoryReservation: the single container is capped
      # by the task-level `memory` (400). The old memoryReservation (256, soft) was
      # ignored for placement anyway, since task-level memory drives the reservation.
      # No healthCheck: passivbot serves no HTTP endpoint, so the old curl
      # localhost:8000/health check always failed and marked tasks UNHEALTHY for no
      # reason. `essential = true` already stops the task if the process dies.

      portMappings = var.port_mappings

      logConfiguration = {
        logDriver = "awslogs"
        options = {
          awslogs-group         = aws_cloudwatch_log_group.main.name
          awslogs-region        = var.region
          awslogs-stream-prefix = "passivbot"
        }
      }

      environment = concat([
        {
          name  = "USER_ID"
          value = var.user_id
        },
        {
          name  = "BOT_ID"
          value = var.bot_id
        },
        {
          name  = "ENVIRONMENT"
          value = var.env
        },
        {
          name  = "PROJECT"
          value = var.project
        },
        {
          name  = "BUCKET"
          value = var.s3_bucket_name
        },
        ], var.shared_closes ? [{ name = "PB_SHARED_CLOSES", value = local.closes_dir }] : [],
      [for name, value in var.extra_environment : { name = name, value = value }])
    }, var.command == null ? {} : { command = var.command }, local.closes_mount)
  ])

  tags = merge(
    var.common_tags,
    {
      TaskType = "passivbot"
    },
    {
      # Derived from the image URI so the tag can never drift from what runs.
      Version = regex("[^:/]+$", var.container_image)
    }
  )
}