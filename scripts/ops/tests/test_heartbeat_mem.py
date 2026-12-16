"""bot-status --memory reads pb-runner's heartbeat line; the parse must not
mistake another line or the -1 'unreadable' marker for a figure.

    python -m unittest scripts/ops/tests/test_heartbeat_mem.py
"""
from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import pbtb_ops  # noqa: E402

LINE = ("2026-12-02T09:00:00.000000Z  INFO pb_runner: heartbeat cycle=741085 cycles=24 active=0 "
        "ms_max=506 ms_mean=310 ideal=2 matched=2 mem_mb={}")


class HeartbeatMemTest(unittest.TestCase):
    def test_reads_the_engine_json_heartbeat(self):
        line = ('{"level":"INFO","fields":{"message":"[heartbeat]","hour":1,'
                '"mem_mb":42,"rss_mib":30.5}}')
        self.assertEqual(pbtb_ops.heartbeat_mem(line), 42)
        self.assertIsNone(pbtb_ops.heartbeat_mem(line.replace('"mem_mb":42', '"mem_mb":-1')))

    def test_reads_mem_mb(self):
        self.assertEqual(pbtb_ops.heartbeat_mem(LINE.format(231)), 231)

    def test_unreadable_marker_is_no_figure(self):
        self.assertIsNone(pbtb_ops.heartbeat_mem(LINE.format(-1)))

    def test_other_lines_and_old_heartbeats_have_none(self):
        self.assertIsNone(pbtb_ops.heartbeat_mem("INFO pb_runner: planned cycle=1 mem_mb=99"))
        self.assertIsNone(pbtb_ops.heartbeat_mem(LINE.replace(" mem_mb={}", "")))
        self.assertIsNone(pbtb_ops.heartbeat_mem(""))
        self.assertIsNone(pbtb_ops.heartbeat_mem(None))


if __name__ == "__main__":
    unittest.main()
