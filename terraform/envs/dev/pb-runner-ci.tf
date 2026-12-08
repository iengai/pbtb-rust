# ---------------------------------------------------------------------------
# GitHub Actions OIDC role for the pb-runner image build.
#
# The `runner-image` workflow builds pb-runner (runner/, the pure-Rust `rs`
# runtime) as a linux/arm64 image and pushes it to the `pb-runner` ECR repo.
# The role is its own, not telebot's gh_build, because what it pushes is the
# live trading image: only this workflow's secret names it, and all it may do
# is push to and read that one repository (the read is the workflow's binary
# comparison against the live tag).
#
# The OIDC provider + `github_oidc_arn` local live in telebot.tf. Only the
# `main` branch ref of var.github_repo can assume it, like every other CI role
# here; this repository is public, so that is what keeps forks and pull
# requests out.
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
        StringLike   = { "token.actions.githubusercontent.com:sub" = "repo:${var.github_repo}:ref:refs/heads/main" }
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
  description = "Set as the PB_RUNNER_BUILD_ROLE_ARN secret of this repo (read by runner-image.yml)."
  value       = aws_iam_role.gh_pb_runner_build.arn
}
