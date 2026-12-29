# Applies against mocks only, because ignore_changes takes effect once the host exists in state.
mock_provider "aws" {
  mock_data "aws_availability_zones" {
    defaults = { names = ["us-east-1a", "us-east-1b"] }
  }
  mock_data "aws_partition" {
    defaults = { partition = "aws" }
  }
  mock_data "aws_caller_identity" {
    defaults = { account_id = "111111111111" }
  }
  mock_data "aws_ssm_parameter" {
    defaults = { value = "ami-running" }
  }
  mock_data "aws_iam_policy_document" {
    defaults = { json = "{\"Version\":\"2012-10-17\",\"Statement\":[]}" }
  }
  mock_resource "aws_kms_key" {
    defaults = { arn = "arn:aws:kms:us-east-1:111111111111:key/00000000-0000-4000-8000-000000000000" }
  }
  mock_resource "aws_sns_topic" {
    defaults = { arn = "arn:aws:sns:us-east-1:111111111111:indus-optimized-alerts" }
  }
  mock_resource "aws_s3_bucket" {
    defaults = { arn = "arn:aws:s3:::indus-optimized-artifacts-111111111111" }
  }
  mock_resource "aws_secretsmanager_secret" {
    defaults = { arn = "arn:aws:secretsmanager:us-east-1:111111111111:secret:indus-optimized/test-AbCdEf" }
  }
}

variables {
  alert_email_addresses = ["on-call@example.com"]
  account_id            = "111111111111"
  vpc_cidr              = "10.52.0.0/16"
  preview_domain_name   = "optimized.indus.example.com"
  ecr_repository_arns = {
    platform-api = "arn:aws:ecr:us-east-1:111111111111:repository/indus-optimized/platform-api"
  }
}

run "create_host" {
  command = apply
}

run "newer_base_image_keeps_the_running_host" {
  command = plan
  override_data {
    target = data.aws_ssm_parameter.al2023
    values = { value = "ami-newer" }
  }
  assert {
    condition     = data.aws_ssm_parameter.al2023.value == "ami-newer" && aws_instance.host.ami == "ami-running"
    error_message = "A newer base image must not replace the running host."
  }
}
