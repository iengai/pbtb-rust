resource "aws_dynamodb_table" "bots" {
  name         = "${var.project}-${var.env}-bots"
  billing_mode = "PAY_PER_REQUEST"

  hash_key  = "pk"
  range_key = "sk"

  attribute {
    name = "pk"
    type = "S"
  }

  attribute {
    name = "sk"
    type = "S"
  }

  # `false` selects the AWS owned key, not an unencrypted table: DynamoDB always
  # encrypts at rest. `true` is the account's `aws/dynamodb` key, whose KMS
  # requests are billed for every caller that keeps the table in use. The block
  # stays because the provider reads a missing one as "keep the current key".
  server_side_encryption {
    enabled = false
  }

  # Only the link flow's tickets and the Telegram bot's chat state and update
  # claims carry `expires_at`; no other row shape has the attribute, so enabling
  # this cannot reach a bot, a config or a runtime record. Deletion lags by up to
  # 48 hours, so it is a sweeper, not the expiry check: tickets and chat state
  # check expiry on read, and an update claim holds until its row is swept.
  ttl {
    attribute_name = "expires_at"
    enabled        = true
  }

  point_in_time_recovery {
    enabled = true
  }

  tags = merge(
    var.common_tags,
    {
      Name    = "${var.project}-${var.env}-bots"
      Project = var.project
      Env     = var.env
    }
  )
}
