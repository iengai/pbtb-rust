"""Every launcher of the engine table is re-applied and checked together.

    python -m unittest scripts/ops/tests/test_engine_consumers.py
"""
from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import engine_consumers  # noqa: E402
import pbtb_ops  # noqa: E402

ARN = "arn:aws:ecs:ap-northeast-1:1:task-definition/"
FAKE_TF = '''
# module "commented_out" { x = local.td_table }
locals {
  td_table = join(",", [for k, td in module.passivbot_task : "${k}=${td.task_definition_arn}"])
  families = join(",", [for k, td in module.passivbot_task : "${k}=${td.task_definition_family}"])
  derived  = "FAMILIES=${local.families}"
  unrelated = "x"
}

module "passivbot_task" {
  for_each = var.engines
  source   = "../../modules/task-definitions/passivbot"
}

module "launcher" {
  source = "./x"
  table  = local.td_table
}

resource "aws_ssm_parameter" "base_env" {
  name  = "/p/base-env"
  value = local.derived
}

resource "aws_iam_policy" "doc" {
  description = <<-EOT
    braces { that do not balance, and "a quote
  EOT
  policy = local.unrelated
}

module "after_heredoc" {
  table = local.td_table // a trailing comment { with a brace
}

module "only_a_comment" {
  # local.td_table
  x = "local.td_tables_is_another_name"
}

data "aws_iam_policy_document" "reads" {
  x = local.td_table
}

output "table" {
  value = local.td_table
}

module "hash_in_interpolation" {
  x = "${join("#", [for k, td in module.passivbot_task : k])}"
}

module "brace_in_nested_string" {
  x = "${lookup(var.m, "}")}"
  y = local.td_table
}

locals {
  multi = (
    var.a
    == var.b
  ) ? local.td_table : ""
}

module "via_multi" {
  x = local.multi
}

locals { one_line = module.passivbot_task }

module "via_one_line" {
  x = local.one_line
}

resource "aws_iam_policy" "heredoc_arg" {
  policy = format("%s", <<EOT
{ unbalanced
EOT
  )
}

module "after_heredoc_arg" {
  x = local.td_table
}
'''


class ConsumerScanTest(unittest.TestCase):
    def scan(self, text: str) -> set[str]:
        with tempfile.TemporaryDirectory() as d:
            Path(d, "main.tf").write_text(text, encoding="utf-8")
            return engine_consumers.consumers(Path(d))

    def test_direct_derived_and_transitive_locals_are_followed(self):
        self.assertEqual(self.scan(FAKE_TF),
                         {"module.launcher", "aws_ssm_parameter.base_env", "module.after_heredoc",
                          "module.hash_in_interpolation", "module.brace_in_nested_string",
                          "module.via_multi", "module.via_one_line", "module.after_heredoc_arg"})

    def test_the_real_env_matches_what_the_check_reads(self):
        # A new consumer in terraform fails here until pbtb_ops reads its table.
        self.assertEqual(engine_consumers.consumers(), set(pbtb_ops.ENGINE_TABLE_CONSUMERS))

    def test_every_lambda_consumer_has_a_function_name(self):
        lambdas = pbtb_ops.cfg("dev")["lambdas"]
        for short in pbtb_ops.ENGINE_TABLE_CONSUMERS.values():
            if short is not None:
                self.assertIn(short, lambdas)


