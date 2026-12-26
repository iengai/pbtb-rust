variable "common_tags" {
  type    = map(string)
  default = {}
}

variable "bucket_name" {
  type        = string
  description = "S3 bucket name for the return-curve JSON (must be globally unique)"
}

variable "fills_prefix" {
  type        = string
  description = "Key prefix of the recorded trades of real accounts, whose replaced versions expire"
}
