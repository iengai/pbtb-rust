"""telegram-webhook moves the live bot between the lambda and the NAT host.

    python -m unittest scripts/ops/tests/test_telegram_webhook.py
"""
from __future__ import annotations

import argparse
import contextlib
import io
import sys
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import pbtb_ops  # noqa: E402

TOKEN = "123:the-token"
URL = "https://abc.lambda-url.ap-northeast-1.on.aws/"


class SwitchTest(unittest.TestCase):
    def run_action(self, action: str, *, unit: str, state: str = "inactive", fail: str | None = None) -> tuple[list[str], str, BaseException | None]:
        """What the command did, in order, what it printed, and how it ended."""
        did: list[str] = []

        def telegram(token, method, params=None):
            did.append(method)
            if method == fail:
                raise RuntimeError(f"telegram {method}: HTTP 400")
            return {"url": URL, "pending_update_count": 0} if method == "getWebhookInfo" else True

        def ssm(nat, commands, a, timeout_s=60):
            did.append(next((w for w in ("disable --now", "enable --now") if w in commands[0]), "probe"))
            return f"STATE={state}\nUNIT={unit}"

        out, ended = io.StringIO(), None
        with mock.patch.multiple(pbtb_ops, telegram=telegram, ssm=ssm, nat_instance=lambda c, a: "i-1",
                                 aws=lambda args, *r, **k: URL,
                                 read_secret=lambda name, a: TOKEN,
                                 check_function_takes_secret=lambda url, secret: did.append("check secret")), \
                contextlib.redirect_stdout(out):
            try:
                pbtb_ops.cmd_telegram_webhook(argparse.Namespace(action=action, env="dev", profile="", region="r"))
            except (RuntimeError, SystemExit) as e:
                ended = e
        self.assertNotIn(TOKEN, out.getvalue())
        return did, out.getvalue(), ended

    def test_on_proves_the_function_then_stops_the_poller_then_sets_the_webhook(self):
        did, _, ended = self.run_action("on", unit="disabled")
        self.assertIsNone(ended)
        self.assertEqual(did, ["check secret", "disable --now", "setWebhook", "getWebhookInfo"])

    def test_a_poller_that_did_not_stop_leaves_the_webhook_unset(self):
        did, _, ended = self.run_action("on", unit="enabled")
        self.assertIn("NOBODY", str(ended))
        self.assertNotIn("setWebhook", did)

    def test_a_host_that_does_not_come_back_says_the_bot_is_unserved(self):
        for unit, state, fail in (("disabled", "inactive", None), ("enabled", "failed", None),
                                  ("enabled", "active", "deleteWebhook")):
            _, _, ended = self.run_action("off", unit=unit, state=state, fail=fail)
            self.assertIn("NOBODY", str(ended), (unit, state, fail))

    def test_a_refused_webhook_says_the_bot_is_unserved(self):
        _, _, ended = self.run_action("on", unit="disabled", fail="setWebhook")
        self.assertIn("NOBODY", str(ended))

    def test_off_removes_the_webhook_then_starts_the_poller(self):
        did, _, ended = self.run_action("off", unit="enabled", state="active")
        self.assertIsNone(ended)
        self.assertEqual(did, ["deleteWebhook", "enable --now", "getWebhookInfo"])

    def test_status_changes_nothing(self):
        did, _, _ = self.run_action("status", unit="disabled")
        self.assertEqual(did, ["getWebhookInfo", "probe"])


class HelpersTest(unittest.TestCase):
    def test_only_a_405_proves_the_function_holds_the_secret(self):
        def answer(code):
            return mock.patch.object(pbtb_ops.urllib.request, "urlopen", side_effect=pbtb_ops.urllib.error.HTTPError(
                URL, code, "", None, None))

        with answer(405):
            pbtb_ops.check_function_takes_secret(URL, "s")
        for code in (401, 403, 502):
            with answer(code), self.assertRaises(RuntimeError):
                pbtb_ops.check_function_takes_secret(URL, "s")

    def test_telegram_sends_one_update_at_a_time(self):
        self.assertEqual(pbtb_ops.webhook_params(URL, "s")["max_connections"], 1)

    def test_only_a_disabled_unit_is_standby(self):
        self.assertTrue(pbtb_ops.host_on_standby("CREATED=\nUNIT=disabled"))
        for probe in ("UNIT=enabled", "UNIT=", "", None):
            self.assertFalse(pbtb_ops.host_on_standby(probe), probe)

    def test_a_failed_call_does_not_print_the_token(self):
        with mock.patch.object(pbtb_ops.urllib.request, "urlopen",
                               side_effect=pbtb_ops.urllib.error.URLError("no route")):
            with self.assertRaises(RuntimeError) as e:
                pbtb_ops.telegram(TOKEN, "getMe")
        self.assertNotIn(TOKEN, str(e.exception))


if __name__ == "__main__":
    unittest.main()