class MissingTargetsTest(unittest.TestCase):
    ALL = ("-target=module.lambda_task_state_change_handler -target=module.lambda_mcp_http "
           "-target=module.lambda_telebot_webhook -target=aws_ssm_parameter.telebot_base_env")

    def test_the_incident_apply_is_caught(self):
        cmd = ("terraform apply -target='module.passivbot_task[\"9\"]' "
               "-target=module.lambda_task_state_change_handler -target=module.lambda_telebot_webhook "
               "-target=aws_ssm_parameter.telebot_base_env")
        self.assertEqual(engine_consumers.missing_targets(cmd), ["module.lambda_mcp_http"])

    def test_a_complete_apply_passes(self):
        cmd = f"terraform apply -target='module.passivbot_task[\"9\"]' {self.ALL}"
        self.assertEqual(engine_consumers.missing_targets(cmd), [])

    def test_one_consumer_alone_drags_the_task_definitions_in(self):
        self.assertEqual(engine_consumers.missing_targets("terraform apply -target=module.lambda_mcp_http"),
                         ["aws_ssm_parameter.telebot_base_env", "module.lambda_task_state_change_handler",
                          "module.lambda_telebot_webhook"])

    def test_a_reader_of_a_consumer_drags_the_task_definitions_in(self):
        self.assertIn("aws_lambda_permission.mcp_http_invoke", engine_consumers.dependents())
        self.assertIn("aws_iam_role_policy.gh_deploy", engine_consumers.dependents())
        self.assertEqual(len(engine_consumers.missing_targets(
            "terraform apply -target=aws_lambda_permission.mcp_http_invoke")), 4)

    def test_an_apply_of_an_unrelated_block_is_not_concerned(self):
        self.assertEqual(engine_consumers.missing_targets(
            "terraform apply -target=module.lambda_daily_pnl_snapshot"), [])

    def test_a_narrower_target_does_not_cover_a_consumer(self):
        cmd = (f"terraform apply -target=module.passivbot_task {self.ALL} "
               "-target=module.lambda_mcp_http.aws_iam_role.x").replace("-target=module.lambda_mcp_http ", "")
        self.assertEqual(engine_consumers.missing_targets(cmd), ["module.lambda_mcp_http"])

    def test_a_target_closing_a_quoted_shell_command(self):
        cmd = ("bash -lc 'cd /app && terraform apply -target=module.lambda_task_state_change_handler "
               "-target=module.passivbot_task'")
        self.assertEqual(engine_consumers.missing_targets(cmd),
                         ["aws_ssm_parameter.telebot_base_env", "module.lambda_mcp_http",
                          "module.lambda_telebot_webhook"])

    def test_target_forms(self):
        self.assertEqual(engine_consumers.targets_of(
            "terraform apply -target 'module.a[\"9\"]' -target=\"module.b\" -target=c.d"),
            ['module.a["9"]', "module.b", "c.d"])
        self.assertTrue(engine_consumers.covers("module.passivbot_task", 'module.passivbot_task["9"]'))
        self.assertTrue(engine_consumers.touches('module.passivbot_task["9"]', "module.passivbot_task"))
        self.assertFalse(engine_consumers.covers('module.passivbot_task["9"]', "module.passivbot_task"))
        self.assertFalse(engine_consumers.covers("module.passivbot_task_x", "module.passivbot_task"))


class TableFindingsTest(unittest.TestCase):
    EXPECTED = {"8rs": ARN + "p-v8-rs:5", "9": ARN + "p-v9:3"}

    def test_a_current_table_has_no_findings(self):
        table = f"8rs={ARN}p-v8-rs:5,9={ARN}p-v9:3"
        self.assertEqual(pbtb_ops.table_findings("lambda mcp-http", table, self.EXPECTED, "fix"), [])

    def test_a_stale_revision_is_reported_with_its_fix(self):
        table = f"8rs={ARN}p-v8-rs:5,9={ARN}p-v9:1"
        out = pbtb_ops.table_findings("lambda mcp-http", table, self.EXPECTED,
                                      "terraform apply -target=module.lambda_mcp_http")
        self.assertEqual(len(out), 1)
        self.assertIn("p-v9:1", out[0])
        self.assertIn("p-v9:3", out[0])
        self.assertIn("-target=module.lambda_mcp_http", out[0])

    def test_missing_and_unknown_keys(self):
        out = pbtb_ops.table_findings("telebot", f"8rs={ARN}p-v8-rs:5,7={ARN}p:2", self.EXPECTED, "fix")
        self.assertEqual(len(out), 2)
        self.assertEqual(pbtb_ops.table_findings("telebot", None, self.EXPECTED, "fix"),
                         ["telebot has no engine table -> fix"])

    def test_a_revision_about_to_be_deregistered_is_refused(self):
        table = f"8rs={ARN}p-v8-rs:5,9={ARN}p-v9:3"
        out = pbtb_ops.table_findings("lambda task-state", table, self.EXPECTED, "fix", ("p-v9:3",))
        self.assertEqual(len(out), 1)
        self.assertIn("about to be deregistered", out[0])
        self.assertEqual(pbtb_ops.table_findings("lambda task-state", table, self.EXPECTED, "fix",
                                                 ("p-v9:1",)), [])

    def test_families(self):
        fams = {"8rs": "p-v8-rs", "9": "p-v9"}
        self.assertEqual(pbtb_ops.families_findings("b", "9=p-v9,8rs=p-v8-rs", fams, "fix"), [])
        self.assertEqual(len(pbtb_ops.families_findings("b", "8rs=p-v8-rs", fams, "fix")), 1)
        self.assertEqual(len(pbtb_ops.families_findings("b", None, fams, "fix")), 1)


if __name__ == "__main__":
    unittest.main()
