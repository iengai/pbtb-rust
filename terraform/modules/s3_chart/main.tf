# terraform/modules/s3_chart/main.tf
# Private bucket for the per-bot return-curve JSON and the recorded trades of
# real accounts. No public access: the collector Lambda writes and the API
# function reads each tenant's series and trades for its owner, both via their own IAM roles. The one prefix that leaves the
# bucket is `public/`, the showcase artifacts and the template catalogue's
# audience overlay, read through the showcase CDN
# (whose bucket policy lives beside the distribution, envs/dev/showcase-cdn.tf);
# every other prefix stays closed.
resource "aws_s3_bucket" "this" {
  bucket = var.bucket_name

  tags = merge(
    var.common_tags,
    { Name = var.bucket_name }
  )
}

resource "aws_s3_bucket_public_access_block" "this" {
  bucket = aws_s3_bucket.this.id

  block_public_acls       = true
  ignore_public_acls      = true
  block_public_policy     = true
  restrict_public_buckets = true
}

resource "aws_s3_bucket_versioning" "this" {
  bucket = aws_s3_bucket.this.id
  versioning_configuration {
    status = "Enabled"
  }
}

resource "aws_s3_bucket_server_side_encryption_configuration" "this" {
  bucket = aws_s3_bucket.this.id
  rule {
    apply_server_side_encryption_by_default {
      sse_algorithm = "AES256"
    }
  }
}

resource "aws_s3_bucket_ownership_controls" "this" {
  bucket = aws_s3_bucket.this.id
  rule {
    object_ownership = "BucketOwnerEnforced"
  }
}

# A month of recorded trades is rewritten whole with every new trade, so its
# replaced versions are kept for a week only. No other prefix expires.
resource "aws_s3_bucket_lifecycle_configuration" "this" {
  bucket = aws_s3_bucket.this.id

  rule {
    id     = "expire-replaced-trade-months"
    status = "Enabled"

    filter {
      prefix = var.fills_prefix
    }

    noncurrent_version_expiration {
      noncurrent_days = 7
    }
  }

  depends_on = [aws_s3_bucket_versioning.this]
}
