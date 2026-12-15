# ---------------------------------------------------------------------------
# GitHub Actions OIDC role for the pb-runner image build.
#
# The `runner-image` workflow builds pb-runner (runner/, the pure-Rust `rs`
# runtime) and the `engine-image` workflow the self-built engine
# (engine/crates/engine-live), each as a linux/arm64 image pushed to the
# `pb-runner` ECR repo; `recorder-image` pushes the market recorder (the
# non-trading `rec` tag) there too. The first two push trading images (a
# promote moves the tag every `rs` or `pbtb` bot pulls on start), so it trusts the `pb-runner-image` GitHub
# environment, not the main ref: a ref-scoped trust would admit every other
# workflow that runs on main with `id-token: write`. The environment's
# deployment branches are limited to main (a repository setting, not code),
# which keeps pull requests and forks out. All the role may do is push to and
# read that one repository; the read is the workflow's binary comparison.
#
# The OIDC provider + `github_oidc_arn` local live in telebot.tf.
# ---------------------------------------------------------------------------

resource "aws_iam_role" "gh_pb_runner_build" {
  name = "${var.project}-${var.env}-pb-runner-gh-build"

  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { Federated = local.github_oidc_arn }
      Action    = "sts:AssumeRoleWithWebIdentity"
      Condition = {
        StringEquals = { "token.actions.githubusercontent.com:aud" = "sts.amazonaws.com" }
        StringLike   = { "token.actions.githubusercontent.com:sub" = "repo:${var.github_repo}:environment:pb-runner-image" }
      }
    }]
  })

  tags = var.common_tags
}

resource "aws_iam_role_policy" "gh_pb_runner_build" {
  name = "ecr-push"
  role = aws_iam_role.gh_pb_runner_build.id

  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Sid      = "EcrAuth"
        Effect   = "Allow"
        Action   = "ecr:GetAuthorizationToken"
        Resource = "*"
      },
      {
        Sid    = "EcrPush"
        Effect = "Allow"
        Action = [
          "ecr:BatchCheckLayerAvailability",
          "ecr:InitiateLayerUpload",
          "ecr:UploadLayerPart",
          "ecr:CompleteLayerUpload",
          "ecr:PutImage",
          "ecr:BatchGetImage",
          "ecr:GetDownloadUrlForLayer",
          "ecr:DescribeImages"
        ]
        Resource = module.ecr.repository_arns["pb_runner"]
      }
    ]
  })
}

output "pb_runner_gh_build_role_arn" {
  description = "Set as the PB_RUNNER_BUILD_ROLE_ARN secret of the pb-runner-image environment (runner-image.yml, engine-image.yml, recorder-image.yml)."
  value       = aws_iam_role.gh_pb_runner_build.arn
}
