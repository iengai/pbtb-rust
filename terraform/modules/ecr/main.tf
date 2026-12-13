# ECR repositories for the project's container images (telebot, passivbot, ...).
# Encryption is left at the AWS default (AES256); add an encryption_configuration
# block only if a repo needs KMS, to avoid drift on imported repos.
resource "aws_ecr_repository" "this" {
  for_each = var.repositories

  name                 = each.value.name
  image_tag_mutability = each.value.image_tag_mutability
  force_delete         = each.value.force_delete

  image_scanning_configuration {
    scan_on_push = each.value.scan_on_push
  }

  tags = var.tags
}

# Expiry, only for repos that asked for it (see `keep_last_images` /
# `expire_untagged_after_days` / `protected_tags` in variables.tf). ECR applies
# rules in priority order and requires the `any` rule to come last. An image a
# higher-priority rule selects is never expired by a lower-priority one, which
# is how a protected tag survives the `any` rule: its own rule selects it and
# keeps more images than can ever carry the tag.
resource "aws_ecr_lifecycle_policy" "this" {
  for_each = {
    for k, v in var.repositories : k => v
    if v.keep_last_images != null || v.expire_untagged_after_days != null
  }

  repository = aws_ecr_repository.this[each.key].name

  # The two rules have different shapes (`countUnit` belongs to the untagged
  # rule only; ECR rejects it on an imageCountMoreThan rule), and putting both
  # in one `concat`/list makes Terraform unify the element types, which turns
  # every count into a string -- ECR then rejects the policy with "does not
  # match any allowed primitive type (allowed: [integer])". Encoding each rule
  # on its own keeps the numbers numbers.
  policy = "{\"rules\":[${join(",", compact(concat([
    each.value.expire_untagged_after_days == null ? "" : jsonencode({
      rulePriority = 1
      description  = "Expire untagged images after ${each.value.expire_untagged_after_days} days"
      selection = {
        tagStatus   = "untagged"
        countType   = "sinceImagePushed"
        countUnit   = "days"
        countNumber = each.value.expire_untagged_after_days
      }
      action = { type = "expire" }
    })],
    # One rule per protected tag: a rule whose tagPatternList holds several
    # tags selects only images carrying all of them, which no image does.
    [for i, tag in each.value.protected_tags : jsonencode({
      rulePriority = 2 + i
      description  = "Never expire ${tag}"
      selection = {
        tagStatus      = "tagged"
        tagPatternList = [tag]
        countType      = "imageCountMoreThan"
        countNumber    = 1
      }
      action = { type = "expire" }
    })],
    [each.value.keep_last_images == null ? "" : jsonencode({
      # 2 when no tag is protected, so those repos' policies stay as they are.
      rulePriority = 2 + length(each.value.protected_tags)
      description  = "Keep the newest ${each.value.keep_last_images} images"
      selection = {
        tagStatus   = "any"
        countType   = "imageCountMoreThan"
        countNumber = each.value.keep_last_images
      }
      action = { type = "expire" }
    })],
  )))}]}"
}
