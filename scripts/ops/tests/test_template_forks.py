"""The catalogue scripts keep what the service writes in a template's `lab`."""

import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
import annotate_templates  # noqa: E402
import archive_templates  # noqa: E402
import hyperliquid_copy  # noqa: E402
import transfer_config_to_s3  # noqa: E402

FORK = {"parent": "tpl-main", "kind": "variant", "parent_sha": "s", "at": 1}
RAW = {"bot": {"long": {}, "short": {}}, "live": {}, "backtest": {"exchanges": ["bybit"]}}


class TheForkRecord(unittest.TestCase):
    def test_annotate_keeps_it_with_and_without_a_frozen_lineage(self):
        frozen = next(iter(annotate_templates.LINEAGE))
        migrated = next(iter(annotate_templates.MIGRATED))
        raw = {**RAW, "pbtb": {"name": "tpl-x"}, "lab": {"label": "L", "fork": FORK}}
        for readable in (frozen, migrated, "not-in-the-tables"):
            lab = annotate_templates.annotate(raw, readable)["lab"]
            self.assertEqual((lab["label"], lab["fork"]), ("L", FORK), readable)

    def test_a_fork_keeps_its_title_and_leaves_its_parents_alone(self):
        meta = {"universe": "mix10", "profile": "balanced", "capital_usdt": 1000}
        group = {
            "tpl-main": {**RAW, "pbtb": {"name": "tpl-main", **meta}},
            "tpl-x": {**RAW, "pbtb": {"name": "tpl-x", "title": "Own", **meta}, "lab": {"fork": FORK}},
        }
        out = annotate_templates.curate(group)
        self.assertEqual(out["tpl-x"]["pbtb"]["title"], "Own")
        self.assertEqual(out["tpl-main"]["pbtb"]["title"], "10-coin basket · Balanced · $1k")

    def test_a_transfer_that_replaces_the_lab_block_keeps_it(self):
        existing = {"pbtb": {}, "lab": {"label": "L", "fork": FORK, "run": "old", "notes": "N"}}
        with tempfile.TemporaryDirectory() as scratch:
            config, lab, out = (Path(scratch) / n for n in ("config.json", "lab.json", "out.json"))
            config.write_text(json.dumps(RAW), encoding="utf-8")
            lab.write_text(json.dumps({"run": "new"}), encoding="utf-8")
            argv = ["transfer", "--config", str(config), "--lab", str(lab), "--name", "tpl-x",
                    "--out", str(out), "--allow-same-params"]
            with mock.patch.object(sys, "argv", argv), mock.patch.object(
                transfer_config_to_s3, "existing_template", return_value=existing
            ):
                self.assertEqual(transfer_config_to_s3.main(), 0)
            written = json.loads(out.read_text(encoding="utf-8"))
        self.assertEqual(written["lab"], {"run": "new", "label": "L", "fork": FORK, "notes": "N"})

    def test_a_copy_for_another_exchange_is_no_child_of_the_same_parent(self):
        template = {**RAW, "pbtb": {"name": "tpl-x"}, "lab": {"label": "L", "fork": FORK, "run": "r"}}
        _, lab = hyperliquid_copy.hyperliquid_copy(template, "2025-01-01", "2025-02-01")
        self.assertEqual(lab, {"run": "r", "copied_from": "tpl-x"})


class ArchivingAParent(unittest.TestCase):
    BODIES = {"tpl-main": {}, "tpl-a": {"lab": {"fork": FORK}}, "tpl-b": {"lab": {"label": "L"}}}

    def test_is_refused_while_a_child_stays(self):
        self.assertEqual(
            archive_templates.orphaned(["tpl-main"], self.BODIES), [("tpl-main", ["tpl-a"])]
        )
        for ids in (["tpl-a"], ["tpl-b"], ["tpl-a", "tpl-main"]):
            self.assertEqual(archive_templates.orphaned(ids, self.BODIES), [], ids)


if __name__ == "__main__":
    unittest.main()
